import assert from "node:assert/strict";
import { createConnection } from "node:net";
import { describe, test } from "node:test";
import { listenForResult } from "../src/result.js";

const name = (channel) => "\\\\.\\pipe\\accshift-deck-" + channel.token.slice(0, 32);
const proof = (channel) => channel.token.slice(32);

function send(channel, payload) {
  const socket = createConnection(name(channel));
  socket.on("error", () => socket.destroy());
  socket.on("connect", () => socket.end(payload));
}

describe("one-shot Windows result", { skip: process.platform !== "win32" }, () => {
  test("two simultaneous requests use different names and proofs", async () => {
    const [a, b] = await Promise.all([listenForResult(2000), listenForResult(2000)]);
    assert.match(a.token, /^[a-f0-9]{64}$/);
    assert.notEqual(name(a), name(b));
    send(b, proof(a) + ":confirmed");
    send(a, proof(a) + ":refused");
    assert.equal(await b.result, undefined);
    assert.equal(await a.result, "refused");
  });

  test("rejects extra data, oversized replies and a second connection", async () => {
    for (const suffix of [":confirmed!", ":confirmed\n", ":confirmed".repeat(90)]) {
      const channel = await listenForResult(2000);
      send(channel, proof(channel) + suffix);
      assert.equal(await channel.result, undefined);
      const again = createConnection(name(channel));
      const error = await new Promise((resolve) => {
        again.once("error", resolve);
        again.once("connect", () => { again.destroy(); resolve(null); });
      });
      assert.equal(error?.code, "ENOENT");
    }
  });

  test("an old app or closed key produces no result", async () => {
    const old = await listenForResult(40);
    const closed = await listenForResult(2000);
    closed.close();
    assert.equal(await closed.result, undefined);
    assert.equal(await old.result, undefined);
  });
});
