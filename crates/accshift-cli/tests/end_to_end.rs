//! End-to-end tests of the standalone `accshift-full` binary over pipes,
//! always isolated to a scratch app folder via `ACCSHIFT_CLI_TEST_DIR`.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("accshift-cli-e2e-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bin_path() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_accshift-full") {
        return PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_accshift-full") {
        return PathBuf::from(path);
    }
    // Some compiler wrappers drop hyphenated env vars at compile time;
    // integration tests live in `target/<profile>/deps/`, one level below
    // the built `accshift-full` binary.
    let mut path = std::env::current_exe().expect("current_exe");
    path.pop();
    if path.ends_with("deps") {
        path.pop();
    }
    path.push(format!("accshift-full{}", std::env::consts::EXE_SUFFIX));
    path
}

fn cli_cmd(scratch: &Scratch) -> Command {
    let mut cmd = Command::new(bin_path());
    cmd.env("ACCSHIFT_CLI_TEST_DIR", scratch.path());
    cmd
}

#[test]
fn standalone_version_help_and_completions_still_say_accshift() {
    let scratch = Scratch::new("identity");

    let ver = cli_cmd(&scratch)
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(ver.status.success());
    let ver_text = String::from_utf8(ver.stdout).expect("utf8");
    assert_eq!(
        ver_text.trim(),
        format!("accshift {}", env!("CARGO_PKG_VERSION"))
    );

    let help = cli_cmd(&scratch)
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help.status.success());
    let help_text = String::from_utf8(help.stdout).expect("utf8");
    assert!(
        help_text.contains("Usage: accshift "),
        "help should still say accshift, got:\n{help_text}"
    );
    assert!(
        !help_text.contains("accshift-full"),
        "help must not leak cargo bin name accshift-full:\n{help_text}"
    );

    let comp = cli_cmd(&scratch)
        .args(["completions", "bash"])
        .output()
        .expect("run completions");
    assert!(comp.status.success());
    let comp_text = String::from_utf8(comp.stdout).expect("utf8");
    assert!(comp_text.contains("complete -F _accshift"));
    assert!(!comp_text.contains("accshift-full"));
}

#[test]
fn platforms_json_and_unknown_command_and_cli_gate_work_over_pipes() {
    let scratch = Scratch::new("commands");

    let out = cli_cmd(&scratch)
        .args(["platforms", "--json"])
        .output()
        .expect("run platforms --json");
    assert!(
        out.status.success(),
        "platforms failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(parsed["schema"], "accshift.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["command"], "platforms");
    assert!(parsed["data"]["platforms"].is_array());

    // Unknown command returns clap's exit code (2).
    let bad = cli_cmd(&scratch)
        .arg("no-such-command")
        .output()
        .expect("run unknown command");
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty());
    assert!(!bad.stderr.is_empty());

    // Disabling the CLI in the scratch folder makes every command exit 7.
    let app_dirs = accshift_core::app_dirs::AppDirs::new(accshift_core::app_dirs::BaseDirs {
        config: Some(scratch.path().to_path_buf()),
        data: Some(scratch.path().to_path_buf()),
        local_data: Some(scratch.path().to_path_buf()),
        cache: Some(scratch.path().to_path_buf()),
    });
    let settings_path = accshift_core::storage::client_store_path(
        &app_dirs,
        accshift_core::storage::STORE_SETTINGS,
    )
    .expect("settings path");
    fs::create_dir_all(settings_path.parent().expect("settings parent"))
        .expect("create config dir");
    fs::write(&settings_path, r#"{"cliEnabled":false}"#).expect("write settings");

    let refused = cli_cmd(&scratch)
        .args(["platforms", "--json"])
        .output()
        .expect("run refused platforms");
    assert_eq!(refused.status.code(), Some(7));
    let err_json: Value = serde_json::from_slice(&refused.stderr).expect("json error");
    assert_eq!(err_json["error"]["code"], "cli_disabled");
}

/// The app that starts the installer exits at once, and its lock with it:
/// the marker it leaves keeps a switch from being cut in the middle.
#[cfg(all(windows, debug_assertions))]
#[test]
fn no_switch_starts_while_the_installer_runs() {
    let scratch = Scratch::new("install");
    let app_dirs = accshift_core::app_dirs::AppDirs::new(accshift_core::app_dirs::BaseDirs {
        config: Some(scratch.path().to_path_buf()),
        data: Some(scratch.path().to_path_buf()),
        local_data: Some(scratch.path().to_path_buf()),
        cache: Some(scratch.path().to_path_buf()),
    });
    let marker = accshift_app::lifecycle::update_marker::path_for(&app_dirs).expect("marker path");
    accshift_app::lifecycle::update_marker::write(&marker, "1.0.0", "1.0.1").expect("marker");

    let refused = cli_cmd(&scratch)
        .args(["switch", "roblox", "no-such-account", "--json"])
        .output()
        .expect("run switch");
    assert_eq!(refused.status.code(), Some(4));
    let error: Value = serde_json::from_slice(&refused.stderr).expect("json error");
    assert_eq!(error["error"]["code"], "lock_contended");
}
