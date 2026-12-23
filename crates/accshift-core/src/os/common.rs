//! Cross-platform OS primitives built on portable crates (`sysinfo`, `open`).
//!
//! Functions here work identically on Windows, Linux and macOS. Platform-
//! specific things (Steam registry paths, UAC elevation, native pickers) live
//! in `windows.rs` and the other cfg-gated modules.

use crate::error::AppError;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use sysinfo::{
    Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, Signal, System, UpdateKind,
};

const POLL_INTERVAL_MS: u64 = 100;

fn system_mutex() -> &'static Mutex<System> {
    static SYSTEM: OnceLock<Mutex<System>> = OnceLock::new();
    SYSTEM.get_or_init(|| {
        Mutex::new(System::new_with_specifics(
            RefreshKind::default().with_processes(ProcessRefreshKind::default()),
        ))
    })
}

/// Shared `System` instance. Rebuilding one per call re-allocates the whole
/// process table; `wait_for_process_exit` polls every 100ms so this path is
/// hot during switches. Refreshing in place reuses the allocations.
///
/// A full `ProcessesToUpdate::All` scan walks every process on the box. The
/// hot polling path only cares about a handful of tracked pids, so it uses
/// `with_refreshed_pids` instead. This `::All` variant is for the cold paths
/// that have to discover processes by name.
fn with_refreshed_system<R>(f: impl FnOnce(&System) -> R) -> R {
    let mut system = system_mutex().lock().unwrap_or_else(|e| e.into_inner());
    // Callers only read process names, pids and statuses, all of which come
    // with the bare process enumeration. The default refresh kind would also
    // collect cpu / memory / disk usage / exe for every process on the box,
    // pure waste on a path polled every 100ms during switches and every few
    // seconds by the streamer-mode watcher.
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    f(&system)
}

/// Refresh only the given pids instead of the whole table. Used by the polling
/// loop in `wait_for_process_exit`, which already knows which pids it is
/// watching, so a full scan every 100ms would be wasted work.
///
/// An empty slice means there is nothing left to watch, so we skip the refresh
/// entirely (a `::Some(&[])` refresh updates nothing but still takes the lock).
fn with_refreshed_pids<R>(pids: &[Pid], f: impl FnOnce(&System) -> R) -> R {
    let mut system = system_mutex().lock().unwrap_or_else(|e| e.into_inner());
    if !pids.is_empty() {
        // Only the status is read here (see `is_live`); skip the cpu / memory
        // / disk collection the default refresh kind would do.
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(pids),
            true,
            ProcessRefreshKind::nothing(),
        );
    }
    f(&system)
}

/// Zombies and dead-but-unreaped processes still show up in the process
/// table. They hold no files or sockets, so for "is Steam still around"
/// purposes they count as gone. Treating them as alive turns a slow Snap
/// teardown into a bogus "Steam is elevated" error.
fn is_live(process: &sysinfo::Process) -> bool {
    !matches!(
        process.status(),
        sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead
    )
}

/// Holds the lowercased "`<target>` (" prefix used to match CEF helper
/// variants on macOS. Computed once per scan (not per process) so the hot
/// loops in `kill_process` / `is_process_running` don't re-allocate it for
/// every entry in the process table.
///
/// On non-macOS targets the helper matching is dead, so this is `None`.
struct NameMatcher<'a> {
    target: &'a str,
    helper_prefix: Option<String>,
}

impl<'a> NameMatcher<'a> {
    fn new(target: &'a str) -> Self {
        let helper_prefix = if cfg!(target_os = "macos") {
            Some(target.to_lowercase() + " (")
        } else {
            None
        };
        Self {
            target,
            helper_prefix,
        }
    }

    fn matches(&self, process: &sysinfo::Process) -> bool {
        let name = process.name().to_string_lossy();
        if name_matches(&name, self.target, cfg!(target_os = "linux")) {
            return true;
        }
        // CEF on macOS spawns "Steam Helper", "Steam Helper (GPU)", "Steam
        // Helper (Renderer)", etc. Match the variants so we kill the whole
        // tree, not just the parent (which usually cascades but not always
        // under sandbox).
        let Some(prefix_lower) = &self.helper_prefix else {
            return false;
        };
        let name_lower = name.to_lowercase();
        name_lower.starts_with(prefix_lower.as_str()) && name_lower.ends_with(')')
    }
}

/// Longest process name the Linux kernel keeps (`TASK_COMM_LEN` minus the
/// NUL); sysinfo reports that truncated name.
const LINUX_COMM_LEN: usize = 15;

/// Case-insensitive name comparison. On Linux a target longer than the kernel
/// name is compared on its first 15 bytes, or `heroic-games-launcher` would
/// never match the `heroic-games-la` the kernel reports.
fn name_matches(name: &str, target: &str, truncated_names: bool) -> bool {
    if name.eq_ignore_ascii_case(target) {
        return true;
    }
    truncated_names
        && target.len() > LINUX_COMM_LEN
        && name.len() == LINUX_COMM_LEN
        && name
            .as_bytes()
            .eq_ignore_ascii_case(&target.as_bytes()[..LINUX_COMM_LEN])
}

pub fn is_process_running(process_name: &str) -> bool {
    any_process_running(&[process_name])
}

/// Whether any of `process_names` has a live process, with a single process
/// table refresh for the whole batch. Platforms watching several executables
/// (launcher + services + helpers) should prefer this over calling
/// `is_process_running` once per name.
pub fn any_process_running(process_names: &[&str]) -> bool {
    let matchers: Vec<NameMatcher> = process_names.iter().map(|n| NameMatcher::new(n)).collect();
    with_refreshed_system(|system| {
        system
            .processes()
            .values()
            .any(|p| is_live(p) && matchers.iter().any(|m| m.matches(p)))
    })
}

/// The subset of `process_names` that currently has a live process, resolved
/// with a single process-table refresh for the whole batch. Callers that need
/// the matching names (log details, diagnostics) should prefer this over one
/// `is_process_running` call per name.
pub fn running_process_names<'a>(process_names: &'a [&'a str]) -> Vec<&'a str> {
    let matchers: Vec<NameMatcher> = process_names.iter().map(|n| NameMatcher::new(n)).collect();
    with_refreshed_system(|system| {
        matchers
            .iter()
            .filter(|matcher| {
                system
                    .processes()
                    .values()
                    .any(|p| is_live(p) && matcher.matches(p))
            })
            .map(|matcher| matcher.target)
            .collect()
    })
}

/// Executable names (lowercased, extension stripped) of streaming/recording
/// software whose presence flips the UI into streamer mode. Windows reports
/// e.g. "Streamlabs OBS.exe" and "XSplit.Core.exe", so the match lowercases and
/// drops a trailing ".exe" before comparing.
const STREAMING_SOFTWARE: &[&str] = &[
    "obs",            // Linux / macOS
    "obs64",          // Windows 64-bit
    "obs32",          // Windows 32-bit
    "streamlabs obs", // Streamlabs Desktop
    "xsplit.core",    // XSplit Broadcaster
    "xsplit.broadcaster",
    "wirecast",
    "twitchstudio",
    "twitch studio",
];

/// Whether a process name matches known streaming software. Lowercases and
/// strips a trailing ".exe" so Windows ("OBS64.exe") and Unix ("obs") report
/// the same way.
fn is_streaming_process_name(name: &str) -> bool {
    // Process names are ASCII in practice, and this runs for every entry in
    // the process table on every streamer-mode poll. Compare in place instead
    // of allocating a lowercased copy per process.
    if name.is_ascii() {
        let stem = if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
            &name[..name.len() - 4]
        } else {
            name
        };
        return STREAMING_SOFTWARE
            .iter()
            .any(|s| s.eq_ignore_ascii_case(stem));
    }
    let name = name.to_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(name.as_str());
    STREAMING_SOFTWARE.contains(&stem)
}

/// Whether any known streaming/recording app is running right now. Backs the UI
/// streamer mode, which blurs on-screen identifiers while the user is live.
pub fn is_streaming_software_running() -> bool {
    with_refreshed_system(|system| {
        system.processes().values().any(|process| {
            is_live(process) && is_streaming_process_name(&process.name().to_string_lossy())
        })
    })
}

/// pids of the live processes currently matching `process_name`. Used by
/// `wait_for_process_exit` to poll only the relevant entries.
fn matching_live_pids(process_name: &str) -> Vec<Pid> {
    let matcher = NameMatcher::new(process_name);
    with_refreshed_system(|system| {
        system
            .processes()
            .values()
            .filter(|p| matcher.matches(p) && is_live(p))
            .map(sysinfo::Process::pid)
            .collect()
    })
}

/// Kill one process: sysinfo's kill first (`taskkill /F` on Windows), then
/// the platform's own terminate when that was refused.
fn kill_live_process(process: &sysinfo::Process) -> bool {
    process.kill_with(Signal::Kill).unwrap_or(false)
        || process.kill()
        || terminate_pid(process.pid())
}

#[cfg(target_os = "windows")]
fn terminate_pid(pid: Pid) -> bool {
    super::imp::terminate_pid(pid.as_u32())
}

#[cfg(not(target_os = "windows"))]
fn terminate_pid(_pid: Pid) -> bool {
    false
}

pub fn kill_process(process_name: &str) -> Result<(), AppError> {
    let matcher = NameMatcher::new(process_name);
    let any_failure = with_refreshed_system(|system| {
        let procs: Vec<&sysinfo::Process> = system
            .processes()
            .values()
            .filter(|p| matcher.matches(p) && is_live(p))
            .collect();
        if procs.is_empty() {
            return None;
        }

        // Graceful shutdown is the caller's responsibility (see
        // `request_steam_shutdown`). When we reach here, the caller wants the
        // process gone now. Send SIGKILL directly. SIGTERM lets Steam run its
        // exit handlers, which on macOS take >5 seconds and trip the wait
        // below, even though the kill itself succeeded.
        let mut any_failure = false;
        for proc in &procs {
            if !kill_live_process(proc) {
                any_failure = true;
            }
        }
        Some(any_failure)
    });

    let Some(any_failure) = any_failure else {
        return Ok(());
    };

    // Give the targets a moment to exit, then check if any are still alive.
    if wait_for_process_exit(process_name, 5_000) {
        return Ok(());
    }

    // A kill that "failed" on a process which is now gone was just a race
    // with its own exit, not a permissions problem.
    if any_failure && is_process_running(process_name) {
        // Common on Windows when the target runs elevated.
        Err(AppError::SteamElevated)
    } else {
        Err(AppError::KillSteamTimeout)
    }
}

/// Kill every process in `process_names`, best effort. Failures are ignored:
/// callers that need a guarantee re-check with `any_process_running`.
pub fn kill_processes(process_names: &[&str]) {
    for process_name in process_names {
        let _ = kill_process(process_name);
    }
}

/// Shut a client down before touching its files: kill every process in
/// `process_names`, wait up to `timeout_ms` for each to actually exit, then
/// sleep `settle` so exit-time flushes (config files, leveldb, ...) land on
/// disk. No-op when none of the processes is running.
pub fn quit_processes_and_wait(process_names: &[&str], timeout_ms: u32, settle: Duration) {
    let matchers: Vec<NameMatcher> = process_names.iter().map(|n| NameMatcher::new(n)).collect();
    // One snapshot: kill every live matching process across all names.
    let killed_any = with_refreshed_system(|system| {
        let mut killed = false;
        for p in system.processes().values() {
            if is_live(p) && matchers.iter().any(|m| m.matches(p)) {
                kill_live_process(p);
                killed = true;
            }
        }
        killed
    });
    if !killed_any {
        return;
    }
    for process_name in process_names {
        wait_for_process_exit(process_name, timeout_ms);
    }
    if !settle.is_zero() {
        std::thread::sleep(settle);
    }
}

/// The live processes of the current user whose executable `picks` accepts. A
/// process Windows says nothing about belongs to someone else, or could not be
/// ended anyway.
fn own_processes(system: &System, picks: impl Fn(&Path) -> bool) -> Vec<&sysinfo::Process> {
    let user = system
        .process(Pid::from_u32(std::process::id()))
        .and_then(sysinfo::Process::user_id);
    system
        .processes()
        .values()
        .filter(|p| is_live(p) && p.exe().is_some_and(&picks))
        .filter(|p| user.is_some() && p.user_id() == user)
        .collect()
}

/// Every process with its executable and its user, which the shared system
/// does not read.
fn system_with_owners() -> System {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    system
}

/// End the current user's processes whose executable `picks` accepts. Their
/// windows are asked to close first, as their cross does, so a game can save.
/// What is still up after `close_ms` is killed, and gets `exit_ms` to go. One
/// that stays is left alone.
pub fn end_own_processes(picks: impl Fn(&Path) -> bool, close_ms: u32, exit_ms: u32) {
    let asked: Vec<Pid> = own_processes(&system_with_owners(), &picks)
        .into_iter()
        .map(sysinfo::Process::pid)
        .filter(|pid| ask_to_close(*pid))
        .collect();
    if !asked.is_empty() {
        wait_for_pids(&asked, close_ms);
    }
    let killed: Vec<Pid> = own_processes(&system_with_owners(), &picks)
        .into_iter()
        .map(|process| {
            kill_live_process(process);
            process.pid()
        })
        .collect();
    wait_for_pids(&killed, exit_ms);
}

/// False when `pid` has no window to ask.
#[cfg(target_os = "windows")]
fn ask_to_close(pid: Pid) -> bool {
    super::imp::ask_to_close(pid.as_u32())
}

#[cfg(not(target_os = "windows"))]
fn ask_to_close(_pid: Pid) -> bool {
    false
}

/// Whether all of `pids` are gone within `timeout_ms`.
fn wait_for_pids(pids: &[Pid], timeout_ms: u32) -> bool {
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    loop {
        if !pids_alive(pids) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
    }
}

/// A pid is gone once it drops out of the table or stops being live
/// (zombie/dead, see `is_live`).
fn pids_alive(pids: &[Pid]) -> bool {
    with_refreshed_pids(pids, |system| {
        pids.iter()
            .any(|pid| system.process(*pid).is_some_and(is_live))
    })
}

pub fn wait_for_process_exit(process_name: &str, timeout_ms: u32) -> bool {
    // Resolve the matching pids once (one full scan), then poll only those.
    // Refreshing the whole process table every 100ms just to re-check a couple
    // of pids is wasted work on the hot switch path.
    let tracked = matching_live_pids(process_name);
    if tracked.is_empty() {
        return true;
    }

    wait_for_pids(&tracked, timeout_ms)
}

/// Schemes the app legitimately opens: web links, mail, and the Steam /
/// Roblox protocol handlers. Everything else (file://, raw paths, arbitrary
/// protocol handlers) is rejected. Any UI action that opens a link reaches it.
const ALLOWED_URL_SCHEMES: &[&str] = &["http", "https", "mailto", "steam", "roblox-player"];

fn is_allowed_url(url: &str) -> bool {
    let Some((scheme, _)) = url.trim().split_once(':') else {
        return false;
    };
    ALLOWED_URL_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str())
}

pub fn open_url(url: &str) -> Result<(), AppError> {
    // Surrounding whitespace (e.g. a copy-pasted " https://… ") would otherwise
    // turn the scheme into " https" and trip the allowlist. Trim once and feed
    // the cleaned value to both the check and the launcher.
    let url = url.trim();
    if !is_allowed_url(url) {
        return Err(AppError::ProcessStart(format!(
            "Refusing to open URL with disallowed scheme: {url}"
        )));
    }
    open_detached(url.as_ref()).map_err(|e| AppError::ProcessStart(e.to_string()))
}

pub fn open_folder(path: &Path) -> Result<(), AppError> {
    open_detached(path.as_os_str()).map_err(|e| AppError::FolderOpen(e.to_string()))
}

fn open_detached(target: &std::ffi::OsStr) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        return super::unix::open_outside_image(target);
    }
    open::that_detached(target)
}

#[cfg(test)]
mod tests {
    // Whatever runs on this machine: a process of another user, or one
    // Windows says nothing about, is never picked.
    #[test]
    fn only_the_processes_of_this_user_are_picked() {
        let system = super::system_with_owners();
        let own = sysinfo::Pid::from_u32(std::process::id());
        let user = system.process(own).unwrap().user_id();
        assert!(user.is_some());
        let picked = super::own_processes(&system, |_| true);
        assert!(picked.iter().any(|p| p.pid() == own));
        let others: Vec<_> = picked.iter().filter(|p| p.user_id() != user).collect();
        assert!(others.is_empty(), "{} of another user", others.len());
    }

    use super::{is_allowed_url, is_streaming_process_name, name_matches};

    // Regression: a Linux profile naming a process longer than 15 bytes
    // never matched, so the engine wrote session files under a running
    // launcher.
    #[test]
    fn a_long_target_matches_the_truncated_linux_name() {
        assert!(name_matches(
            "heroic-games-la",
            "heroic-games-launcher",
            true
        ));
        assert!(name_matches(
            "Heroic-Games-La",
            "heroic-games-launcher",
            true
        ));
        assert!(!name_matches(
            "heroic-games-la",
            "heroic-games-launcher",
            false
        ));
        assert!(!name_matches(
            "heroic-games-l",
            "heroic-games-launcher",
            true
        ));
        assert!(!name_matches("heroic-games-la", "heroic-games-la-x", false));
    }

    #[test]
    fn short_targets_still_need_the_exact_name() {
        assert!(name_matches("steam", "Steam", true));
        assert!(!name_matches("steamwebhelper", "steam", true));
    }

    #[test]
    fn detects_streaming_software_across_platforms() {
        // Windows reports the ".exe" suffix and mixed case; Unix reports bare
        // lowercase names. Both must match.
        assert!(is_streaming_process_name("OBS64.exe"));
        assert!(is_streaming_process_name("obs"));
        assert!(is_streaming_process_name("Streamlabs OBS.exe"));
        assert!(is_streaming_process_name("XSplit.Core.exe"));
        assert!(is_streaming_process_name("Twitch Studio.exe"));
    }

    #[test]
    fn ignores_unrelated_processes() {
        assert!(!is_streaming_process_name("steam.exe"));
        assert!(!is_streaming_process_name("chrome"));
        assert!(!is_streaming_process_name("obsidian.exe"));
        assert!(!is_streaming_process_name(""));
    }

    #[test]
    fn allows_expected_schemes() {
        assert!(is_allowed_url("https://example.com"));
        assert!(is_allowed_url("http://example.com"));
        assert!(is_allowed_url("HTTPS://example.com"));
        assert!(is_allowed_url("mailto:user@example.com"));
        assert!(is_allowed_url("steam://rungameid/730"));
        assert!(is_allowed_url("roblox-player:1+launchmode:play"));
    }

    #[test]
    fn allows_space_padded_url() {
        // Leading/trailing whitespace must not turn the scheme into " https".
        assert!(is_allowed_url(" https://example.com"));
        assert!(is_allowed_url("https://example.com "));
        assert!(is_allowed_url("\t https://example.com \n"));
    }

    #[test]
    fn rejects_dangerous_targets() {
        assert!(!is_allowed_url("file:///etc/passwd"));
        assert!(!is_allowed_url("C:\\Windows\\System32\\evil.exe"));
        assert!(!is_allowed_url("javascript:alert(1)"));
        assert!(!is_allowed_url("ms-settings:windowsupdate"));
        assert!(!is_allowed_url("no-colon-at-all"));
        assert!(!is_allowed_url(""));
    }
}
