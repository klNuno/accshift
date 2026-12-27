// The updater signing key and what runs beside it, read from the workflows
// and from bundle.mjs.
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const root = join(fileURLToPath(import.meta.url), "..", "..");
const workflows = join(root, ".github", "workflows");
const read = (...path) => readFileSync(join(root, ...path), "utf8").replaceAll("\r\n", "\n");

/** Comment lines out: a step is judged on what it does. */
const code = (text) => text.replace(/^\s*#.*$/gm, "");

/**
 * The steps of a workflow, plus `rest`: everything outside a step (a job's
 * or the workflow's own `env`), which reaches every step below it.
 */
function split(workflow) {
  const steps = [];
  const rest = [];
  let step = null;
  let inSteps = false;
  for (const line of code(workflow).split("\n")) {
    if (/^ {4}steps:/.test(line)) {
      inSteps = true;
      step = null;
      continue;
    }
    if (inSteps && /^ {0,4}\S/.test(line)) inSteps = false;
    if (!inSteps) {
      rest.push(line);
    } else if (/^ {6}- /.test(line)) {
      step = [line];
      steps.push(step);
    } else {
      step?.push(line);
    }
  }
  return { steps: steps.map((lines) => lines.join("\n")), rest: rest.join("\n") };
}

const KEY = /TAURI_SIGNING_PRIVATE_KEY/;
/** Both run every build script and proc macro of the dependency tree. */
const COMPILES = /--build\b|\bcargo\b/;

test("the signing key is never set while the dependencies compile", () => {
  for (const file of readdirSync(workflows)) {
    const { steps, rest } = split(read(".github", "workflows", file));
    assert.doesNotMatch(rest, KEY, `${file}: the key is set for a whole job`);
    for (const step of steps.filter((step) => KEY.test(step))) {
      const name = step.split("\n")[0].trim();
      assert.doesNotMatch(step, COMPILES, `${file}: "${name}" compiles with the signing key`);
    }
  }
});

test("each system compiles, then bundles with the key", () => {
  const { steps } = split(read(".github", "workflows", "release.yml"));
  const at = (pattern) => steps.flatMap((step, i) => (pattern.test(step) ? [i] : []));
  const compile = at(
    /run: cargo build --release --locked -p accshift-egui -p accshift-launcher -p accshift-cli$/m,
  );
  const bundle = at(/run: node crates\/accshift-egui\/bundle\/bundle\.mjs$/m);
  assert.equal(compile.length, 3, "Windows, Linux and macOS compile in a step of their own");
  assert.equal(bundle.length, 3, "Windows, Linux and macOS bundle what is already compiled");
  for (const [i, step] of compile.entries()) {
    assert.ok(step < bundle[i]);
    // Compiled in: without it the release would report nowhere.
    assert.match(steps[step], /ACCSHIFT_TELEMETRY_URL: \$\{\{ vars\.ACCSHIFT_TELEMETRY_URL \}\}/);
    assert.match(steps[bundle[i]], KEY);
  }
});

test("AppRun is checked before it is written or made executable", () => {
  const bundle = read("crates", "accshift-egui", "bundle", "bundle.mjs");
  assert.match(bundle, /^const APPRUN_SHA256 = \{\s+x86_64: "[0-9a-f]{64}",\s+\};$/m);
  const start = bundle.indexOf("async function seedAppRun");
  const seed = bundle.slice(start, bundle.indexOf("\n}\n", start));
  const check = seed.indexOf("checkSha256(");
  assert.ok(check > 0, "AppRun is packed without a check");
  assert.ok(check < seed.indexOf("writeFileSync(") && check < seed.indexOf("chmodSync("));
});
