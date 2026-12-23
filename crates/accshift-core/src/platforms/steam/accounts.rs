use super::switch_params::CloseGame;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[cfg(not(target_os = "windows"))]
use super::vdf::vdf_set_nested_value;
use super::vdf::{
    localconfig_path, parse_vdf, set_persona_state, vdf_brace_counts, vdf_tokenize_line,
};
use crate::error::AppError;
use crate::os;

mod games;
mod running_game;
pub use games::{
    copy_game_settings, get_copyable_games, open_userdata_with_path, CopyableGame, GameSettingsCopy,
};
#[cfg(test)]
use games::{extract_appid_and_name, load_library_paths};
pub(crate) use games::{
    list_account_games, load_app_names, steam_user_data_path, NON_GAME_APP_IDS,
};
pub(super) use running_game::refuse_running_game;
use running_game::settle_running_game;

const KILL_WAIT_MS: u32 = 5000;
// Windows exits in 2-5s; the wait stops as soon as it does.
#[cfg(windows)]
const GRACEFUL_SHUTDOWN_WAIT_MS: u32 = 12_000;
// Linux/macOS need more headroom: the Snap wrapper takes 3-4s to boot before
// it even forwards -shutdown, the macOS messenger takes several seconds to
// deliver, and teardown itself has been measured above 15s on slow machines
// while Steam is still starting up. Falling back to a kill while Steam is
// rewriting its VDFs on exit risks corrupting them, so wait longer instead.
#[cfg(not(windows))]
const GRACEFUL_SHUTDOWN_WAIT_MS: u32 = 20_000;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SteamAccount {
    pub steam_id: String,
    pub account_name: String,
    pub persona_name: String,
    pub last_login_at: Option<u64>,
}

struct ParsedLoginUser {
    steam_id: String,
    account_name: String,
    persona_name: String,
    last_login_at: Option<u64>,
    is_most_recent: bool,
}

pub(crate) fn steam_id_to_account_id(steam_id64: &str) -> Option<u32> {
    let id: u64 = steam_id64.parse().ok()?;
    Some((id & 0xFFFFFFFF) as u32)
}

pub(crate) fn is_steam_running() -> bool {
    os::is_process_running(os::steam_process_name())
}

fn wait_for_process_exit(process_name: &str) -> Result<(), AppError> {
    if os::wait_for_process_exit(process_name, KILL_WAIT_MS) {
        Ok(())
    } else {
        Err(AppError::KillSteamTimeout)
    }
}

fn kill_client(process_name: &str) -> Result<(), AppError> {
    // kill_process already checks the name and waits for the processes it
    // found. Keep the second, by-name check for a respawned client.
    if let Err(AppError::SteamElevated) = os::kill_process(process_name) {
        return Err(AppError::SteamElevated);
    }
    wait_for_process_exit(process_name)
}

/// What the user asked of a stop of Steam.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopOptions {
    /// Kill the client at once instead of asking it to exit.
    pub force_kill: bool,
    /// The running game the user agreed to quit. Any other refuses the stop.
    pub close_game: CloseGame,
}

#[derive(Debug, PartialEq, Eq)]
enum StopOutcome {
    Stopped,
    NeedsElevation,
}

/// The process side of a Steam stop, injected so its order runs in tests
/// without a Steam client.
struct StopIo<'a> {
    /// Refuses the stop over a running game, or ends the game.
    settle_game: &'a dyn Fn() -> Result<(), AppError>,
    client_running: &'a dyn Fn() -> bool,
    /// Asks the client to exit; `true` asks with administrator rights.
    request_shutdown: &'a dyn Fn(bool) -> os::ShutdownRequest,
    /// Waits for the client, then its web helpers, to exit.
    wait_for_exit: &'a dyn Fn() -> bool,
    /// Kills what is left. The argument says whether the client still ran.
    kill: &'a dyn Fn(bool) -> Result<(), AppError>,
}

/// Stops Steam, its running game first. False when Steam did not run. On an
/// error the client may still be up: nothing of its own may be written.
pub(super) fn stop_steam(steam_path: &Path, options: StopOptions) -> Result<bool, AppError> {
    let names = [
        os::steam_process_name(),
        os::steam_web_helper_process_name(),
    ];
    let running = os::running_process_names(&names);
    if running.is_empty() {
        return Ok(false);
    }
    let io = StopIo {
        settle_game: &|| settle_running_game(steam_path, &options.close_game),
        client_running: &is_steam_running,
        request_shutdown: &|elevated| os::request_steam_shutdown(steam_path, elevated),
        wait_for_exit: &|| {
            os::wait_for_process_exit(names[0], GRACEFUL_SHUTDOWN_WAIT_MS)
                && os::wait_for_process_exit(names[1], 2000)
        },
        kill: &kill_steam_client_processes,
    };
    stop_client(&io, running.contains(&names[0]), options.force_kill)?;
    Ok(true)
}

/// The whole stop: the game, the client, then whether the caller may go on.
fn stop_client(io: &StopIo, client_running: bool, force_kill: bool) -> Result<(), AppError> {
    (io.settle_game)()?;
    let outcome = stop_running_steam(io, client_running, force_kill)?;
    client_gone(outcome, io.client_running)
}

fn stop_running_steam(
    io: &StopIo,
    mut client_running: bool,
    force_kill: bool,
) -> Result<StopOutcome, AppError> {
    // An orphaned web helper with no client must not go through graceful
    // shutdown: delivering `-shutdown` spawns a real client just to stop it
    // again, burning the full graceful budget. Kill the orphan directly.
    let mut uac_asked = false;
    if client_running && !force_kill {
        // Only wait when the shutdown request was actually delivered.
        // Otherwise we would burn the full timeout before the kill.
        let request = (io.request_shutdown)(false);
        uac_asked = request.through_uac;
        if request.delivered && (io.wait_for_exit)() {
            return Ok(StopOutcome::Stopped);
        }
        // The client may have exited while we waited on its helpers.
        client_running = (io.client_running)();
    }

    match (io.kill)(client_running) {
        Ok(()) => Ok(StopOutcome::Stopped),
        // The client runs as administrator: it neither hears a request sent
        // without those rights nor lets us kill it. Ask once through UAC. A
        // web helper that lags behind the client exits on its own.
        Err(AppError::SteamElevated)
            if client_running
                && !uac_asked
                && (io.request_shutdown)(true).delivered
                && ((io.wait_for_exit)() || !(io.client_running)()) =>
        {
            Ok(StopOutcome::Stopped)
        }
        Err(AppError::SteamElevated) => Ok(StopOutcome::NeedsElevation),
        Err(e) => Err(e),
    }
}

fn write_auto_login(next_username: Option<&str>) -> Result<(), AppError> {
    match next_username {
        Some(username) => os::set_auto_login_user(username),
        None => os::clear_auto_login_user(),
    }
}

// Flip the per-user AllowAutoLogin / MostRecent flags inside loginusers.vdf.
//
// On Linux and macOS, Steam treats `AutoLoginUser=""` in registry.vdf as a
// hint, not a hard rule. If any user in loginusers.vdf still has
// `AllowAutoLogin=1` and `MostRecent=1`, Steam silently logs them in at
// launch. Windows respects the registry value strictly so this step is a
// no-op there.
//
// `target` = Some(account_name) → only that user gets the flags set to 1.
// `target` = None               → all users get the flags cleared.
#[cfg(not(target_os = "windows"))]
fn set_login_user_flags(steam_path: &Path, target: Option<&str>) -> Result<(), AppError> {
    let path = steam_path.join("config").join("loginusers.vdf");
    if !path.exists() {
        return Ok(());
    }

    let content = fs::read_to_string(&path).map_err(|e| AppError::FileRead(e.to_string()))?;
    let users = parse_vdf(&content);
    if users.is_empty() {
        return Ok(());
    }

    let mut updated = content;
    for (steam_id, fields) in &users {
        let account_name = fields.get("accountname").cloned().unwrap_or_default();
        let is_target = target
            .map(|t| account_name == t && !account_name.is_empty())
            .unwrap_or(false);
        let flag = if is_target { "1" } else { "0" };
        let flagged = vdf_set_nested_value(&updated, &[steam_id.as_str(), "AllowAutoLogin"], flag)
            .and_then(|next| vdf_set_nested_value(&next, &[steam_id.as_str(), "MostRecent"], flag));
        match flagged {
            Ok(next) => updated = next,
            // Only the target's flags decide who Steam signs in. A block the
            // writer cannot reach for another user is left as it was, like
            // every release before the structural writer did.
            Err(e) if is_target => return Err(e),
            Err(_) => {}
        }
    }

    crate::storage::write_bytes_atomic(&path, updated.as_bytes()).map_err(AppError::FileRead)
}

#[cfg(target_os = "windows")]
fn set_login_user_flags(_steam_path: &Path, _target: Option<&str>) -> Result<(), AppError> {
    Ok(())
}

fn restore_auto_login_user(previous_username: &str) -> Result<(), AppError> {
    if previous_username.trim().is_empty() {
        os::clear_auto_login_user()
    } else {
        os::set_auto_login_user(previous_username)
    }
}

/// Put back the autologin an account setup cleared (`add_account` writes an
/// empty value so Steam opens on its login screen), with the matching
/// loginusers.vdf flags on Linux and macOS.
pub(super) fn restore_auto_login_after_setup(
    steam_path: &Path,
    previous_username: &str,
) -> Result<(), AppError> {
    restore_auto_login_user(previous_username)?;
    let target = (!previous_username.trim().is_empty()).then_some(previous_username);
    set_login_user_flags(steam_path, target)
}

// Switch the Steam autologin and relaunch Steam.
//
// Steam on Linux/macOS owns `registry.vdf` in memory and rewrites it at
// shutdown, so the autologin write MUST happen *after* Steam stops. On
// Windows the autologin lives in HKCU and Steam does not own it, but the
// order is the same: a stop that fails must leave the autologin as it was.
//
// `pre_launch` runs after Steam is stopped and after the autologin is
// written, so it can safely touch other Steam-owned files (e.g. persona
// state).
fn switch_autologin_and_relaunch(
    steam_path: &Path,
    next_username: Option<&str>,
    run_as_admin: bool,
    launch_options: &str,
    extra_args: &[&str],
    stop: StopOptions,
    pre_launch: Option<impl FnOnce() -> Result<(), AppError>>,
) -> Result<(), AppError> {
    let previous = os::get_auto_login_user()?;

    // A client still alive would keep its account, ignore the relaunch and
    // rewrite its files when it exits: write nothing before it is gone.
    stop_steam(steam_path, stop)?;

    let mut args = parse_launch_options(launch_options);
    args.extend(extra_args.iter().map(|s| s.to_string()));
    switch_after_stop(
        &args,
        || write_auto_login(next_username),
        || set_login_user_flags(steam_path, next_username),
        || {
            let _ = restore_auto_login_user(&previous);
        },
        || {
            if let Some(pre_launch) = pre_launch {
                pre_launch()?;
            }
            stop_respawned_client()
        },
        || revert_autologin(steam_path, &previous),
        |args| os::launch_steam(steam_path, run_as_admin, args),
    )
}

/// Whether the caller may go on after the stop. An orphaned web helper that
/// needs elevation writes none of the client's files and takes no launch
/// arguments, so it blocks nobody.
fn client_gone(
    outcome: StopOutcome,
    client_running: impl FnOnce() -> bool,
) -> Result<(), AppError> {
    match outcome {
        StopOutcome::NeedsElevation if client_running() => Err(AppError::SteamElevated),
        StopOutcome::NeedsElevation | StopOutcome::Stopped => Ok(()),
    }
}

fn stop_respawned_client() -> Result<(), AppError> {
    // Steam is single-instance: a steam.exe alive at this point (bootstrapper
    // re-exec during a graceful shutdown, updater respawn after the kill)
    // would receive our arguments (including -applaunch) over IPC and run
    // the game in the old account's session instead of relaunching. The waits
    // in `stop_steam` only track the pids they saw at the start, so re-check
    // by name and put down any newcomer before launching. A web helper left
    // over from the stop is not checked: it receives no arguments, and
    // killing it again with no client to compare against would read its
    // exit race as elevation and abort the switch.
    if is_steam_running() {
        kill_steam_client_processes(true)?;
    }
    Ok(())
}

// On either autologin failure even custom options can start a game on
// the previous account. Only a fully prepared switch gets its arguments.
fn switch_after_stop(
    args: &[String],
    write: impl FnOnce() -> Result<(), AppError>,
    flags: impl FnOnce() -> Result<(), AppError>,
    restore: impl FnOnce(),
    prepare: impl FnOnce() -> Result<(), AppError>,
    revert: impl FnOnce(),
    launch: impl FnOnce(&[String]) -> Result<(), AppError>,
) -> Result<(), AppError> {
    if let Err(e) = write() {
        let _ = launch(&[]);
        return Err(e);
    }
    if let Err(e) = flags() {
        restore();
        let _ = launch(&[]);
        return Err(e);
    }
    prepare()
        .and_then(|()| launch(args))
        .inspect_err(|_| revert())
}

pub(super) struct SwitchTarget {
    pub account_name: String,
    pub account_id: u32,
}

/// Names are case-insensitive. The supplied ID is a consistency check,
/// never a way to choose between names that Steam cannot distinguish.
pub(super) fn resolve_target(
    steam_path: &Path,
    username: &str,
    provided: Option<&str>,
) -> Result<SwitchTarget, AppError> {
    let mut matches = parse_login_users(steam_path)?
        .into_iter()
        .filter(|a| a.account_name.eq_ignore_ascii_case(username));
    let target = matches.next().ok_or_else(|| {
        AppError::FileRead(
            "Steam account not found in loginusers.vdf. Sign in to this account first.".into(),
        )
    })?;
    if matches.next().is_some() {
        return Err(AppError::FileRead(
            "Multiple Steam accounts match this username in loginusers.vdf.".into(),
        ));
    }
    if super::validate_steam_id(&target.steam_id).is_err()
        || provided.is_some_and(|id| id != target.steam_id)
    {
        return Err(AppError::InvalidSteamId);
    }
    // Taking just the low bits could write another user's localconfig.
    const INDIVIDUAL_BASE: u64 = 76_561_197_960_265_728;
    let account_id = target
        .steam_id
        .parse::<u64>()
        .ok()
        .and_then(|id| id.checked_sub(INDIVIDUAL_BASE))
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id != 0)
        .ok_or(AppError::InvalidSteamId)?;
    Ok(SwitchTarget {
        account_name: target.account_name,
        account_id,
    })
}

/// Puts back the autologin and the loginusers.vdf flags of the account signed
/// in before the switch, so registry and VDF stay consistent on a failure
/// path that comes after both were written.
fn revert_autologin(steam_path: &Path, previous: &str) {
    let _ = restore_auto_login_user(previous);
    let previous_target = (!previous.trim().is_empty()).then_some(previous);
    let _ = set_login_user_flags(steam_path, previous_target);
}

fn kill_steam_client_processes(steam_was_running: bool) -> Result<(), AppError> {
    let steam_name = os::steam_process_name();
    let helper_name = os::steam_web_helper_process_name();

    std::thread::scope(|s| {
        let steam_handle = s.spawn(|| kill_client(steam_name));
        // A helper cannot receive launch arguments. Its own exit wait is
        // enough: settle_client_stop already tolerates a helper timeout.
        let helper_result = os::kill_process(helper_name);

        let steam_result = steam_handle
            .join()
            .map_err(|_| AppError::KillSteamTimeout)?;
        settle_client_stop(steam_was_running, steam_result, helper_result)
    })
}

/// Combines the kill results of the Steam client and its web helpers.
fn settle_client_stop(
    steam_was_running: bool,
    steam_result: Result<(), AppError>,
    helper_result: Result<(), AppError>,
) -> Result<(), AppError> {
    steam_result?;
    // The main client is confirmed gone here. A web helper that merely
    // lagged past its wait (KillSteamTimeout) is benign: orphaned
    // steamwebhelper processes exit on their own once the client is dead,
    // and failing the whole stop on that would leave Steam closed with the
    // caller never relaunching it.
    //
    // A helper "elevation" after we killed a running client is not one
    // either: the helpers inherit the client's token, so they are no more
    // privileged than the steam.exe we just stopped. TerminateProcess
    // returns access denied on a Chromium child that is already exiting,
    // which kill_process reads as elevation. Only an orphan helper, with no
    // client to compare against, can genuinely need elevation.
    match helper_result {
        Ok(()) | Err(AppError::KillSteamTimeout) => Ok(()),
        Err(AppError::SteamElevated) if steam_was_running => Ok(()),
        Err(e) => Err(e),
    }
}

fn parse_launch_options(launch_options: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes: Option<char> = None;
    let mut escaped = false;

    for ch in launch_options.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }

        match ch {
            '\\' if in_quotes != Some('\'') => {
                escaped = true;
            }
            '"' | '\'' => match in_quotes {
                Some(quote) if quote == ch => in_quotes = None,
                Some(_) => current.push(ch),
                None => in_quotes = Some(ch),
            },
            c if c.is_whitespace() && in_quotes.is_none() => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }

    if escaped {
        current.push('\\');
    }
    if !current.is_empty() {
        args.push(current);
    }

    args
}

pub fn get_current_account_name(steam_path: &Path) -> Result<String, AppError> {
    Ok(current_account(&parse_login_users(steam_path)?))
}

/// The account Steam signs in: the `MostRecent` entry, else the one with the
/// latest login. Entries with no account name never count.
fn current_account(users: &[ParsedLoginUser]) -> String {
    let named = || users.iter().filter(|user| !user.account_name.is_empty());
    if let Some(user) = named().find(|user| user.is_most_recent) {
        return user.account_name.clone();
    }
    let mut latest: Option<&ParsedLoginUser> = None;
    for user in named() {
        // Strictly later only: on a tie the first entry seen stays.
        if latest
            .is_none_or(|best| user.last_login_at.unwrap_or(0) > best.last_login_at.unwrap_or(0))
        {
            latest = Some(user);
        }
    }
    latest
        .map(|user| user.account_name.clone())
        .unwrap_or_default()
}

pub fn get_accounts(steam_path: &Path) -> Result<Vec<SteamAccount>, AppError> {
    let (accounts, _) = get_accounts_snapshot(steam_path)?;
    Ok(accounts)
}

pub fn get_accounts_snapshot(steam_path: &Path) -> Result<(Vec<SteamAccount>, String), AppError> {
    let users = parse_login_users(steam_path)?;
    let current = current_account(&users);

    let mut accounts: Vec<SteamAccount> = users
        .into_iter()
        .map(|user| SteamAccount {
            steam_id: user.steam_id,
            account_name: user.account_name,
            persona_name: user.persona_name,
            last_login_at: user.last_login_at,
        })
        .collect();
    accounts.sort_by(|a, b| a.account_name.cmp(&b.account_name));
    Ok((accounts, current))
}

fn parse_login_users(steam_path: &Path) -> Result<Vec<ParsedLoginUser>, AppError> {
    let loginusers_path = steam_path.join("config").join("loginusers.vdf");
    if !loginusers_path.exists() {
        return Ok(Vec::new());
    }

    let content =
        fs::read_to_string(&loginusers_path).map_err(|e| AppError::FileRead(e.to_string()))?;

    let parsed = parse_vdf(&content);

    let users: Vec<ParsedLoginUser> = parsed
        .into_iter()
        .map(|(steam_id, data)| ParsedLoginUser {
            steam_id,
            account_name: data.get("accountname").cloned().unwrap_or_default(),
            persona_name: data.get("personaname").cloned().unwrap_or_default(),
            last_login_at: data.get("timestamp").and_then(|ts| ts.parse::<u64>().ok()),
            is_most_recent: data.get("mostrecent").map(|v| v == "1").unwrap_or(false),
        })
        .collect();

    Ok(users)
}

/// Removes the block for `steam_id` from a loginusers.vdf string.
///
/// Brace accounting counts the real `{`/`}` on each line (skipping braces
/// inside quoted strings) instead of assuming each brace sits alone on its
/// own line. That keeps the normal Steam layout working while also handling
/// VDF condensed by third-party tools, where the opening brace can share the
/// key line (e.g. `"<steamid>" {`). Without this, the inline brace was never
/// counted, depth drifted by one, and the skip never terminated, silently
/// deleting every account after the target.
fn remove_loginuser_entry(content: &str, steam_id: &str) -> (String, bool) {
    let mut out: Vec<&str> = Vec::new();
    let mut depth: i32 = 0;
    let mut skipping = false;
    // Depth the target block must fall back to for the skip to end. Set when
    // the target's opening brace is seen (it may share the key line).
    let mut skip_end_depth: i32 = 0;
    // True once the target key was matched but its `{` has not appeared yet
    // (only happens when the brace is on its own line).
    let mut awaiting_open = false;
    let mut removed = false;

    for line in content.lines() {
        let (opens, closes) = vdf_brace_counts(line);
        let (opens, closes) = (opens as i32, closes as i32);

        if skipping {
            // The block's own braces were already absorbed when the key line
            // was matched (if inline) or while awaiting/inside it. Walk depth
            // down until it returns to where the block started.
            depth += opens - closes;
            if depth <= skip_end_depth {
                skipping = false;
            }
            continue;
        }

        if awaiting_open {
            // The key matched on the previous line; this line carries its
            // opening brace. From here the regular skip logic takes over.
            depth += opens - closes;
            awaiting_open = false;
            skipping = true;
            if depth <= skip_end_depth {
                // Degenerate single-line block `{ ... }`; nothing more to skip.
                skipping = false;
            }
            continue;
        }

        // A top-level account key sits at depth 1 (inside the root "users"
        // block). Match it before counting this line's braces so the key's
        // own inline `{` is attributed to the block being removed.
        let is_target = depth == 1
            && vdf_tokenize_line(line.trim()).first().map(String::as_str) == Some(steam_id);

        if is_target {
            removed = true;
            skip_end_depth = depth;
            if opens > 0 {
                // Inline brace: the block opens on the key line. Account for
                // this line's net braces and start skipping the body.
                depth += opens - closes;
                if depth > skip_end_depth {
                    skipping = true;
                }
                // If depth did not rise (e.g. `"id" {}`), the block is already
                // closed and there is nothing further to skip.
            } else {
                // Brace lands on the next line.
                awaiting_open = true;
            }
            continue;
        }

        out.push(line);
        depth += opens - closes;
    }

    let mut rebuilt = out.join("\n");
    if content.ends_with('\n') {
        rebuilt.push('\n');
    }

    (rebuilt, removed)
}

pub fn switch_account(
    steam_path: &Path,
    username: &str,
    run_as_admin: bool,
    launch_options: &str,
    stop: StopOptions,
) -> Result<(), AppError> {
    switch_autologin_and_relaunch(
        steam_path,
        Some(username),
        run_as_admin,
        launch_options,
        &[],
        stop,
        None::<fn() -> Result<(), AppError>>,
    )
}

pub fn switch_account_and_launch_game(
    steam_path: &Path,
    username: &str,
    app_id: &str,
    run_as_admin: bool,
    launch_options: &str,
    stop: StopOptions,
) -> Result<(), AppError> {
    if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::FileRead("Invalid app id".into()));
    }
    switch_autologin_and_relaunch(
        steam_path,
        Some(username),
        run_as_admin,
        launch_options,
        &["-applaunch", app_id],
        stop,
        None::<fn() -> Result<(), AppError>>,
    )
}

pub fn add_account(
    steam_path: &Path,
    run_as_admin: bool,
    launch_options: &str,
    stop: StopOptions,
) -> Result<(), AppError> {
    switch_autologin_and_relaunch(
        steam_path,
        None,
        run_as_admin,
        launch_options,
        &[],
        stop,
        None::<fn() -> Result<(), AppError>>,
    )
}

pub fn forget_account(
    steam_path: &Path,
    steam_id: &str,
    stop: StopOptions,
) -> Result<(), AppError> {
    forget_account_with(steam_path, steam_id, || stop_steam(steam_path, stop))
}

/// `forget_account` with the Steam stop injected, so the read/stop/write order
/// can be tested without a real client.
fn forget_account_with(
    steam_path: &Path,
    steam_id: &str,
    stop: impl FnOnce() -> Result<bool, AppError>,
) -> Result<(), AppError> {
    // Remove account entry from loginusers.vdf.
    let loginusers_path = steam_path.join("config").join("loginusers.vdf");
    if !loginusers_path.exists() {
        return Ok(());
    }
    let read =
        || fs::read_to_string(&loginusers_path).map_err(|e| AppError::FileRead(e.to_string()));
    // This first read only decides whether Steam has to be stopped at all.
    if !remove_loginuser_entry(&read()?, steam_id).1 {
        return Ok(());
    }

    // Steam keeps loginusers.vdf in memory and rewrites it on exit. Editing it
    // while Steam runs silently resurrects the entry. Stop Steam first
    // (graceful, then kill); it stays closed afterwards.
    stop()?;

    // Read again: what Steam flushed while it shut down (MostRecent,
    // timestamps, an account added this session) must survive the edit.
    let (updated, removed) = remove_loginuser_entry(&read()?, steam_id);
    if removed {
        crate::storage::write_bytes_atomic(&loginusers_path, updated.as_bytes())
            .map_err(AppError::FileRead)?;
    }

    Ok(())
}

fn prepare_mode(
    steam_path: &Path,
    username: &str,
    steam_id: &str,
    mode: &str,
) -> Result<(SwitchTarget, &'static str), AppError> {
    let state = match mode {
        "invisible" => "7",
        "online" => "1",
        _ => return Err(AppError::FileRead("Invalid Steam persona mode".into())),
    };
    let target = resolve_target(
        steam_path,
        username,
        (!steam_id.is_empty()).then_some(steam_id),
    )?;
    super::vdf::prepare_persona_state(steam_path, target.account_id, state)?;
    Ok((target, state))
}

pub fn switch_account_mode(
    steam_path: &Path,
    username: &str,
    steam_id: &str,
    mode: &str,
    run_as_admin: bool,
    launch_options: &str,
    stop: StopOptions,
) -> Result<(), AppError> {
    let (target, state) = prepare_mode(steam_path, username, steam_id, mode)?;
    let account_id = target.account_id;
    let mut replaced = None;
    let result = switch_autologin_and_relaunch(
        steam_path,
        Some(&target.account_name),
        run_as_admin,
        launch_options,
        &[],
        stop,
        Some(|| {
            replaced = Some(set_persona_state(steam_path, account_id, state)?);
            Ok(())
        }),
    );

    // A failed relaunch must not change the mode on the next sign-in.
    if result.is_err() {
        if let Some(previous) = replaced {
            let _ = crate::storage::write_bytes_atomic(
                &localconfig_path(steam_path, account_id),
                previous.as_bytes(),
            );
        }
    }
    result
}

/// Delete Steam's web cache with Steam stopped the way a switch stops it
/// (graceful first, so it is not killed mid-write of its VDFs), then start it
/// again, as a switch does, if it was running.
pub fn clear_integrated_browser_cache(
    steam_path: &Path,
    run_as_admin: bool,
    launch_options: &str,
    stop: StopOptions,
) -> Result<(), AppError> {
    let steam_was_running = is_steam_running();
    clear_integrated_browser_cache_with(
        &os::steam_htmlcache_path()?,
        || stop_steam(steam_path, stop),
        || {
            if steam_was_running {
                let args = parse_launch_options(launch_options);
                os::launch_steam(steam_path, run_as_admin, &args)
            } else {
                Ok(())
            }
        },
    )
}

fn clear_integrated_browser_cache_with(
    htmlcache_path: &Path,
    stop: impl FnOnce() -> Result<bool, AppError>,
    relaunch: impl FnOnce() -> Result<(), AppError>,
) -> Result<(), AppError> {
    let stopped = stop()?;

    let removed = if htmlcache_path.exists() {
        fs::remove_dir_all(htmlcache_path).map_err(|e| AppError::FileRead(e.to_string()))
    } else {
        Ok(())
    };
    // Steam comes back even when the delete failed: the user asked for a
    // cache clear, not for Steam to stay closed.
    if stopped {
        relaunch()?;
    }
    removed
}

#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod tests;
