// The macOS app bundle. The bundler signs it ad hoc (`signingIdentity` "-"
// in tauri.conf.json): no Apple identity, but a signature that seals the
// whole bundle, which Gatekeeper requires before it opens a download.
import { readdirSync } from "node:fs";
import { join } from "node:path";

// Runs `codesign --verify --deep --strict` on every `.app` under
// `<out>/macos` and returns them. `run` is execFileSync outside tests: it
// throws when codesign rejects one, and so does a run that wrote no app.
export function checkAppSignatures(out, run) {
  const dir = join(out, "macos");
  const apps = readdirSync(dir)
    .filter((name) => name.endsWith(".app"))
    .map((name) => join(dir, name));
  if (!apps.length) throw new Error(`${dir}: no .app to check`);
  for (const app of apps) {
    run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", app], { stdio: "inherit" });
    console.log(`checked app signature: ${app}`);
  }
  return apps;
}
