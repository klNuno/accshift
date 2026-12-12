import { randomBytes } from "node:crypto";
import { createServer } from "node:net";

// Leave room for confirmation and Steam's two-minute sign-in check.
const RESULT_MS = 180_000;
const RESULTS = ["confirmed", "unverified", "reconnect", "refused", "failed"];

/** One local Windows pipe per press. Only the first half of the random
 * token appears in the pipe name. Enumerating pipes cannot forge a reply. */
export function listenForResult(timeout = RESULT_MS) {
  if (process.platform !== "win32") return null;
  const token = randomBytes(32).toString("hex");
  const path = "\\\\.\\pipe\\accshift-deck-" + token.slice(0, 32);
  const proof = token.slice(32) + ":";
  return new Promise((ready) => {
    const { promise: result, resolve } = Promise.withResolvers();
    let client;
    const server = createServer((socket) => {
      if (client) return socket.destroy();
      client = socket;
      server.close();
      let payload = "";
      socket.on("error", () => close());
      socket.on("data", (chunk) => {
        if (payload.length + chunk.length > 48) return close();
        payload += chunk.toString("latin1");
      });
      socket.on("end", () => close(RESULTS.find((value) => payload === proof + value)));
      socket.on("close", () => close());
    });
    const timer = setTimeout(close, timeout);
    function close(value) {
      clearTimeout(timer);
      if (server.listening) server.close();
      client?.destroy();
      ready(null);
      resolve(value);
    }
    server.on("error", () => close());
    server.listen(path, () => ready({ token, result, close }));
  });
}
