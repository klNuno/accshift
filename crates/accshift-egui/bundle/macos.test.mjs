// node --test crates/accshift-egui/bundle/macos.test.mjs
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { checkAppSignatures } from "./macos.mjs";

const config = JSON.parse(
  readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "tauri.conf.json"), "utf8"),
);

test("the bundler signs the macOS app ad hoc", () => {
  // Without a signature the app only carries the one the linker puts on the
  // executable, which seals no resources: Gatekeeper calls it damaged.
  assert.equal(config.bundle.macOS.signingIdentity, "-");
});

function bundleDir(apps) {
  const out = mkdtempSync(join(tmpdir(), "accshift-macos-"));
  mkdirSync(join(out, "macos"));
  for (const name of apps) mkdirSync(join(out, "macos", name));
  writeFileSync(join(out, "macos", "Accshift.app.tar.gz"), "");
  return out;
}

test("every app the bundler wrote goes through a strict codesign check", () => {
  const out = bundleDir(["Accshift.app"]);
  try {
    const calls = [];
    const checked = checkAppSignatures(out, (cmd, args) => calls.push([cmd, ...args]));
    const app = join(out, "macos", "Accshift.app");
    assert.deepEqual(checked, [app]);
    assert.deepEqual(calls, [["codesign", "--verify", "--deep", "--strict", "--verbose=2", app]]);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});

test("a failed codesign check or a missing app fails the bundle step", () => {
  const out = bundleDir(["Accshift.app"]);
  try {
    const failing = () => {
      throw new Error("code has no resources but signature indicates they must be present");
    };
    assert.throws(() => checkAppSignatures(out, failing), /no resources/);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
  const empty = bundleDir([]);
  try {
    assert.throws(() => checkAppSignatures(empty, () => {}), /no \.app/);
  } finally {
    rmSync(empty, { recursive: true, force: true });
  }
});
