//! End-to-end integration tests for `accshift-launcher`.
//!
//! Runs with `harness = false` so this test binary also serves as the tiny
//! stand-in GUI executable when invoked with `--accshift-cli` as `argv[1]`.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const MARKER: &str = "--accshift-cli";

#[cfg(windows)]
const LAUNCHER_NAME: &str = "accshift.exe";
#[cfg(not(windows))]
const LAUNCHER_NAME: &str = "accshift";

#[cfg(windows)]
const GUI_NAME: &str = "accshift-gui.exe";
#[cfg(not(windows))]
const GUI_NAME: &str = "accshift-gui";

#[cfg(windows)]
const FALLBACK_NAME: &str = "accshift-egui.exe";
#[cfg(not(windows))]
const FALLBACK_NAME: &str = "accshift-egui";

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let _exe = args.next();
    if args.next().as_deref() == Some(std::ffi::OsStr::new(MARKER)) {
        return run_fake_gui(args);
    }

    run_all_tests();
    ExitCode::SUCCESS
}

/// Stand-in for `accshift-gui`: handles simple test subcommands so the
/// launcher can be verified end-to-end without compiling or booting the GUI.
fn run_fake_gui(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(mode) = args.next() else {
        println!("EMPTY");
        return ExitCode::SUCCESS;
    };
    let mode = mode.to_string_lossy();
    match mode.as_ref() {
        "echo-args" => {
            // Print each argument as length-prefixed UTF-8 bytes so spaces,
            // quotes, backslashes, empty strings, newlines and non-ASCII bytes
            // are checked byte for byte.
            let mut stdout = std::io::stdout().lock();
            for arg in args {
                let s = arg.to_string_lossy();
                let bytes = s.as_bytes();
                let _ = write!(stdout, "{}:", bytes.len());
                let _ = stdout.write_all(bytes);
                let _ = stdout.write_all(b"\n");
            }
            let _ = stdout.flush();
            ExitCode::SUCCESS
        }
        "exit-code" => {
            let code: u8 = args
                .next()
                .and_then(|s| s.to_string_lossy().parse().ok())
                .unwrap_or(1);
            ExitCode::from(code)
        }
        "echo-stdin" => {
            let mut buf = Vec::new();
            std::io::stdin().read_to_end(&mut buf).expect("read stdin");
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&buf).expect("write stdout");
            stdout.flush().expect("flush stdout");
            ExitCode::SUCCESS
        }
        "which-exe" => {
            let exe = std::env::current_exe().expect("current_exe");
            println!("{}", exe.file_name().expect("file_name").to_string_lossy());
            ExitCode::SUCCESS
        }
        // Starts a process of its own, says so, then hangs: a switch that
        // launched a game client.
        "hang" => {
            let mut child = Command::new(std::env::current_exe().expect("current_exe"))
                .args([MARKER, "outlive"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn grandchild");
            println!("{} {}", std::process::id(), child.id());
            std::thread::sleep(Duration::from_secs(60));
            let _ = child.wait();
            ExitCode::SUCCESS
        }
        "outlive" => {
            std::thread::sleep(Duration::from_secs(3));
            let exe = std::env::current_exe().expect("current_exe");
            fs::write(exe.with_file_name("outlived"), "").expect("write outlived");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("fake-gui: unknown mode {other}");
            ExitCode::from(2)
        }
    }
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "accshift-launcher-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn setup_pair(tag: &str, gui_filename: Option<&str>) -> (ScratchDir, PathBuf) {
    let dir = ScratchDir::new(tag);
    let launcher_src = PathBuf::from(env!("CARGO_BIN_EXE_accshift"));
    let launcher_dst = dir.path().join(LAUNCHER_NAME);
    fs::copy(&launcher_src, &launcher_dst).expect("copy launcher");

    if let Some(name) = gui_filename {
        let self_exe = std::env::current_exe().expect("current_exe");
        let gui_dst = dir.path().join(name);
        fs::copy(&self_exe, &gui_dst).expect("copy fake gui");
    }

    (dir, launcher_dst)
}

fn format_expected(args: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for a in args {
        let bytes = a.as_bytes();
        let _ = write!(out, "{}:", bytes.len());
        out.extend_from_slice(bytes);
        out.push(b'\n');
    }
    out
}

fn run_all_tests() {
    test_arguments_round_trip_byte_for_byte();
    test_zero_arguments_and_marker_as_user_arg();
    test_exit_codes_travel_through();
    test_piped_stdin_travels_through();
    test_fallback_to_cargo_name_and_gui_preference();
    test_missing_gui_prints_one_stderr_line_and_exits_1();
    test_killing_the_launcher_ends_the_command_only();
    test_symlink_resolution();
}

/// A caller that kills `accshift` on a timeout ends the command, whose pipes
/// then close, but not what the command started.
fn test_killing_the_launcher_ends_the_command_only() {
    let (dir, launcher) = setup_pair("kill", Some(GUI_NAME));
    let mut child = Command::new(&launcher)
        .arg("hang")
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn hang");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout pipe"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read pids");
    assert_eq!(line.split_whitespace().count(), 2, "got {line:?}");

    child.kill().expect("kill launcher");
    child.wait().expect("wait launcher");
    let killed = Instant::now();
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).expect("read to the end");
    assert!(
        killed.elapsed() < Duration::from_secs(20),
        "the command outlived its launcher"
    );

    let outlived = dir.path().join("outlived");
    let limit = Instant::now() + Duration::from_secs(20);
    while !outlived.exists() {
        assert!(Instant::now() < limit, "the grandchild died too");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Its executable stays locked on Windows until it has exited.
    std::thread::sleep(Duration::from_millis(500));
}

fn test_arguments_round_trip_byte_for_byte() {
    let (_dir, launcher) = setup_pair("args", Some(GUI_NAME));

    let cases: &[&[&str]] = &[
        &["--version"],
        &["--help"],
        &["platforms", "--json"],
        &["unknown-subcommand"],
        &[
            "hello world",
            "  leading and trailing  ",
            r#"a"b"#,
            r#""quoted""#,
            r#"""#,
            r"C:\trailing\backslash\",
            r"double\\",
            r#"mix\"trail\"#,
            "",
            "",
            "café",
            "日本語",
            "Привет",
            "🎮 switch",
        ],
    ];

    for case in cases {
        let out = Command::new(&launcher)
            .arg("echo-args")
            .args(*case)
            .output()
            .expect("spawn launcher");
        assert!(
            out.status.success(),
            "case {case:?} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.stdout,
            format_expected(case),
            "argument mismatch for case {case:?}: got {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

fn test_zero_arguments_and_marker_as_user_arg() {
    let (_dir, launcher) = setup_pair("empty-and-marker", Some(GUI_NAME));

    let out = Command::new(&launcher).output().expect("spawn empty");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "EMPTY");

    // Passing `--accshift-cli` as a user argument must still arrive as a user
    // argument after the launcher's own marker.
    let out = Command::new(&launcher)
        .args(["echo-args", MARKER])
        .output()
        .expect("spawn with marker arg");
    assert!(out.status.success());
    assert_eq!(out.stdout, format_expected(&[MARKER]));
}

fn test_exit_codes_travel_through() {
    let (_dir, launcher) = setup_pair("exit", Some(GUI_NAME));

    for code in [0, 1, 2, 6, 7, 42] {
        let status = Command::new(&launcher)
            .args(["exit-code", &code.to_string()])
            .status()
            .expect("spawn exit-code");
        assert_eq!(
            status.code(),
            Some(code),
            "expected exit code {code}, got {:?}",
            status.code()
        );
    }
}

fn test_piped_stdin_travels_through() {
    let (_dir, launcher) = setup_pair("stdin", Some(GUI_NAME));
    let payload = "line 1\ncafé 日本語\nline 3 with spaces & \"quotes\"\n".as_bytes();

    let mut child = Command::new(&launcher)
        .arg("echo-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn echo-stdin");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(payload)
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait echo-stdin");
    assert!(out.status.success());
    assert_eq!(out.stdout, payload);
}

fn test_fallback_to_cargo_name_and_gui_preference() {
    // Only `accshift-egui` present: fallback works (target/release layout).
    let (_dir, launcher) = setup_pair("fallback", Some(FALLBACK_NAME));
    let out = Command::new(&launcher)
        .arg("which-exe")
        .output()
        .expect("spawn fallback");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), FALLBACK_NAME);

    // Both `accshift-gui` and `accshift-egui` present: `accshift-gui` wins.
    let (dir, launcher) = setup_pair("prefer-gui", Some(GUI_NAME));
    fs::copy(
        std::env::current_exe().expect("current_exe"),
        dir.path().join(FALLBACK_NAME),
    )
    .expect("copy fallback");
    let out = Command::new(&launcher)
        .arg("which-exe")
        .output()
        .expect("spawn prefer-gui");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), GUI_NAME);
}

fn test_missing_gui_prints_one_stderr_line_and_exits_1() {
    let (_dir, launcher) = setup_pair("missing", None);
    let out = Command::new(&launcher)
        .arg("--version")
        .output()
        .expect("spawn missing");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "expected empty stdout");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "expected one line on stderr, got: {stderr:?}"
    );
    assert!(
        lines[0].contains(GUI_NAME),
        "stderr should name {GUI_NAME}, got: {stderr:?}"
    );
}

fn test_symlink_resolution() {
    let (_real_dir, real_launcher) = setup_pair("symlink-real", Some(GUI_NAME));
    let link_dir = ScratchDir::new("symlink-link");
    let link_path = link_dir.path().join(LAUNCHER_NAME);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_launcher, &link_path).expect("create symlink");
    // Windows refuses it without the developer mode or an elevated token.
    #[cfg(windows)]
    if let Err(err) = std::os::windows::fs::symlink_file(&real_launcher, &link_path) {
        eprintln!("symlink test skipped: {err}");
        return;
    }

    let out = Command::new(&link_path)
        .args(["echo-args", "through-symlink", "café"])
        .output()
        .expect("spawn via symlink");
    assert!(
        out.status.success(),
        "symlink run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, format_expected(&["through-symlink", "café"]));
}
