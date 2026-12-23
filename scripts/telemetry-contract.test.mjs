// Runs what the client sends (scripts/telemetry-contract.json, written by a
// test of accshift-core from the client's own code) through the telemetry
// Worker, and names each event, property or value it refuses, drops or
// rewrites. After a change of the client's events:
//
//   UPDATE_TELEMETRY_CONTRACT=1 cargo test -p accshift-core --lib telemetry::contract
//   node --test scripts/telemetry-contract.test.mjs
//
// It lives here and not in server/, where a merge deploys the Worker.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { isDeepStrictEqual } from "node:util";
import worker from "../server/src/index.ts";

const contract = JSON.parse(
  readFileSync(new URL("telemetry-contract.json", import.meta.url), "utf8"),
);

// What the Worker leaves out today, known and harmless. One it takes again
// fails the test until its line goes.
const KNOWN = [
  // A Linux locale with a modifier: the event is stored without a locale.
  'app_launched: property locale is dropped ("de_DE@euro")',
];
// A Mode A ping leaves without them on purpose: they would link the days of
// one installation.
const PING_A_WITHOUT = new Set(["os_version", "locale"]);

const allow = { limit: async () => ({ success: true }) };
const env = {
  RL_TRACK: allow,
  RL_RGPD: allow,
  RL_GLOBAL: allow,
  RL_NOTIFY: allow,
  HASH_SECRET: "test-secret-value",
  POSTHOG_PROJECT_API_KEY: "phc_test",
  POSTHOG_PERSONAL_API_KEY: "phx_test",
  POSTHOG_PROJECT_ID: "1",
  POSTHOG_INGEST_HOST: "https://ingest.posthog.test",
  POSTHOG_API_HOST: "https://eu.posthog.test",
  RESEND_API_KEY: "",
  ALERT_EMAIL: "",
  ALERT_FROM: "",
  ENVIRONMENT: "test",
  BATCH_MAX_EVENTS: "200",
  ALLOWED_ORIGINS: "",
  UA_PREFIX: "Accshift/",
};

/** The Worker's answer to `body`, and the events it stores. */
async function post(t, path, body) {
  const stored = [];
  t.mock.method(globalThis, "fetch", async (_url, init) => {
    stored.push(...JSON.parse(init.body).batch);
    return new Response("{}");
  });
  const response = await worker.fetch(
    new Request(`https://telemetry.invalid${path}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "User-Agent": contract.userAgent,
        "CF-Connecting-IP": "203.0.113.10",
      },
      body: JSON.stringify(body),
    }),
    env,
    { waitUntil() {}, passThroughOnException() {} },
  );
  return { status: response.status, stored };
}

/** What `mode` loses of `sent`, one line each. */
async function lost(t, mode, sent) {
  const id = "123e4567-e89b-42d3-a456-426614174000";
  // The contract holds a fixed instant; the Worker only keeps a recent one.
  const event = { ...sent, client_ts: `${new Date().toISOString().slice(0, 19)}Z` };
  const { name } = event;
  const { status, stored } = await post(t, "/track", {
    mode,
    [mode === "A" ? "anonymous_id" : "install_id"]: id,
    events: [event],
  });
  if (status !== 200) return [`${name}: the event is refused (HTTP ${status})`];
  if (stored.length !== 1 || stored[0].event !== name) return [`${name}: the event is dropped`];
  const [{ properties, timestamp }] = stored;
  const problems = [];
  const pingA = mode === "A" && name === "ping";
  if (!pingA && timestamp !== event.client_ts) problems.push(`${name}: property client_ts is dropped`);
  for (const [key, value] of Object.entries(event)) {
    if (key === "name" || key === "client_ts") continue;
    if (pingA && PING_A_WITHOUT.has(key)) continue;
    const kept = properties[key];
    // The Worker writes these two even when it refuses them.
    if (kept === undefined || (kept === "" && value !== "")) {
      problems.push(`${name}: property ${key} is dropped (${JSON.stringify(value)})`);
    } else if (!isDeepStrictEqual(kept, value)) {
      problems.push(
        `${name}: value ${JSON.stringify(value)} of ${key} becomes ${JSON.stringify(kept)}`,
      );
    }
  }
  return problems;
}

test("the Worker keeps every event, property and value the client sends", async (t) => {
  assert.ok(contract.events.length > 0);
  const problems = new Set();
  for (const { modes, event } of contract.events) {
    for (const mode of modes) for (const p of await lost(t, mode, event)) problems.add(p);
  }
  const fresh = [...problems].filter((p) => !KNOWN.includes(p));
  assert.equal(fresh.length, 0, `the Worker loses what the client sends:\n${fresh.join("\n")}`);
  const gone = KNOWN.filter((p) => !problems.has(p));
  assert.equal(gone.length, 0, `no longer lost, take it out of KNOWN:\n${gone.join("\n")}`);
});

test("the Worker counts every consent choice the client sends", async (t) => {
  assert.ok(contract.consent.length > 0);
  for (const sent of contract.consent) {
    const { status, stored } = await post(t, "/consent", sent);
    assert.equal(status, 200, `/consent refuses the choice "${sent.choice}"`);
    const { choice, app_version } = stored[0].properties;
    assert.deepEqual({ choice, app_version }, sent);
  }
});
