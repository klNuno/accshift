//! Cross-platform OS primitives built on portable crates (`sysinfo`, `open`).
//!
//! Functions here work identically on Windows, Linux and macOS. Platform-
//! specific things (Steam registry paths, UAC elevation, native pickers) live
//! in `windows.rs` and the other cfg-gated modules.

use crate::error::AppError;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

const POLL_INTERVAL_MS: u64 = 100;

/// The shared process table, or a new one when `renew` is set.
///
/// sysinfo gives an error on an OS it does not support. Nobody knows then what
/// runs, so a check answers that the process is still there: nothing touches
/// the files of a launcher that may be open.
fn with_system<R>(renew: bool, f: impl FnOnce(&mut System) -> R) -> Result<R, sysinfo::Error> {
    static SYSTEM: Mutex<Option<System>> = Mutex::new(None);
    let mut shared = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
    let system = match shared.take() {
        Some(system) if !renew => system,
        _ => System::new()?,
    };
    Ok(f(shared.insert(system)))
}

/// Shared `System` instance, refreshed in place on Windows to reuse its
/// allocations. On unix every call reads a new process table, so that a process
/// has the name its last `exec` gave it.
///
/// A full `ProcessesToUpdate::All` scan walks every process on the box. The
/// hot polling path only cares about a handful of tracked pids, so it uses
/// `with_refreshed_pids` instead. This `::All` variant is for the cold paths
/// that have to discover processes by name.
fn with_refreshed_system<R>(f: impl FnOnce(&System) -> R) -> Result<R, sysinfo::Error> {
    // Callers only read process names, pids and statuses, all of which come
    // with the bare process enumeration. The default refresh kind would also
    // collect cpu / memory / disk usage / exe for every process on the box,
    // pure waste on a path polled every 100ms during switches and every few
    // seconds by the streamer-mode watcher.
    let mut kind = ProcessRefreshKind::nothing();
    // sysinfo names a process once per pid and start time, and an `exec` keeps
    // both: a launcher seen first as the script that starts it would keep the
    // name of the shell. A new table reads every name again.
    let renew = cfg!(unix);
    if cfg!(unix) {
        // The uid `is_own` compares.
        kind = kind.with_user(UpdateKind::Always);
    }
    with_system(renew, |system| {
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        f(system)
    })
}

/// Refresh only the given pids instead of the whole table. Used by the polling
/// loop in `wait_for_process_exit`, which already knows which pids it is
/// watching, so a full scan every 100ms would be wasted work.
///
/// An empty slice means there is nothing left to watch, so we skip the refresh
/// entirely (a `::Some(&[])` refresh updates nothing but still takes the lock).
fn with_refreshed_pids<R>(pids: &[Pid], f: impl FnOnce(&System) -> R) -> Result<R, sysinfo::Error> {
    with_system(false, |system| {
        if !pids.is_empty() {
            // Only the status is read here (see `is_live`); skip the cpu /
            // memory / disk collection the default refresh kind would do.
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(pids),
                true,
                ProcessRefreshKind::nothing(),
            );
        }
        f(system)
    })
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

/// Whether a process runs in the current user's own session. Another user's
/// launcher holds another user's files, and nobody here can close it. That is
/// also how a Windows service is left alone: services have a session of their
/// own.
fn is_own(system: &System, process: &sysinfo::Process) -> bool {
    let own = system.process(Pid::from_u32(std::process::id()));
    #[cfg(windows)]
    return same_owner(
        process.session_id(),
        user_session(own.and_then(sysinfo::Process::session_id)),
    );
    #[cfg(not(windows))]
    return same_owner(process.user_id(), own.and_then(sysinfo::Process::user_id));
}

/// The session to compare with. A service has no desktop, nor has what one
/// starts, a shell over ssh for one: from there every process counts.
#[cfg(any(windows, test))]
fn user_session(own: Option<Pid>) -> Option<Pid> {
    own.filter(|session| session.as_u32() != 0)
}

/// A process that does not say belongs to the system or to another user: the
/// OS always answers for the current user's own, elevated or not. When it does
/// not answer for this very process, there is nothing to compare with.
fn same_owner<T: PartialEq>(theirs: Option<T>, own: Option<T>) -> bool {
    own.is_none() || theirs == own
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
    .unwrap_or(true)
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
    .unwrap_or_else(|_| process_names.to_vec())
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
    .unwrap_or(true)
}

/// pids of the live processes currently matching `process_name`. Used by
/// `wait_for_process_exit` to poll only the relevant entries.
fn matching_live_pids(process_name: &str) -> Result<Vec<Pid>, sysinfo::Error> {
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

/// Whether nothing here may close the process: see the Windows function.
#[cfg(target_os = "windows")]
fn out_of_reach(pid: Pid) -> bool {
    super::imp::out_of_reach(pid.as_u32())
}

/// Only Windows keeps a process of the user apart from their other programs.
#[cfg(not(target_os = "windows"))]
fn out_of_reach(_pid: Pid) -> bool {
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
    })
    .map_err(|e| AppError::ProcessList(e.to_string()))?;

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

/// Tells the launcher from other programs named like one of its processes.
#[derive(Clone, Copy)]
pub struct Picks<'a> {
    /// The names other programs have too. Any other name is enough.
    pub names: &'a [&'a str],
    /// Whether an executable is the launcher's, by its path. `None` when nobody
    /// can say: it then counts as the launcher, and is never killed.
    pub is_launcher: &'a dyn Fn(&Path) -> Option<bool>,
}

/// Whether any of `process_names` runs in the current user's own session.
pub fn own_process_running(process_names: &[&str], picks: Option<Picks<'_>>) -> bool {
    let matchers: Vec<NameMatcher> = process_names.iter().map(|n| NameMatcher::new(n)).collect();
    !own_live_matches(&matchers, picks).is_empty()
}

/// When the last of `process_names` to start did, in Unix milliseconds cut down
/// to the second. `None` when none runs in the current user's own session.
pub fn own_process_started(process_names: &[&str], picks: Option<Picks<'_>>) -> Option<u64> {
    let matchers: Vec<NameMatcher> = process_names.iter().map(|n| NameMatcher::new(n)).collect();
    scan(picks, |system| {
        system
            .processes()
            .values()
            .filter(|p| is_own_match(system, p, &matchers, picks))
            .map(|p| p.start_time() * 1000)
            .max()
    })
    .ok()?
}

/// Shut a client down before touching its files: kill every process in
/// `process_names`, wait up to `timeout_ms` for them to actually exit, then
/// sleep `settle` so exit-time flushes (config files, leveldb, ...) land on
/// disk. Returns the names of what is still alive. No-op when none of the
/// processes is running. Only the current user's own session counts, and what
/// `picks` rules out is left alone.
pub fn quit_processes_and_wait(
    process_names: &[&str],
    picks: Option<Picks<'_>>,
    timeout_ms: u32,
    settle: Duration,
) -> Vec<String> {
    quit_processes(process_names, picks, timeout_ms, settle, |process| {
        kill_live_process(process) || !out_of_reach(process.pid())
    })
}

/// [`quit_processes_and_wait`], where `end` is false for a process that nothing
/// here may close. When none but such are left, the wait is over.
fn quit_processes(
    process_names: &[&str],
    picks: Option<Picks<'_>>,
    timeout_ms: u32,
    settle: Duration,
    end: impl Fn(&sysinfo::Process) -> bool,
) -> Vec<String> {
    let matchers: Vec<NameMatcher> = process_names.iter().map(|n| NameMatcher::new(n)).collect();
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    let mut closed_any = false;
    // Scanned again after each round: a helper may start another one while
    // the client goes down.
    let timed_out = loop {
        let scanned = scan(picks, |system| {
            let (ours, doubtful): (Vec<_>, Vec<_>) = system
                .processes()
                .values()
                .filter(|p| is_own_match(system, p, &matchers, picks))
                .partition(|p| picked(p, picks) == Some(true));
            let refused = ours.iter().filter(|process| !end(process)).count();
            let watched: Vec<Pid> = ours.iter().map(|p| p.pid()).collect();
            (watched, refused, !doubtful.is_empty())
        });
        let Ok((watched, refused, doubtful)) = scanned else {
            break true;
        };
        if refused == watched.len() {
            // No wait ends what nothing here may kill.
            break doubtful || refused > 0;
        }
        closed_any = true;
        while pids_alive(&watched) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
        }
        if Instant::now() >= deadline {
            break true;
        }
    };
    if closed_any && !settle.is_zero() {
        std::thread::sleep(settle);
    }
    if timed_out {
        own_live_matches(&matchers, picks)
    } else {
        Vec::new()
    }
}

fn is_own_match(
    system: &System,
    process: &sysinfo::Process,
    matchers: &[NameMatcher],
    picks: Option<Picks<'_>>,
) -> bool {
    is_live(process)
        && matchers.iter().any(|m| m.matches(process))
        && is_own(system, process)
        && picked(process, picks) != Some(false)
}

/// See [`Picks`]. Windows may not say what a process runs.
fn picked(process: &sysinfo::Process, picks: Option<Picks<'_>>) -> Option<bool> {
    let shared = |name: &&str| NameMatcher::new(name).matches(process);
    let Some(picks) = picks.filter(|picks| picks.names.iter().any(shared)) else {
        return Some(true);
    };
    process
        .exe()
        .filter(|exe| !exe.as_os_str().is_empty())
        .and_then(picks.is_launcher)
}

/// A look at every process, with their executables when `picks` asks for them:
/// the shared system does not read those.
fn scan<R>(picks: Option<Picks<'_>>, f: impl FnOnce(&System) -> R) -> Result<R, sysinfo::Error> {
    if picks.is_some() {
        system_with_owners().map(|system| f(&system))
    } else {
        with_refreshed_system(f)
    }
}

/// The entry of `matchers` behind every live process of this session: the name
/// as the caller wrote it, which the system may cut short.
fn own_live_matches(matchers: &[NameMatcher], picks: Option<Picks<'_>>) -> Vec<String> {
    scan(picks, |system| {
        system
            .processes()
            .values()
            .filter(|p| is_own_match(system, p, matchers, picks))
            .filter_map(|p| matchers.iter().find(|m| m.matches(p)))
            .map(|m| m.target.to_string())
            .collect()
    })
    .unwrap_or_else(|_| matchers.iter().map(|m| m.target.to_string()).collect())
}

/// A pid is gone once it drops out of the table or stops being live
/// (zombie/dead, see `is_live`).
fn pids_alive(pids: &[Pid]) -> bool {
    with_refreshed_pids(pids, |system| {
        pids.iter()
            .any(|pid| system.process(*pid).is_some_and(is_live))
    })
    .unwrap_or(true)
}

/// The live processes of the current user, in their own session, whose
/// executable `picks` accepts. A process Windows says nothing about belongs to
/// someone else, or could not be ended anyway.
fn own_processes(system: &System, picks: impl Fn(&Path) -> bool) -> Vec<&sysinfo::Process> {
    let user = system
        .process(Pid::from_u32(std::process::id()))
        .and_then(sysinfo::Process::user_id);
    system
        .processes()
        .values()
        .filter(|p| is_live(p) && p.exe().is_some_and(&picks))
        .filter(|p| user.is_some() && p.user_id() == user && is_own(system, p))
        .collect()
}

/// One of the current user's processes, in their own session, whose executable
/// `picks` accepts.
#[cfg(windows)]
pub(super) fn own_process(picks: impl Fn(&Path) -> bool) -> Option<u32> {
    own_processes(&system_with_owners().ok()?, picks)
        .first()
        .map(|process| process.pid().as_u32())
}

/// Every process with its executable and its user, which the shared system
/// does not read.
fn system_with_owners() -> Result<System, sysinfo::Error> {
    let mut system = System::new()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    Ok(system)
}

/// End the current user's processes whose executable `picks` accepts. Their
/// windows are asked to close first, as their cross does, so a game can save.
/// What is still up after `close_ms` is killed, and gets `exit_ms` to go. One
/// that stays is left alone.
pub fn end_own_processes(
    picks: impl Fn(&Path) -> bool,
    close_ms: u32,
    exit_ms: u32,
) -> Result<(), AppError> {
    let scan = || system_with_owners().map_err(|e| AppError::ProcessList(e.to_string()));
    let system = scan()?;
    let asked: Vec<Pid> = own_processes(&system, &picks)
        .into_iter()
        .map(sysinfo::Process::pid)
        .filter(|pid| ask_to_close(*pid))
        .collect();
    // On Windows the table holds a handle to each process, and a process that
    // ended stays listed until the last one is closed.
    drop(system);
    if !asked.is_empty() {
        wait_for_pids(&asked, close_ms);
    }
    let system = scan()?;
    let killed: Vec<Pid> = own_processes(&system, &picks)
        .into_iter()
        .map(|process| {
            kill_live_process(process);
            process.pid()
        })
        .collect();
    drop(system);
    wait_for_pids(&killed, exit_ms);
    Ok(())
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

pub fn wait_for_process_exit(process_name: &str, timeout_ms: u32) -> bool {
    // Resolve the matching pids once (one full scan), then poll only those.
    // Refreshing the whole process table every 100ms just to re-check a couple
    // of pids is wasted work on the hot switch path.
    let Ok(tracked) = matching_live_pids(process_name) else {
        return false;
    };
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
        let system = super::system_with_owners().unwrap();
        let own = sysinfo::Pid::from_u32(std::process::id());
        let user = system.process(own).unwrap().user_id();
        assert!(user.is_some());
        let picked = super::own_processes(&system, |_| true);
        assert!(picked.iter().any(|p| p.pid() == own));
        let others: Vec<_> = picked.iter().filter(|p| p.user_id() != user).collect();
        assert!(others.is_empty(), "{} of another user", others.len());
        // The same user may be signed in twice, over remote desktop for one.
        assert!(picked.iter().all(|p| super::is_own(&system, p)));
    }

    use super::{is_allowed_url, is_streaming_process_name, name_matches};

    #[cfg(windows)]
    #[test]
    fn quitting_reports_only_what_is_still_alive() {
        use super::quit_processes_and_wait;
        use std::os::windows::process::CommandExt;
        use std::time::Duration;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let name = format!("accshift-quit-test-{}.exe", std::process::id());
        let exe = std::env::temp_dir().join(&name);
        let ping = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("PING.EXE");
        std::fs::copy(ping, &exe).unwrap();
        let mut child = std::process::Command::new(&exe)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();

        let stuck = quit_processes_and_wait(&[&name], None, 8_000, Duration::ZERO);
        assert!(stuck.is_empty(), "{stuck:?}");
        assert!(!child.wait().unwrap().success());
        assert!(quit_processes_and_wait(&[&name], None, 8_000, Duration::ZERO).is_empty());
        let _ = std::fs::remove_file(&exe);
    }

    // Regression: a game that may not be ended was waited for until the end of
    // the delay, though nothing here could close it.
    #[cfg(windows)]
    #[test]
    fn what_nothing_here_may_close_is_not_waited_for() {
        use super::quit_processes;
        use std::os::windows::process::CommandExt;
        use std::time::{Duration, Instant};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let name = format!("accshift-refused-{}.exe", std::process::id());
        let exe = std::env::temp_dir().join(&name);
        let ping = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("PING.EXE");
        std::fs::copy(ping, &exe).unwrap();
        let start = || {
            std::process::Command::new(&exe)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap()
        };
        let mut game = start();
        let refused = game.id();

        let asked = Instant::now();
        let stuck = quit_processes(&[&name], None, 8_000, Duration::ZERO, |_| false);
        let waited = asked.elapsed();
        let game_lives = game.try_wait().unwrap().is_none();

        // Another one that does close may take the first along: that is waited
        // for, as long as was asked.
        let mut helper = start();
        let asked = Instant::now();
        let mixed = quit_processes(&[&name], None, 1_000, Duration::ZERO, |process| {
            process.pid().as_u32() != refused && process.kill()
        });
        let mixed_waited = asked.elapsed();
        let helper_gone = helper.try_wait().unwrap().is_some();

        for child in [&mut game, &mut helper] {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&exe);
        assert_eq!(stuck, [name.as_str()]);
        assert!(waited < Duration::from_secs(4), "{waited:?}");
        assert!(game_lives);
        assert_eq!(mixed, [name.as_str()]);
        assert!(mixed_waited >= Duration::from_secs(1), "{mixed_waited:?}");
        assert!(helper_gone);
    }

    // A command-line tool may share its process name with the launcher, whose
    // letter case differs or not.
    #[cfg(windows)]
    #[test]
    fn a_program_of_the_same_name_elsewhere_is_left_alone() {
        use super::{own_process_running, own_process_started, quit_processes_and_wait, Picks};
        use std::os::windows::process::CommandExt;
        use std::path::Path;
        use std::time::{Duration, Instant};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let name = format!("accshift-twin-{}.exe", std::process::id());
        let root = std::env::temp_dir().join(format!("accshift-twins-{}", std::process::id()));
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32\\PING.EXE");
        let start = |folder: &str| {
            let exe = root.join(folder).join(&name);
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::copy(&ping, &exe).unwrap();
            std::process::Command::new(&exe)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap()
        };
        let mut launcher = start("app");
        let mut helper = start("app\\resources");
        let mut tool = start("bin");

        let app = root.join("app");
        let inside = |exe: &Path| Some(exe.starts_with(&app));
        let names = [name.to_uppercase()];
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let inside = Some(Picks {
            names: &names,
            is_launcher: &inside,
        });
        assert!(own_process_running(&names, inside));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let ago = now.as_millis() as u64 - own_process_started(&names, inside).unwrap();
        assert_eq!(own_process_started(&["accshift-nobody.exe"], None), None);
        let stuck = quit_processes_and_wait(&names, inside, 8_000, Duration::ZERO);
        let tool_lives = tool.try_wait().unwrap().is_none();
        let launcher_gone = !own_process_running(&names, inside);

        // One nobody can place is reported, and neither killed nor waited for.
        let unsure = Some(Picks {
            names: &names,
            is_launcher: &|_| None,
        });
        let asked = Instant::now();
        let doubtful = quit_processes_and_wait(&names, unsure, 8_000, Duration::ZERO);
        let waited = asked.elapsed();
        let tool_still_lives = tool.try_wait().unwrap().is_none();

        for child in [&mut launcher, &mut helper, &mut tool] {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(stuck.is_empty(), "{stuck:?}");
        assert!(ago < 30_000, "started {ago} ms ago");
        assert!(launcher_gone);
        assert!(tool_lives, "the tool was killed with the launcher");
        assert_eq!(doubtful, names);
        assert!(tool_still_lives);
        assert!(waited < Duration::from_secs(4), "{waited:?}");
    }

    // Regression: the kernel cuts a name at 15 bytes, and the caller compares
    // what comes back with its own. A process first seen before its `exec`
    // also kept the name it had there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_name_is_reported_as_it_was_asked_for() {
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        let name = format!("accshift-long-name-{}", std::process::id());
        let exe = std::env::temp_dir().join(&name);
        // A script waits, then becomes a program of that name.
        std::fs::copy(std::fs::canonicalize("/bin/sh").unwrap(), &exe).unwrap();
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read _; exec \"$0\" -c 'read _'"])
            .arg(&exe)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let matchers = [super::NameMatcher::new(&name)];
        assert!(super::own_live_matches(&matchers, None).is_empty());

        let mut stdin = child.stdin.take().unwrap();
        std::io::Write::write_all(&mut stdin, b"\n").unwrap();
        let comm = format!("/proc/{}/comm", child.id());
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&comm).unwrap().trim() != &name[..15] {
            assert!(Instant::now() < deadline, "the script never ran it");
            std::thread::sleep(Duration::from_millis(10));
        }
        let found = super::own_live_matches(&matchers, None);
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(&exe).unwrap();
        assert_eq!(found, [name]);
    }

    // `services.exe` only runs in the session of the system.
    #[cfg(windows)]
    #[test]
    fn a_process_of_another_session_does_not_count() {
        let me = super::Pid::from_u32(std::process::id());
        let session =
            super::with_refreshed_system(|system| system.process(me)?.session_id()).unwrap();
        if super::user_session(session).is_none() {
            // Run by a service: every session counts.
            return;
        }
        let found = super::own_live_matches(&[super::NameMatcher::new("services.exe")], None);
        assert!(found.is_empty(), "{found:?}");
        assert!(super::is_process_running("services.exe"));
    }

    #[test]
    fn only_the_same_session_is_ours() {
        use super::same_owner;
        assert!(same_owner(Some(1), Some(1)));
        assert!(!same_owner(Some(2), Some(1)));
        // Refused by the OS: the system's, or another user's.
        assert!(!same_owner(None, Some(1)));
        assert!(same_owner::<u32>(Some(2), None));
    }

    // Regression: a CLI run over ssh did not see the launcher open on the
    // desktop, and wrote session files under it.
    #[test]
    fn from_the_session_of_the_services_every_process_counts() {
        use super::{same_owner, user_session, Pid};
        let desktop = Some(Pid::from_u32(1));
        assert!(same_owner(desktop, user_session(Some(Pid::from_u32(0)))));
        assert!(!same_owner(desktop, user_session(Some(Pid::from_u32(2)))));
    }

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
