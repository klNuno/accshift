use crate::error::AppError;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(any(not(target_os = "windows"), test))]
mod appimage;
mod common;
#[cfg(target_os = "windows")]
pub mod credentials;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod packages;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
mod picker;
#[cfg(target_os = "windows")]
pub mod registry;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod secrets;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod steam_registry;
#[cfg(not(target_os = "windows"))]
mod unix;
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
mod unsupported;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) mod winsqlite;

#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
use unsupported as imp;
#[cfg(target_os = "windows")]
use windows as imp;

// ---------------------------------------------------------------------------
// Cross-platform primitives (sysinfo + open crates)
// ---------------------------------------------------------------------------

pub fn is_process_running(process_name: &str) -> bool {
    common::is_process_running(process_name)
}

/// Whether any of `process_names` is running, using one process-table scan
/// for the whole batch.
pub fn any_process_running(process_names: &[&str]) -> bool {
    common::any_process_running(process_names)
}

/// The subset of `process_names` currently running, using one process-table
/// scan for the whole batch.
pub fn running_process_names<'a>(process_names: &'a [&'a str]) -> Vec<&'a str> {
    common::running_process_names(process_names)
}

/// Kill every process in `process_names`, best effort.
pub fn kill_processes(process_names: &[&str]) {
    common::kill_processes(process_names)
}

pub use common::Picks;
#[cfg(target_os = "windows")]
pub use packages::{package_command, package_folders};

/// Only Windows has packages.
#[cfg(not(target_os = "windows"))]
pub fn package_folders(_family: &str, _application_id: &str) -> Vec<PathBuf> {
    Vec::new()
}

/// Only Windows has packages: nothing here leads to one.
#[cfg(not(target_os = "windows"))]
pub fn package_command(app_user_model_id: &str) -> std::process::Command {
    std::process::Command::new(app_user_model_id)
}

/// Whether any of `process_names` runs in the current user's own session.
pub fn own_process_running(process_names: &[&str], picks: Option<Picks<'_>>) -> bool {
    common::own_process_running(process_names, picks)
}

/// When the last of `process_names` to start did, in Unix milliseconds cut down
/// to the second. `None` when none runs in the current user's own session.
pub fn own_process_started(process_names: &[&str], picks: Option<Picks<'_>>) -> Option<u64> {
    common::own_process_started(process_names, picks)
}

/// Kill `process_names`, wait up to `timeout_ms` for them to exit, then sleep
/// `settle` so exit-time file flushes complete. Returns the names of what is
/// still alive. No-op when nothing is running. Only the current user's own
/// session counts, and what `picks` rules out is left alone.
pub fn quit_processes_and_wait(
    process_names: &[&str],
    picks: Option<Picks<'_>>,
    timeout_ms: u32,
    settle: Duration,
) -> Vec<String> {
    common::quit_processes_and_wait(process_names, picks, timeout_ms, settle)
}

/// End the current user's processes whose executable `picks` accepts: asked to
/// close, then killed after `close_ms`, then waited for `exit_ms`. One that
/// stays is left alone.
pub fn end_own_processes(
    picks: impl Fn(&Path) -> bool,
    close_ms: u32,
    exit_ms: u32,
) -> Result<(), AppError> {
    common::end_own_processes(picks, close_ms, exit_ms)
}

pub fn is_streaming_software_running() -> bool {
    common::is_streaming_software_running()
}

pub fn kill_process(process_name: &str) -> Result<(), AppError> {
    common::kill_process(process_name)
}

pub fn wait_for_process_exit(process_name: &str, timeout_ms: u32) -> bool {
    common::wait_for_process_exit(process_name, timeout_ms)
}

/// A `Command` that won't flash a console window when spawned from the GUI
/// process. `CREATE_NO_WINDOW` on Windows, plain `Command::new` elsewhere.
#[cfg(target_os = "windows")]
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    windows::hidden_command(program)
}

/// See the Windows variant above.
#[cfg(not(target_os = "windows"))]
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    std::process::Command::new(program)
}

/// Give a launcher no stdio of ours. It outlives the accshift process that
/// starts it, and a script reading `accshift switch` through a pipe would
/// otherwise wait for the launcher to exit before its read ends.
fn detach_stdio(command: &mut std::process::Command) -> &mut std::process::Command {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

/// Start a launcher (Steam, Riot Client, Battle.net, a descriptor's binary),
/// which outlives accshift and must take nothing of it along.
#[cfg(target_os = "windows")]
pub fn start_launcher(command: &mut std::process::Command) -> std::io::Result<()> {
    windows::start_launcher(command)
}

/// See the Windows variant above.
#[cfg(not(target_os = "windows"))]
pub fn start_launcher(command: &mut std::process::Command) -> std::io::Result<()> {
    unix::start_apart(command).map(drop)
}

/// [`start_launcher`], for one that may ask for administrator rights: Windows
/// then asks the user.
#[cfg(target_os = "windows")]
pub fn open_launcher(command: &mut std::process::Command) -> Result<(), AppError> {
    windows::open_launcher(command)
}

/// See the Windows variant above.
#[cfg(not(target_os = "windows"))]
pub fn open_launcher(command: &mut std::process::Command) -> Result<(), AppError> {
    start_launcher(command).map_err(|e| AppError::ProcessStart(e.to_string()))
}

/// Gives the current user the right to change what is in `folder`. Windows asks
/// them first, and nothing changes when they refuse.
#[cfg(target_os = "windows")]
pub fn grant_write_access(folder: &Path) -> Result<(), AppError> {
    windows::grant_write_access(folder)
}

/// Only Windows has the prompt this goes through.
#[cfg(not(target_os = "windows"))]
pub fn grant_write_access(folder: &Path) -> Result<(), AppError> {
    Err(AppError::ProcessStart(format!(
        "nothing here can open {}",
        folder.display()
    )))
}

/// What [`grant_write_access`] runs, so a test can run it without the prompt.
#[cfg(all(target_os = "windows", test))]
pub(crate) use windows::write_access_command;

/// Keep this process's standard handles out of every child it starts. Call
/// once at CLI start. Windows creates children with handle inheritance on, so
/// a stdout pipe the CLI got from a script reaches a launcher even through
/// `detach_stdio`. Elsewhere `detach_stdio` alone is enough.
#[cfg(target_os = "windows")]
pub fn stop_std_handle_inheritance() {
    windows::stop_std_handle_inheritance();
}

/// See the Windows variant above.
#[cfg(not(target_os = "windows"))]
pub fn stop_std_handle_inheritance() {}

pub fn open_url(url: &str) -> Result<(), AppError> {
    common::open_url(url)
}

pub fn open_folder(path: &Path) -> Result<(), AppError> {
    common::open_folder(path)
}

// ---------------------------------------------------------------------------
// Platform-specific primitives, one implementation per OS in `imp`
// ---------------------------------------------------------------------------

pub fn encrypt_secret(secret: &str) -> Result<String, AppError> {
    imp::encrypt_secret(secret)
}

pub fn decrypt_secret(secret: &str) -> Result<String, AppError> {
    imp::decrypt_secret(secret)
}

pub fn encrypt_bytes(data: &[u8]) -> Result<Vec<u8>, AppError> {
    imp::encrypt_bytes(data)
}

pub fn decrypt_bytes(data: &[u8]) -> Result<Vec<u8>, AppError> {
    imp::decrypt_bytes(data)
}

/// Remove the secret a `encrypt_secret` token refers to. On Linux/macOS this
/// deletes the backing keyring entry (a missing entry is treated as success);
/// on Windows the ciphertext is inline so there is nothing to remove.
pub fn delete_secret(token: &str) -> Result<(), AppError> {
    imp::delete_secret(token)
}

/// Remove the secret a `encrypt_bytes` token refers to. Same backend rules as
/// [`delete_secret`].
pub fn delete_bytes(token: &[u8]) -> Result<(), AppError> {
    imp::delete_bytes(token)
}

pub fn steam_installation_path() -> Result<PathBuf, AppError> {
    imp::steam_installation_path()
}

pub fn steam_executable_name() -> &'static str {
    imp::steam_executable_name()
}

pub fn steam_process_name() -> &'static str {
    imp::steam_process_name()
}

pub fn steam_web_helper_process_name() -> &'static str {
    imp::steam_web_helper_process_name()
}

pub fn steam_htmlcache_path() -> Result<PathBuf, AppError> {
    imp::steam_htmlcache_path()
}

pub fn get_auto_login_user() -> Result<String, AppError> {
    imp::get_auto_login_user()
}

pub fn set_auto_login_user(username: &str) -> Result<(), AppError> {
    imp::set_auto_login_user(username)
}

pub fn clear_auto_login_user() -> Result<(), AppError> {
    imp::clear_auto_login_user()
}

/// What became of a request for the running Steam client to exit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShutdownRequest {
    /// The request went out: only then is it worth waiting for the exit.
    pub delivered: bool,
    /// Windows asked for administrator rights on the way, granted or not.
    pub through_uac: bool,
}

/// Ask the running Steam client to exit cleanly. `elevated` asks through UAC,
/// for a client that runs as administrator; no other system has it.
pub fn request_steam_shutdown(steam_path: &Path, elevated: bool) -> ShutdownRequest {
    imp::request_steam_shutdown(steam_path, elevated)
}

pub fn launch_steam(
    steam_path: &Path,
    run_as_admin: bool,
    launch_options: &[String],
) -> Result<(), AppError> {
    imp::launch_steam(steam_path, run_as_admin, launch_options)
}

pub fn select_folder(title: &str) -> Result<String, AppError> {
    imp::select_folder(title)
}

pub fn select_file(title: &str, filter: &str) -> Result<String, AppError> {
    imp::select_file(title, filter)
}
