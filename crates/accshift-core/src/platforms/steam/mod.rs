use crate::config;
use crate::error::{AppError, PlatformError, PlatformErrorKind};
use crate::os;
use crate::platforms::{
    log_platform_error, log_platform_failure, log_platform_info, PlatformService, SetupStatus,
};
use crate::{AppContext, AppCtx};
pub mod accounts;
pub mod bans;
pub mod bulk_edit;
pub mod cs2_bridge;
pub mod profile;
pub mod session;
pub mod switch_params;
pub mod vdf;
pub mod verification;

mod api_key;
mod install;
mod setup;

#[allow(unused_imports)]
use self::api_key::*;
#[allow(unused_imports)]
use self::install::*;
#[cfg(test)]
use self::setup::*;

pub use self::api_key::{has_api_key, set_api_key};
pub use self::install::{
    classify_steam_folder, get_steam_path, select_steam_path, set_steam_path, SteamFolder,
    STEAM_PATH_NEVER_SIGNED_IN, STEAM_PATH_NOT_A_DIRECTORY, STEAM_PATH_NOT_STEAM,
};
pub use self::setup::{begin_account_setup, cancel_account_setup, get_account_setup_status};

use accounts::{CopyableGame, GameSettingsCopy, SteamAccount};
use bans::BanInfo;
use profile::ProfileInfo;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use switch_params::{CloseGame, SteamSwitchParams};
use uuid::Uuid;

fn validate_steam_id(id: &str) -> Result<(), String> {
    if id.len() != 17 || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err("Invalid SteamID64".into());
    }
    Ok(())
}

fn validate_username(name: &str) -> Result<(), String> {
    if name.trim().is_empty()
        || name.len() > 128
        || name.chars().any(|c| c == '\0' || c.is_control())
    {
        return Err("Invalid username".into());
    }
    Ok(())
}

pub struct SteamService;

pub static STEAM_SERVICE: SteamService = SteamService;

/// The switch a log line is about: where it runs, what it is called in the
/// log and what the user asked for.
struct SwitchRequest<'a> {
    source: &'static str,
    action: &'static str,
    username: &'a str,
    run_as_admin: bool,
    launch_options: &'a str,
}

/// The switch details of a log line. Callers pass the account state already
/// read for their own use (registry autologin value and loginusers.vdf
/// MostRecent, both formatted `<error:...>` on failure) so a switch doesn't
/// re-read them once per log line.
fn build_switch_state_details(
    auto_login_user: &str,
    current_from_file: &str,
    request: &SwitchRequest<'_>,
) -> String {
    // Both booleans come from one process-table scan instead of one per name.
    let client_processes = [
        os::steam_process_name(),
        os::steam_web_helper_process_name(),
    ];
    let running = os::running_process_names(&client_processes);

    use super::redact_id;
    // `steamId` and `mode` stay in the line, always null, so its shape does
    // not change for whoever reads the logs.
    serde_json::json!({
        "requestedUsername": redact_id(request.username),
        "steamId": null,
        "mode": null,
        "runAsAdmin": request.run_as_admin,
        "launchOptionsConfigured": !request.launch_options.trim().is_empty(),
        "autoLoginUser": redact_id(auto_login_user),
        "currentAccountFromLoginusers": redact_id(current_from_file),
        "steamRunning": running.contains(&os::steam_process_name()),
        "steamWebHelperRunning": running.contains(&os::steam_web_helper_process_name()),
    })
    .to_string()
}

fn error_text(error: impl std::fmt::Display) -> String {
    format!("<error:{error}>")
}

/// Log the state a switch starts from.
fn log_switch_requested(
    app_handle: &dyn AppContext,
    steam_path: &Path,
    request: &SwitchRequest<'_>,
) {
    let current = accounts::get_current_account_name(steam_path);
    let auto_login_user = os::get_auto_login_user().unwrap_or_else(error_text);
    let current_from_file = match &current {
        Ok(current) => current.clone(),
        Err(e) => error_text(e),
    };
    log_platform_info(
        app_handle,
        request.source,
        &format!("{} requested", request.action),
        build_switch_state_details(&auto_login_user, &current_from_file, request),
    );
}

/// The Steam client runs now.
pub fn is_running() -> bool {
    accounts::is_steam_running()
}

/// The running game that holds back what closes Steam, by name. Ends nothing.
pub fn running_game(app_handle: AppCtx) -> Option<String> {
    let steam_path = resolve_steam_path(&app_handle).ok()?;
    match accounts::refuse_running_game(&steam_path, &CloseGame::NO) {
        Err(AppError::SteamGameRunning(name)) => Some(name),
        _ => None,
    }
}

/// The game a refused switch or bulk edit names, read back from its message.
pub fn running_game_name(message: &str) -> Option<&str> {
    message.strip_prefix("A Steam game is running: ")
}

/// Last sign-in time (Unix s) of each Steam id in `loginusers.vdf`. No Steam
/// install or an unreadable file reads as none.
pub fn steam_sign_in_times(app_handle: AppCtx) -> std::collections::BTreeMap<String, u64> {
    resolve_steam_path(&app_handle)
        .map(|path| session::sign_in_times(&path))
        .unwrap_or_default()
}

/// Steam ids whose login Steam does not remember (`RememberPassword` "0").
/// No Steam install or an unreadable file reads as none.
pub fn password_needed_steam_ids(app_handle: AppCtx) -> Vec<String> {
    resolve_steam_path(&app_handle)
        .map(|path| session::password_needed_ids(&path))
        .unwrap_or_default()
}

/// Reads of `loginusers.vdf` after a switch: about 120 s, one every 5 s.
const SESSION_WATCH_ATTEMPTS: usize = 24;
const SESSION_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Watches the target's login entry on a background thread: Steam still
/// running at the end without signing the target in stopped at its password
/// prompt, which marks the account; a sign-in lifts its mark. A later switch,
/// setup or forget ends the watch unrecorded.
fn watch_session_after_switch(
    app_handle: AppCtx,
    watch: crate::platforms::session_marks::WatchTicket,
    steam_path: PathBuf,
    account_name: &str,
    before: session::LoginEntry,
) {
    let account_name = account_name.to_string();
    crate::platforms::session_marks::spawn_watch("steam", move || {
        let verdict = watch.watch(
            app_handle.as_ref(),
            SESSION_WATCH_ATTEMPTS,
            || {
                let now = session::read_entry(&steam_path, &account_name);
                session::watch_step(&before, now.as_ref(), accounts::is_steam_running())
            },
            || std::thread::sleep(SESSION_WATCH_INTERVAL),
        );
        if let Err(error) = watch.apply(app_handle.as_ref(), &before.steam_id, verdict) {
            log_platform_error(
                app_handle.as_ref(),
                "steam.session_watch",
                "Could not store the session mark",
                error,
            );
        }
    });
}

pub fn get_accounts(app_handle: AppCtx) -> Result<Vec<SteamAccount>, PlatformError> {
    let steam_path = resolve_steam_path(&app_handle)?;
    accounts::get_accounts(&steam_path)
        .map_err(|e| log_platform_failure(&app_handle, "steam.get_accounts", e.into()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SteamStartupSnapshot {
    accounts: Vec<SteamAccount>,
    current_account: String,
}

fn get_startup_snapshot_inner(
    app_handle: &dyn AppContext,
) -> Result<SteamStartupSnapshot, PlatformError> {
    let steam_path = resolve_steam_path(app_handle)?;
    let (accounts, current_from_file) = accounts::get_accounts_snapshot(&steam_path)
        .map_err(|e| log_platform_failure(app_handle, "steam.get_startup_snapshot", e.into()))?;
    let current_account = {
        let from_registry = os::get_auto_login_user().unwrap_or_default();
        if from_registry.trim().is_empty() {
            current_from_file
        } else {
            from_registry
        }
    };

    Ok(SteamStartupSnapshot {
        accounts,
        current_account,
    })
}

pub fn get_current_account(app_handle: AppCtx) -> Result<String, PlatformError> {
    let from_registry = os::get_auto_login_user().unwrap_or_default();
    if !from_registry.trim().is_empty() {
        return Ok(from_registry);
    }

    let steam_path = resolve_steam_path(&app_handle)?;
    accounts::get_current_account_name(&steam_path)
        .map_err(|e| log_platform_failure(&app_handle, "steam.get_current_account", e.into()))
}

/// The URL that hands a game launch to the Steam session already signed in
/// as `target`, `None` when the launch must go through a restart. Only a
/// game launch has this shortcut: a plain switch to the signed-in account
/// relaunches Steam, which is how the user restarts it from accshift.
fn running_game_url(
    target: &accounts::SwitchTarget,
    params: &SteamSwitchParams,
    app_id: &str,
    active: impl FnOnce() -> Option<u32>,
) -> Option<String> {
    if params.force_restart
        || params.run_as_admin
        || params.force_kill()
        || !params.launch_options.trim().is_empty()
        || params.mode.is_some()
    {
        return None;
    }
    if active()? != target.account_id {
        return None;
    }
    Some(format!("steam://rungameid/{app_id}"))
}

pub fn switch_account_and_launch_game(
    app_handle: AppCtx,
    username: String,
    app_id: String,
    run_as_admin: bool,
    launch_options: String,
    shutdown_mode: String,
    close_game: CloseGame,
) -> Result<(), PlatformError> {
    validate_username(&username)?;
    if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return Err("Invalid app id".into());
    }
    let steam_path = resolve_steam_path(&app_handle)?;
    let target = accounts::resolve_target(&steam_path, &username, None)?;
    let params = SteamSwitchParams {
        run_as_admin,
        launch_options,
        shutdown_mode: Some(shutdown_mode),
        close_game,
        ..Default::default()
    };
    let request = SwitchRequest {
        source: "steam.switch_account_and_launch_game",
        action: "Steam switch+launch",
        username: &username,
        run_as_admin,
        launch_options: &params.launch_options,
    };
    log_switch_requested(&app_handle, &steam_path, &request);
    if let Some(url) = running_game_url(&target, &params, &app_id, || {
        session::active_account_id(&steam_path)
    }) {
        return match os::open_url(&url) {
            Ok(()) => {
                log_platform_info(
                    &app_handle,
                    "steam.switch_account_and_launch_game",
                    "Target account already active; launched game without switching",
                    format!("app_id={app_id}"),
                );
                Ok(())
            }
            Err(e) => Err(log_platform_failure(
                &app_handle,
                "steam.switch_account_and_launch_game",
                e.into(),
            )),
        };
    }

    let result = accounts::switch_account_and_launch_game(
        &steam_path,
        &target.account_name,
        &app_id,
        run_as_admin,
        &params.launch_options,
        params.stop_options(),
    );
    log_switch_outcome(
        &app_handle,
        &steam_path,
        &request,
        result.map_err(Into::into),
    )
}

/// Log how a switch ended, with the state it left, and return its result.
/// One line per outcome: the error rides in the "failed" line's details.
fn log_switch_outcome(
    app_handle: &dyn AppContext,
    steam_path: &Path,
    request: &SwitchRequest<'_>,
    result: Result<(), PlatformError>,
) -> Result<(), PlatformError> {
    // The switch just changed exactly this state, so both values are re-read.
    let post_auto_login_user = os::get_auto_login_user().unwrap_or_else(error_text);
    let post_current_from_file =
        accounts::get_current_account_name(steam_path).unwrap_or_else(error_text);
    let post_state =
        build_switch_state_details(&post_auto_login_user, &post_current_from_file, request);

    match &result {
        Ok(()) => log_platform_info(
            app_handle,
            request.source,
            &format!("{} launch requested; sign-in not verified", request.action),
            &post_state,
        ),
        // The question the app asks next, not a failure.
        Err(error) if running_game_name(&error.message).is_some() => log_platform_info(
            app_handle,
            request.source,
            &format!("{} held back", request.action),
            format!("{error}; state={post_state}"),
        ),
        Err(error) => log_platform_error(
            app_handle,
            request.source,
            &format!("{} failed", request.action),
            format!("error={error}; state={post_state}"),
        ),
    }
    result
}

pub fn open_userdata(app_handle: AppCtx, steam_id: String) -> Result<(), PlatformError> {
    validate_steam_id(&steam_id)?;
    let steam_path = resolve_steam_path(&app_handle)?;
    accounts::open_userdata_with_path(&steam_path, &steam_id)
        .map_err(|e| log_platform_failure(&app_handle, "steam.open_userdata", e.into()))
}

/// Forgets the account and the data Steam keeps for it. Refused over a
/// running game unless `close_game`, which ends it.
pub fn forget_account(
    app_handle: AppCtx,
    account_id: &str,
    close_game: CloseGame,
) -> Result<(), PlatformError> {
    validate_steam_id(account_id)?;
    let steam_path = resolve_steam_path(&app_handle)?;
    let refused = accounts::refuse_running_game(&steam_path, &close_game);
    let stop = accounts::StopOptions {
        close_game,
        ..Default::default()
    };
    refused
        .and_then(|()| {
            crate::platforms::session_marks::supersede_watch(&app_handle, "steam");
            accounts::forget_account(&steam_path, account_id, stop)
        })
        .map_err(|e| log_platform_failure(&app_handle, "steam.forget_account", e.into()))
}

/// `params` as a switch takes them: how Steam closes and opens again.
pub fn clear_integrated_browser_cache(
    app_handle: AppCtx,
    params: Value,
) -> Result<(), PlatformError> {
    let params = SteamSwitchParams::from_value(params)?;
    let steam_path = resolve_steam_path(&app_handle)?;
    accounts::clear_integrated_browser_cache(
        &steam_path,
        params.run_as_admin,
        &params.launch_options,
        params.stop_options(),
    )
    .map_err(|e| {
        log_platform_failure(
            &app_handle,
            "steam.clear_integrated_browser_cache",
            e.into(),
        )
    })
}

pub fn copy_game_settings(
    app_handle: AppCtx,
    from_steam_id: String,
    to_steam_id: String,
    app_id: String,
) -> Result<GameSettingsCopy, PlatformError> {
    validate_steam_id(&from_steam_id)?;
    validate_steam_id(&to_steam_id)?;
    let steam_path = resolve_steam_path(&app_handle)?;
    let result =
        accounts::copy_game_settings(&steam_path, &from_steam_id, &to_steam_id, &app_id)
            .map_err(|e| log_platform_failure(&app_handle, "steam.copy_game_settings", e.into()))?;
    if let Some(error) = &result.error {
        log_platform_error(
            &app_handle,
            "steam.copy_game_settings",
            &format!(
                "Copied {} of {} settings files",
                result.copied, result.total
            ),
            error,
        );
    }
    Ok(result)
}

pub fn get_copyable_games(
    app_handle: AppCtx,
    from_steam_id: String,
) -> Result<Vec<CopyableGame>, PlatformError> {
    validate_steam_id(&from_steam_id)?;
    let steam_path = resolve_steam_path(&app_handle)?;
    accounts::get_copyable_games(&steam_path, &from_steam_id)
        .map_err(|e| log_platform_failure(&app_handle, "steam.get_copyable_games", e.into()))
}

pub fn bulk_edit(
    app_handle: AppCtx,
    request: bulk_edit::BulkEditRequest,
) -> Result<bulk_edit::BulkEditResult, PlatformError> {
    for steam_id in &request.steam_ids {
        validate_steam_id(steam_id)?;
    }
    let steam_path = resolve_steam_path(&app_handle)?;
    log_platform_info(
        &app_handle,
        "steam.bulk_edit",
        "Bulk edit requested",
        format!(
            "accounts={} news_popup={:?} dnd={:?} launch_options={}",
            request.steam_ids.len(),
            request.news_popup,
            request.do_not_disturb,
            request.launch_options.len()
        ),
    );
    // Steam keeps localconfig.vdf in memory and rewrites it on exit. Edits
    // made while it runs are silently lost. Stop it first; it stays closed.
    accounts::stop_steam(
        &steam_path,
        accounts::StopOptions {
            close_game: request.close_game.clone(),
            ..Default::default()
        },
    )?;
    let result = bulk_edit::apply_bulk_edit(&steam_path, &request);
    log_platform_info(
        &app_handle,
        "steam.bulk_edit",
        "Bulk edit completed",
        format!(
            "succeeded={} failed={}",
            result.succeeded,
            result.failed.len()
        ),
    );
    Ok(result)
}

pub fn get_account_games(
    app_handle: AppCtx,
    steam_id: String,
) -> Result<Vec<CopyableGame>, PlatformError> {
    validate_steam_id(&steam_id)?;
    let steam_path = resolve_steam_path(&app_handle)?;
    bulk_edit::get_account_games(&steam_path, &steam_id)
        .map_err(|e| log_platform_failure(&app_handle, "steam.get_account_games", e.into()))
}

pub fn open_steam_api_key_page() -> Result<(), PlatformError> {
    os::open_url("https://steamcommunity.com/dev/apikey").map_err(Into::into)
}

pub async fn get_profile_info(
    steam_id: String,
    client: reqwest::Client,
) -> Result<Option<ProfileInfo>, PlatformError> {
    validate_steam_id(&steam_id)?;
    Ok(profile::fetch_profile_info(&client, &steam_id).await)
}

/// Batch form of [`get_profile_info`]: an id -> profile map for every account
/// in one call. With an API key: GetPlayerSummaries (100 ids per request);
/// without one: the public XML fallback, fetched in parallel.
pub async fn get_profile_infos(
    app_handle: AppCtx,
    steam_ids: Vec<String>,
    client: reqwest::Client,
) -> Result<HashMap<String, ProfileInfo>, PlatformError> {
    let mut seen = HashSet::new();
    let mut unique_steam_ids: Vec<String> = Vec::new();

    for id in steam_ids {
        validate_steam_id(&id)?;
        if seen.insert(id.clone()) {
            unique_steam_ids.push(id);
        }
    }

    if unique_steam_ids.is_empty() {
        return Ok(HashMap::new());
    }

    // An unreadable key does not block: the public XML fallback covers it.
    let api_key = match read_api_key(&app_handle) {
        Ok(value) => value.trim().to_string(),
        Err(e) => {
            log_platform_error(
                &app_handle,
                "steam.get_profile_infos",
                "Failed to read Steam API key",
                e,
            );
            String::new()
        }
    };

    Ok(profile::fetch_profile_infos(&client, &api_key, &unique_steam_ids).await)
}

pub async fn get_player_bans(
    app_handle: AppCtx,
    steam_ids: Vec<String>,
    client: reqwest::Client,
) -> Result<Vec<BanInfo>, PlatformError> {
    let mut seen = HashSet::new();
    let mut unique_steam_ids: Vec<String> = Vec::new();

    for id in steam_ids {
        validate_steam_id(&id)?;
        if seen.insert(id.clone()) {
            unique_steam_ids.push(id);
        }
    }

    let api_key = match read_api_key(&app_handle) {
        Ok(value) => value.trim().to_string(),
        Err(e) => {
            log_platform_error(
                &app_handle,
                "steam.get_player_bans",
                "Failed to read Steam API key",
                e,
            );
            return Ok(vec![]);
        }
    };
    if api_key.is_empty() {
        return Ok(vec![]);
    }
    bans::fetch_player_bans(&client, &api_key, unique_steam_ids)
        .await
        .map_err(Into::into)
}

impl PlatformService for SteamService {
    fn get_accounts(&self, app: AppCtx) -> Result<Value, PlatformError> {
        let accounts = get_accounts(app.clone())?;
        serde_json::to_value(accounts).map_err(|e| PlatformError::other(e.to_string()))
    }

    fn get_startup_snapshot(&self, app: AppCtx) -> Result<Value, PlatformError> {
        let snapshot = get_startup_snapshot_inner(&app)?;
        serde_json::to_value(snapshot).map_err(|e| PlatformError::other(e.to_string()))
    }

    fn get_current_account(&self, app: AppCtx) -> Result<String, PlatformError> {
        get_current_account(app.clone())
    }

    fn switch_account(
        &self,
        app: AppCtx,
        account_id: &str,
        params: Value,
    ) -> Result<(), PlatformError> {
        validate_username(account_id)?;
        let params = SteamSwitchParams::from_value(params)?;
        let run_as_admin = params.run_as_admin;
        let launch_options = params.launch_options.as_str();
        let stop = params.stop_options();
        let steam_path = resolve_steam_path(&app)?;
        let request = SwitchRequest {
            source: "steam.switch_account",
            action: "Steam switch",
            username: account_id,
            run_as_admin,
            launch_options,
        };
        log_switch_requested(&app, &steam_path, &request);
        // A name-only switch can still use Steam's normal login flow
        // when there is no local identity to confirm. Mode switches
        // validate their target together with the persona config below.
        let target = match (params.mode.as_deref(), params.steam_id.as_deref()) {
            (Some("online" | "invisible"), _) => None,
            (Some(_), _) => return Err("Invalid mode".into()),
            (None, None) if launch_options.trim().is_empty() => {
                accounts::resolve_target(&steam_path, account_id, None).ok()
            }
            // Even a switch without an explicit game can carry -applaunch.
            (None, id) => Some(accounts::resolve_target(&steam_path, account_id, id)?),
        };
        // Refused here as well as by the stop: the watch below must outlive a
        // switch that does not start.
        if let Err(e) = accounts::refuse_running_game(&steam_path, &params.close_game) {
            return log_switch_outcome(&app, &steam_path, &request, Err(e.into()));
        }
        // Read before the switch: the post-switch check compares against it.
        let before = session::read_entry(&steam_path, account_id);

        // Taken before Steam is touched: a watch still reading for the
        // previous target would read this switch's login.
        let watch = crate::platforms::session_marks::supersede_watch(&app, "steam");

        let result = if let Some(mode) = params.mode.as_deref() {
            // A CLI request can omit the ID. Resolve it from the login name.
            accounts::switch_account_mode(
                &steam_path,
                account_id,
                params.steam_id.as_deref().unwrap_or_default(),
                mode,
                run_as_admin,
                launch_options,
                stop,
            )
        } else {
            accounts::switch_account(
                &steam_path,
                target
                    .as_ref()
                    .map_or(account_id, |t| t.account_name.as_str()),
                run_as_admin,
                launch_options,
                stop,
            )
        }
        .map_err(Into::into);

        let result = log_switch_outcome(&app, &steam_path, &request, result);
        if result.is_ok() {
            if let Some(before) = before.filter(session::worth_watching) {
                watch_session_after_switch(
                    app.clone(),
                    watch,
                    steam_path.clone(),
                    account_id,
                    before,
                );
            }
        }
        result
    }

    fn forget_account(&self, app: AppCtx, account_id: &str) -> Result<(), PlatformError> {
        forget_account(app, account_id, CloseGame::NO)
    }

    fn begin_setup(&self, app: AppCtx, params: Value) -> Result<SetupStatus, PlatformError> {
        let params = SteamSwitchParams::from_value(params)?;
        let stop = params.stop_options();
        begin_account_setup(app, params.run_as_admin, params.launch_options, stop)
    }

    fn get_setup_status(&self, app: AppCtx, setup_id: &str) -> Result<SetupStatus, PlatformError> {
        get_account_setup_status(app.clone(), setup_id.to_string())
    }

    fn cancel_setup(&self, app: AppCtx, setup_id: &str) -> Result<(), PlatformError> {
        cancel_account_setup(app.clone(), setup_id.to_string())
    }

    fn get_path(&self, app: AppCtx) -> Result<String, PlatformError> {
        get_steam_path(app.clone())
    }

    fn set_path(&self, app: AppCtx, path: &str) -> Result<(), PlatformError> {
        set_steam_path(app.clone(), path.to_string())
    }

    fn select_path(&self) -> Result<String, PlatformError> {
        select_steam_path()
    }
}

#[cfg(test)]
mod tests;
