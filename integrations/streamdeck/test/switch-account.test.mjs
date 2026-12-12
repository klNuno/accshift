import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { Accshift, nodeIo, openCommand } from "../src/accshift.js";
import {
  accountOptions,
  platformOptions,
  settingsForAccount,
  settingsForPlatform,
} from "../src/inspector-model.js";
import { NOTICE_MS, SwitchAccount } from "../src/switch-account.js";

const CLI = "C:\\L\\Accshift\\accshift.exe";
const envelope = (command, data) =>
  JSON.stringify({ schema: "accshift.v1", ok: true, command, data });

/** A machine with accshift installed (or not), every command recorded. */
function fakeIo({ installed = true, platform = "win32", replies = {}, openExit = 0, openReply = null } = {}) {
  const calls = [];
  return {
    calls,
    platform,
    env: { LOCALAPPDATA: "C:\\L" },
    home: "/Users/u",
    readHandler: async () => "",
    isFile: async (p) => installed && (p === CLI || p.endsWith("/Contents/MacOS/accshift")),
    readFile: async () => {
      throw new Error("ENOENT");
    },
    size: async () => {
      throw new Error("ENOENT");
    },
    run: async (file, args) => {
      calls.push([file, ...args]);
      if (file === CLI || file.endsWith("accshift")) {
        const reply = replies[args[0]];
        if (reply) return reply;
      }
      if (openReply) return openReply;
      return { stdout: "", stderr: openExit ? "no application can open the URL" : "", exitCode: openExit };
    },
  };
}

function fakeLog() {
  const lines = [];
  return {
    lines,
    info: (m) => lines.push(["info", m]),
    warn: (m) => lines.push(["warn", m]),
    error: (m) => lines.push(["error", m]),
  };
}

function fakeKey() {
  const events = [];
  return {
    events,
    setTitle: async (t) => events.push(["title", t]),
    setImage: async (i) => events.push(["image", i]),
    showAlert: async () => events.push(["alert"]),
    showOk: async () => events.push(["ok"]),
  };
}

function controller(io, log, language = "en") {
  const timers = [];
  const action = new SwitchAccount(new Accshift(io, log), {
    language: () => language,
    setTimeout: (fn, ms) => timers.push([fn, ms]),
  });
  return { action, timers };
}

const SETTINGS = { platform: "steam", accountId: "76561198000000001", accountName: "Alice" };

describe("key press", () => {
  test("reports handoff without claiming the account changed", async () => {
    const io = fakeIo();
    const log = fakeLog();
    const key = fakeKey();
    const { action, timers } = controller(io, log);
    await action.keyDown(key, SETTINGS);
    assert.deepEqual(io.calls, [
      ["rundll32.exe", "url.dll,FileProtocolHandler", "accshift://switch/steam/76561198000000001"],
    ]);
    assert.deepEqual(key.events, [["title", "Request\nsent"]]);
    assert.deepEqual(log.lines, [["info", "switch link requested for steam"]]);
    timers[0][0]();
    assert.deepEqual(key.events.at(-1), ["title", "Alice"]);
  });

  test("a failed Windows handler does not report a handoff", async () => {
    const key = fakeKey();
    await controller(fakeIo({ openExit: 1 }), fakeLog()).action.keyDown(key, SETTINGS);
    assert.deepEqual(key.events, [["alert"]]);
  });

  test("never runs `accshift switch`: the GUI keeps the PIN and the CLI rules", async () => {
    const io = fakeIo();
    await controller(io, fakeLog()).action.keyDown(fakeKey(), SETTINGS);
    assert.ok(io.calls.every((call) => call[0] !== CLI));
  });

  test("not installed: alert, a short title for a while, and a log line", async () => {
    const io = fakeIo({ installed: false });
    const log = fakeLog();
    const key = fakeKey();
    const { action, timers } = controller(io, log, "fr");
    await action.keyDown(key, SETTINGS);
    assert.deepEqual(io.calls, []);
    assert.deepEqual(key.events, [["alert"], ["title", "Pas\nd'accshift"]]);
    assert.equal(log.lines.length, 1);
    assert.equal(log.lines[0][0], "warn");
    assert.match(log.lines[0][1], /^accshift is not installed: no accshift CLI at C:\\L\\Accshift\\accshift\.exe/);
    assert.equal(timers.length, 1);
    assert.equal(timers[0][1], NOTICE_MS);
    timers[0][0]();
    assert.deepEqual(key.events.at(-1), ["title", "Alice"]);
  });

  test("a key gone before the title comes back does not leave a rejection", async () => {
    const key = fakeKey();
    const { action, timers } = controller(fakeIo({ installed: false }), fakeLog());
    await action.keyDown(key, SETTINGS);
    key.setTitle = async () => {
      throw new Error("the key is gone");
    };
    const rejections = [];
    const onRejection = (reason) => rejections.push(reason);
    process.on("unhandledRejection", onRejection);
    try {
      timers[0][0]();
      await new Promise((resolve) => setImmediate(resolve));
    } finally {
      process.off("unhandledRejection", onRejection);
    }
    assert.deepEqual(rejections, []);
  });

  test("a key without an account alerts and opens nothing", async () => {
    const io = fakeIo();
    const key = fakeKey();
    await controller(io, fakeLog()).action.keyDown(key, { platform: "steam" });
    assert.deepEqual(io.calls, []);
    assert.deepEqual(key.events, [["alert"]]);
  });

  test("macOS: `open` failing alerts and logs without the account", async () => {
    const io = fakeIo({ platform: "darwin", openExit: 1 });
    const log = fakeLog();
    const key = fakeKey();
    await controller(io, log).action.keyDown(key, SETTINGS);
    assert.deepEqual(io.calls, [["open", "accshift://switch/steam/76561198000000001"]]);
    assert.deepEqual(key.events, [["alert"]]);
    assert.equal(log.lines[0][0], "error");
    assert.doesNotMatch(log.lines[0][1], /76561198000000001/);
  });

  test("open commands per OS", () => {
    assert.deepEqual(openCommand("darwin", "accshift://x"), { file: "open", args: ["accshift://x"] });
    assert.deepEqual(openCommand("linux", "accshift://x"), { file: "xdg-open", args: ["accshift://x"] });
  });
});

describe("local switch result", () => {
  const token = "ab".repeat(32);
  function withResult(result, options) {
    const io = fakeIo(options);
    io.listenForResult = async () => ({ token, result: Promise.resolve(result), close() {} });
    return io;
  }

  test("a Windows Steam confirmation alone earns a check, after handoff", async () => {
    const key = fakeKey();
    const io = withResult("confirmed");
    const log = fakeLog();
    const { action, timers } = controller(io, log);
    await action.keyDown(key, SETTINGS);
    assert.equal(io.calls[0][2], `accshift://switch/steam/${SETTINGS.accountId}?deck=${token}`);
    assert.deepEqual(key.events, [["title", "Request\nsent"], ["title", "Alice"], ["ok"]]);
    timers[0][0]();
    assert.equal(key.events.length, 3);
    assert.ok(!JSON.stringify(log.lines).includes(token));
  });

  for (const [result, title] of [
    ["refused", "Declined"],
    ["failed", "Failed"],
    ["reconnect", "Sign in\nagain"],
    ["unverified", "Login not\nverified"],
  ]) {
    test(`${result} never earns a check`, async () => {
      const key = fakeKey();
      const { action, timers } = controller(withResult(result), fakeLog());
      await action.keyDown(key, SETTINGS);
      assert.equal(key.events.some(([e]) => e === "ok"), false);
      assert.equal(key.events.some(([e]) => e === "alert"), result !== "unverified");
      assert.deepEqual(key.events.at(-1), ["title", title]);
      timers[0][0]();
      assert.deepEqual(key.events.at(-1), ["title", title]);
      timers.at(-1)[0]();
      assert.deepEqual(key.events.at(-1), ["title", "Alice"]);
    });
  }

  test("a changed key ignores a late answer and an old restore timer", async () => {
    const deferred = Promise.withResolvers();
    const key = { ...fakeKey(), id: "key" };
    const { action, timers } = controller(withResult(deferred.promise), fakeLog());
    const press = action.keyDown(key, SETTINGS);
    await new Promise(setImmediate);
    await action.render({ ...key }, { accountName: "Bob" });
    const events = [...key.events];
    deferred.resolve("confirmed");
    await press;
    timers[0][0]();
    assert.deepEqual(key.events, events);
  });

  test("a reply cannot confirm another platform or a failed opener", async () => {
    const key = fakeKey();
    await controller(withResult("confirmed"), fakeLog()).action.keyDown(key, { ...SETTINGS, platform: "riot" });
    await controller(withResult("confirmed", { openExit: 1 }), fakeLog()).action.keyDown(key, SETTINGS);
    assert.ok(!key.events.some(([e]) => e === "ok"));
    assert.deepEqual(key.events.at(-1), ["alert"]);
  });

  test("a pipe failure falls back to the original link and a temporary handoff", async () => {
    const key = fakeKey();
    const io = fakeIo();
    io.listenForResult = async () => { throw new Error("unavailable"); };
    const { action, timers } = controller(io, fakeLog(), "fr");
    await action.keyDown(key, SETTINGS);
    assert.equal(io.calls[0][2], `accshift://switch/steam/${SETTINGS.accountId}`);
    assert.deepEqual(key.events, [["title", "Demande\nenvoyée"]]);
    action.forget(key);
    timers[0][0]();
    assert.equal(key.events.length, 1);
  });

  test("the previous press cannot check a key after its next press", async () => {
    const key = fakeKey();
    const first = Promise.withResolvers();
    const io = withResult(first.promise);
    const { action } = controller(io, fakeLog());
    const prior = action.keyDown(key, SETTINGS);
    await new Promise(setImmediate);
    io.listenForResult = withResult("refused").listenForResult;
    await action.keyDown(key, SETTINGS);
    first.resolve("confirmed");
    await prior;
    assert.ok(!key.events.some(([e]) => e === "ok"));
    assert.deepEqual(key.events.at(-1), ["title", "Declined"]);
  });
});

describe("failure logs", () => {
  const EMAIL = { platform: "battle-net", accountId: "private@example.test", accountName: "Main" };
  const LINK = "accshift://switch/battle-net/private%40example.test";
  const leaksAccount = /private|example.test/;

  test("open failing with the link in stderr logs a category and the exit code only", async () => {
    const io = fakeIo({
      platform: "darwin",
      openReply: { stdout: "", stderr: `LSOpenURLsWithRole() failed for ${LINK}`, exitCode: 1 },
    });
    const log = fakeLog();
    const key = fakeKey();
    await controller(io, log).action.keyDown(key, EMAIL);
    assert.deepEqual(key.events, [["alert"]]);
    assert.deepEqual(log.lines, [
      ["error", "could not open the accshift switch link for battle-net: exit, exit code 1"],
    ]);
  });

  test("an opener killed by the timeout logs `timeout`, not Node's message with the link", async () => {
    // A real process killed by the real timeout: Node's error message repeats
    // the command line, so it carries the link and the email.
    const killed = await nodeIo({ timeoutMs: 200 }).run(process.execPath, [
      "-e",
      "setTimeout(() => {}, 10000)",
      LINK,
    ]);
    assert.equal(killed.spawnError?.killed, true);
    assert.match(killed.spawnError.message, /private%40example.test/);

    const io = fakeIo({ openReply: { ...killed, stderr: LINK } });
    const log = fakeLog();
    const key = fakeKey();
    await controller(io, log).action.keyDown(key, EMAIL);
    assert.deepEqual(key.events, [["alert"]]);
    assert.deepEqual(log.lines, [
      ["error", "could not open the accshift switch link for battle-net: timeout, exit code none"],
    ]);
    assert.doesNotMatch(log.lines[0][1], leaksAccount);
  });

  test("a CLI that cannot start logs its error code, not its message", async () => {
    const spawnError = Object.assign(new Error(`spawn EACCES ${LINK}`), { code: "EACCES" });
    const io = fakeIo({ replies: { platforms: { stdout: "", stderr: "", exitCode: null, spawnError } } });
    const log = fakeLog();
    await controller(io, log).action.message({ event: "getPlatforms" }, async () => {});
    assert.deepEqual(log.lines, [["error", "accshift CLI getPlatforms failed: EACCES, exit code none"]]);
    assert.doesNotMatch(log.lines[0][1], leaksAccount);
  });

  test("a CLI missing at start is reported as not installed", async () => {
    const spawnError = Object.assign(new Error(`spawn ${CLI} ENOENT`), { code: "ENOENT" });
    const io = fakeIo({ replies: { platforms: { stdout: "", stderr: "", exitCode: null, spawnError } } });
    const log = fakeLog();
    const sent = [];
    await controller(io, log).action.message({ event: "getPlatforms" }, async (p) => sent.push(p));
    assert.match(sent[0].message, /accshift is not installed/);
    assert.deepEqual(log.lines, [["error", `accshift CLI could not start (${CLI}): ENOENT, exit code none`]]);
  });

  test("a CLI past the timeout or the output limit is a failure, not a missing accshift", async () => {
    // Real processes through the real limits.
    const slow = await nodeIo({ timeoutMs: 200 }).run(process.execPath, ["-e", "setTimeout(() => {}, 10000)"]);
    const loud = await nodeIo().run(process.execPath, [
      "-e",
      "process.stdout.write('x'.repeat(9 * 1024 * 1024))",
    ]);
    const cases = [
      [slow, "timeout"],
      [loud, "ERR_CHILD_PROCESS_STDIO_MAXBUFFER"],
    ];
    for (const [reply, category] of cases) {
      const io = fakeIo({ replies: { platforms: reply } });
      const log = fakeLog();
      const sent = [];
      await controller(io, log).action.message({ event: "getPlatforms" }, async (p) => sent.push(p));
      assert.equal(sent[0].event, "error");
      assert.equal(sent[0].message, `accshift did not answer: ${category}, exit code none`);
      assert.deepEqual(log.lines, [["error", `accshift CLI getPlatforms failed: ${category}, exit code none`]]);
    }
  });

  test("a CLI error envelope is logged by its code and exit code", async () => {
    const failed = JSON.stringify({
      schema: "accshift.v1",
      ok: false,
      command: "list",
      error: { code: "internal", message: `could not read ${EMAIL.accountId}` },
    });
    const io = fakeIo({ replies: { list: { stdout: "", stderr: failed, exitCode: 1 } } });
    const log = fakeLog();
    await controller(io, log).action.message({ event: "getAccounts", platform: "battle-net" }, async () => {});
    assert.deepEqual(log.lines, [["error", "accshift CLI getAccounts failed: internal, exit code 1"]]);
  });
});

describe("key look", () => {
  test("the title is the account name, the image the platform tile", async () => {
    const key = fakeKey();
    await controller(fakeIo(), fakeLog()).action.render(key, SETTINGS);
    assert.deepEqual(key.events[0], ["title", "Alice"]);
    assert.match(key.events[1][1], /^data:image\/svg\+xml;base64,/);
  });

  test("an unconfigured key keeps the manifest image", async () => {
    const key = fakeKey();
    await controller(fakeIo(), fakeLog()).action.render(key, {});
    assert.deepEqual(key.events, [
      ["title", ""],
      ["image", undefined],
    ]);
  });
});

describe("property inspector requests", () => {
  test("getPlatforms runs `accshift platforms --json`", async () => {
    const io = fakeIo({
      replies: { platforms: { stdout: envelope("platforms", { platforms: ["steam", "gog"] }), stderr: "", exitCode: 0 } },
    });
    const sent = [];
    await controller(io, fakeLog()).action.message({ event: "getPlatforms" }, async (p) => sent.push(p));
    assert.deepEqual(io.calls, [[CLI, "platforms", "--json"]]);
    assert.deepEqual(sent, [
      { event: "platforms", items: [{ id: "steam", name: "Steam" }, { id: "gog", name: "GOG Galaxy" }] },
    ]);
  });

  test("getAccounts runs `accshift list <platform> --json`", async () => {
    const data = { platform: "gog", folder: null, accounts: [{ accountId: "9", label: "Main" }], current: "9" };
    const io = fakeIo({ replies: { list: { stdout: envelope("list", data), stderr: "", exitCode: 0 } } });
    const sent = [];
    await controller(io, fakeLog()).action.message({ event: "getAccounts", platform: "gog" }, async (p) => sent.push(p));
    assert.deepEqual(io.calls, [[CLI, "list", "gog", "--json"]]);
    assert.deepEqual(sent, [
      { event: "accounts", platform: "gog", items: [{ id: "9", name: "Main", avatarPath: "", current: true }] },
    ]);
  });

  test("CLI turned off in accshift: the inspector says where to turn it on", async () => {
    const refusal = JSON.stringify({
      schema: "accshift.v1",
      ok: false,
      command: "platforms",
      error: { code: "cli_disabled", message: "disabled" },
    });
    const io = fakeIo({ replies: { platforms: { stdout: "", stderr: refusal, exitCode: 7 } } });
    const sent = [];
    await controller(io, fakeLog(), "fr").action.message({ event: "getPlatforms" }, async (p) => sent.push(p));
    assert.equal(sent[0].event, "error");
    assert.match(sent[0].message, /Autoriser le CLI accshift/);
  });

  test("not installed: the inspector says so", async () => {
    const sent = [];
    await controller(fakeIo({ installed: false }), fakeLog()).action.message(
      { event: "getPlatforms" },
      async (p) => sent.push(p),
    );
    assert.equal(sent[0].event, "error");
    assert.match(sent[0].message, /accshift is not installed/);
  });
});

describe("inspector lists", () => {
  test("a saved platform the CLI no longer lists stays selected", () => {
    const options = platformOptions("en", [{ id: "steam", name: "Steam" }], "gone");
    assert.deepEqual(options.at(-1), { value: "gone", label: "gone", selected: true });
    assert.equal(options[0].label, "Choose a platform");
  });

  test("the signed-in account is marked, the saved one selected", () => {
    const items = [
      { id: "1", name: "Alice", current: true },
      { id: "2", name: "Bob", current: false },
    ];
    const options = accountOptions("en", items, { accountId: "2" });
    assert.deepEqual(
      options.map((o) => [o.label, o.selected]),
      [
        ["Choose an account", false],
        ["Alice (signed in)", false],
        ["Bob", true],
      ],
    );
    assert.equal(accountOptions("en", [], {})[0].label, "No accounts on this platform.");
  });

  test("a platform choice clears the account, an account choice saves its name and avatar", () => {
    assert.deepEqual(settingsForPlatform("gog"), {
      platform: "gog",
      accountId: "",
      accountName: "",
      avatarPath: "",
    });
    assert.deepEqual(settingsForAccount("gog", { id: "9", name: "Main", avatarPath: "/a.png" }), {
      platform: "gog",
      accountId: "9",
      accountName: "Main",
      avatarPath: "/a.png",
    });
  });
});
