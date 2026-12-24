//! One platform's behaviour: account loads, switch, add flow, labels,
//! context menu entries, profiles, warnings and toast wording.
//!
//! Why an enum and not a trait object: the set of adapters is closed (Steam,
//! Riot, Roblox and the generic family, user descriptors included), each
//! shares most methods with the generic case, and the UI needs the
//! platform-only calls (Steam's API key, the CS2 bridge, the split warning
//! loads) without downcasting. A match keeps every behaviour in sight in one
//! place and the adapter `Send + Sync` with no boxing. A user platform needs
//! no new code: it is [`AdapterKind::Generic`] with [`GenericConfig::user`].
//!
//! Every method that talks to the backend takes `&dyn Backend` and blocks, so
//! the shell runs it on the job pool. Session state (ban checks, Roblox dead
//! sessions, the Riot profile cache, the CS2 bridge rows) lives behind a
//! mutex inside the adapter.

use super::generic::{self, GenericConfig};
use super::riot::{self, RiotProfile, RiotProfileCache, RiotSessions};
use super::roblox::{self, RobloxSessions};
use super::session_marks::{self, SessionMarks, SessionState};
use super::steam::api::{ApiKeyMemo, SteamLaunchConfig};
use super::steam::cs2::Cs2Bridge;
use super::steam::warnings::{self as steam_warnings, BanFetch, BanPlan, BanSession, BanStep};
use super::steam::{self, context_menu as steam_menu};
use super::warnings::{WarningLoad, WarningPresentation};
use super::{
    AddAccountResult, AddFlowStatus, PlatformAccount, PlatformProfileInfo, StartupSnapshot,
    WarningLoadOptions,
};
use crate::backend::Backend;
use crate::error::{BackendError, BackendResult};
use crate::menu::platform::build_platform_context_menu;
use crate::menu::{
    actions::run_safe, MenuAction, PlatformTask, SubmenuLoader, TaskEffect, TaskOutcome,
};
use crate::platforms::api::PlatformApi;
use crate::settings::AppSettings;
use crate::stores::ClientStores;
use crate::text::Text;
use accshift_core::platforms::descriptor::restored_without_launcher;
use accshift_core::platforms::steam::switch_params::CloseGame;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

/// Which implementation backs a platform.
#[derive(Debug, Clone, PartialEq)]
pub enum AdapterKind {
    Steam,
    Riot,
    Roblox,
    /// Driven entirely by the shared `platform_*` commands.
    Generic(GenericConfig),
}

/// The session state of a platform.
#[derive(Debug, Default)]
pub struct AdapterState {
    pub ban_session: BanSession,
    pub api_key: ApiKeyMemo,
    pub cs2: Cs2Bridge,
    pub riot_profiles: RiotProfileCache,
    pub riot_sessions: RiotSessions,
    pub roblox_sessions: RobloxSessions,
    /// Stored after-the-fact marks and offline "password needed" reads.
    pub session_marks: SessionMarks,
}

/// The platforms whose backend answers `session_marks`: Riot and Steam
/// (after-the-fact marks), Steam and Epic (password needed).
pub const SESSION_MARK_PLATFORMS: &[&str] = &["riot", "steam", "epic"];

/// What the menu builders read from the UI.
#[derive(Debug, Clone, Copy)]
pub struct MenuContext<'a> {
    /// The account the client is signed in to.
    pub current_account_id: Option<&'a str>,
    /// Steam's default games live in the client stores.
    pub stores: &'a ClientStores,
    /// The UI offers the input dialog (rename).
    pub input_dialog: bool,
}

/// The way out when an account opens someone else's session: the launcher does
/// not say who is signed in, so a switch may have saved it there.
fn restore_previous_action(
    account: &PlatformAccount,
    display: &str,
    current_account_id: Option<&str>,
) -> MenuAction {
    use crate::menu::{ConfirmRequest, MenuCommand};
    let signed_in = current_account_id == Some(account.id.as_str());
    let message = if signed_in {
        "platform.restorePreviousNow"
    } else {
        "platform.restorePreviousLater"
    };
    MenuAction::item(
        format!("platform.restorePrevious.{}", account.id),
        Some("platform.primary"),
        Text::key("platform.restorePrevious"),
        MenuCommand::Confirm(Box::new(ConfirmRequest {
            title: Text::with("platform.restorePreviousTitle", [("display", display)]),
            message: Text::key(message),
            confirm_label: Some(Text::key("platform.restorePreviousConfirm")),
            on_confirm: PlatformTask::RestorePreviousSession {
                account_id: account.id.clone(),
                display_name: display.to_string(),
                signed_in,
            },
        })),
    )
}

/// One platform's behaviour and session state.
#[derive(Debug)]
pub struct PlatformAdapter {
    id: String,
    kind: AdapterKind,
    state: Mutex<AdapterState>,
}

fn steam_config(settings: &AppSettings, close_game: &CloseGame) -> SteamLaunchConfig {
    SteamLaunchConfig {
        close_game: close_game.clone(),
        ..SteamLaunchConfig::from_settings(&settings.platform_settings.steam)
    }
}

fn generic_accounts(config: &GenericConfig, raw: &Value) -> Vec<PlatformAccount> {
    raw.as_array()
        .map(|rows| rows.iter().map(|row| config.to_account(row)).collect())
        .unwrap_or_default()
}

impl PlatformAdapter {
    pub fn new(id: impl Into<String>, kind: AdapterKind) -> Self {
        Self {
            id: id.into(),
            kind,
            state: Mutex::new(AdapterState::default()),
        }
    }

    /// The adapter of a shipped platform, `None` for an unknown id.
    pub fn shipped(id: &str) -> Option<Self> {
        let kind = match id {
            "steam" => AdapterKind::Steam,
            "riot" => AdapterKind::Riot,
            "roblox" => AdapterKind::Roblox,
            other => AdapterKind::Generic(GenericConfig::shipped(other)?),
        };
        Some(Self::new(id, kind))
    }

    /// A platform from the user's descriptor folder.
    pub fn user(id: &str, name: &str) -> Self {
        Self::new(id, AdapterKind::Generic(GenericConfig::user(name)))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn kind(&self) -> &AdapterKind {
        &self.kind
    }

    /// The session state. A poisoned lock is recovered: the state is plain
    /// data and stays usable.
    pub fn state(&self) -> MutexGuard<'_, AdapterState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn api<'a>(&'a self, backend: &'a dyn Backend) -> PlatformApi<'a> {
        PlatformApi::new(backend, &self.id)
    }

    /// Whether the account list reloads once an add flow finishes.
    pub fn reload_after_add(&self) -> bool {
        matches!(&self.kind, AdapterKind::Generic(config) if config.reload_after_add)
    }

    /// Whether the platform can label accounts.
    pub fn supports_account_labels(&self) -> bool {
        matches!(&self.kind, AdapterKind::Generic(config) if config.supports_account_labels())
    }

    /// Whether the platform has account warnings.
    pub fn has_warnings(&self) -> bool {
        matches!(
            self.kind,
            AdapterKind::Steam | AdapterKind::Riot | AdapterKind::Roblox
        ) || self.has_session_marks()
    }

    /// Whether the backend keeps session marks for this platform.
    pub fn has_session_marks(&self) -> bool {
        SESSION_MARK_PLATFORMS.contains(&self.id.as_str())
    }

    /// Whether the account's saved session is known to be expired, so a
    /// switch to it will end on the launcher's sign-in screen.
    pub fn session_expired(&self, account_id: &str) -> bool {
        let state = self.state();
        (self.kind == AdapterKind::Riot && state.riot_sessions.is_expired(account_id))
            || state.session_marks.state(account_id) == Some(SessionState::Expired)
    }

    /// The session warnings a load or a switch just recomputed, `None` for
    /// platforms whose warnings come from a separate load (Steam overlays
    /// them on its ban load).
    pub fn session_warning_states(&self) -> Option<BTreeMap<String, WarningPresentation>> {
        if self.kind == AdapterKind::Steam || !self.has_session_marks() {
            return None;
        }
        let state = self.state();
        let mut warnings = if self.kind == AdapterKind::Riot {
            state.riot_sessions.warning_map()
        } else {
            BTreeMap::new()
        };
        session_marks::overlay(&mut warnings, state.session_marks.warning_map());
        Some(warnings)
    }

    /// Adds the session marks to a warning map.
    fn overlay_session_marks(&self, warnings: &mut BTreeMap<String, WarningPresentation>) {
        if self.has_session_marks() {
            let marks = self.state().session_marks.warning_map();
            session_marks::overlay(warnings, marks);
        }
    }

    /// Rereads the session marks a background watch changed (job pool); the
    /// UI then lands [`Self::cached_warning_states`].
    pub fn reload_session_marks(&self, backend: &dyn Backend) {
        self.check_riot_sessions(backend);
    }

    /// Rereads the Riot session expiry from the snapshots and the platform's
    /// session marks (job pool, local files only). A failure keeps what was
    /// known.
    fn check_riot_sessions(&self, backend: &dyn Backend) {
        if self.kind == AdapterKind::Riot {
            let result = backend.riot_check_sessions();
            self.state().riot_sessions.finish_check(result);
        }
        if self.has_session_marks() {
            let result = backend.session_marks(&self.id);
            self.state().session_marks.finish_load(result);
        }
    }

    // ------------------------------------------------------------ accounts

    /// Maps the raw `platform_get_accounts` list.
    pub fn to_accounts(&self, raw: &Value) -> Vec<PlatformAccount> {
        match &self.kind {
            AdapterKind::Steam => steam::to_steam_accounts(raw),
            AdapterKind::Riot => {
                let profiles = RiotProfile::list(raw);
                self.state().riot_profiles.remember(&profiles);
                profiles.iter().map(riot::to_riot_account).collect()
            }
            AdapterKind::Roblox => roblox::to_roblox_accounts(raw),
            AdapterKind::Generic(config) => generic_accounts(config, raw),
        }
    }

    /// Maps the raw `platform_get_startup_snapshot` payload.
    pub fn to_snapshot(&self, raw: &Value) -> StartupSnapshot {
        match &self.kind {
            AdapterKind::Steam => steam::to_steam_snapshot(raw),
            AdapterKind::Riot => {
                let (snapshot, profiles) = riot::to_riot_snapshot(raw);
                self.state().riot_profiles.remember(&profiles);
                snapshot
            }
            AdapterKind::Roblox => roblox::to_roblox_snapshot(raw),
            AdapterKind::Generic(config) => StartupSnapshot {
                accounts: raw
                    .get("accounts")
                    .map(|rows| generic_accounts(config, rows))
                    .unwrap_or_default(),
                current_account: raw
                    .get("currentAccount")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
        }
    }

    /// The platform's accounts.
    pub fn load_accounts(&self, backend: &dyn Backend) -> BackendResult<Vec<PlatformAccount>> {
        let accounts = self.to_accounts(&self.api(backend).get_accounts()?);
        self.check_riot_sessions(backend);
        Ok(accounts)
    }

    /// The id of the account signed in now.
    pub fn current_account(&self, backend: &dyn Backend) -> BackendResult<String> {
        self.api(backend).get_current_account()
    }

    /// The accounts and the current one, read in one call at startup.
    pub fn startup_snapshot(&self, backend: &dyn Backend) -> BackendResult<StartupSnapshot> {
        let snapshot = self.to_snapshot(&self.api(backend).get_startup_snapshot()?);
        self.check_riot_sessions(backend);
        Ok(snapshot)
    }

    /// Switches account. Steam reads its launch settings; Roblox keeps its
    /// dead-session marks in step with the answer. `close_game`: the user
    /// agreed to close the running Steam game.
    pub fn switch_account(
        &self,
        backend: &dyn Backend,
        account: &PlatformAccount,
        settings: &AppSettings,
        close_game: &CloseGame,
    ) -> BackendResult<()> {
        match &self.kind {
            AdapterKind::Steam => {
                let result = steam::api::switch_account(
                    backend,
                    &account.username,
                    &steam_config(settings, close_game),
                );
                self.check_riot_sessions(backend);
                result
            }
            AdapterKind::Riot => {
                let result = self
                    .api(backend)
                    .switch_account(&account.id, &json!({}), None);
                // The outgoing profile was re-captured: its window moved.
                self.check_riot_sessions(backend);
                result
            }
            AdapterKind::Roblox => {
                let result = self
                    .api(backend)
                    .switch_account(&account.id, &json!({}), None);
                let mut state = self.state();
                match &result {
                    Ok(()) => state.roblox_sessions.clear_expired(&account.id),
                    Err(error) if roblox::is_session_expired_error(&error.message) => {
                        state.roblox_sessions.mark_expired(&account.id);
                    }
                    Err(_) => {}
                }
                result
            }
            AdapterKind::Generic(config) => {
                let details = config
                    .mask_switch_log_id(&account.id)
                    .map(|masked| json!({ "accountId": masked }));
                let result = self
                    .api(backend)
                    .switch_account(&account.id, &json!({}), details);
                self.check_riot_sessions(backend);
                result
            }
        }
    }

    // ------------------------------------------------------------ add flow

    /// Starts an add flow. `close_game`: the user agreed to quit the running
    /// Steam game.
    pub fn add_account(
        &self,
        backend: &dyn Backend,
        settings: &AppSettings,
        close_game: &CloseGame,
    ) -> BackendResult<AddAccountResult> {
        let status = match &self.kind {
            AdapterKind::Steam => {
                steam::api::begin_account_setup(backend, &steam_config(settings, close_game))?
            }
            _ => self.api(backend).begin_setup(&json!({}))?,
        };
        Ok(AddAccountResult {
            setup_status: Some(status),
        })
    }

    pub fn reconnect_roblox(
        &self,
        backend: &dyn Backend,
        id: &str,
    ) -> BackendResult<AddAccountResult> {
        if self.kind != AdapterKind::Roblox || id.is_empty() {
            return Err(BackendError::new(
                accshift_core::platforms::RECONNECT_UNVERIFIED,
            ));
        }
        let mut status = self
            .api(backend)
            .begin_setup(&json!({"reconnectAccountId": id}))?;
        // A Quick Login starts with a code. Bind the pending flow to the same
        // target the backend checks before saving, even across busy polls.
        if status.state != "waiting_for_login" {
            return Err(BackendError::new(
                accshift_core::platforms::RECONNECT_UNVERIFIED,
            ));
        }
        status.account_id = Some(id.to_owned());
        Ok(AddAccountResult {
            setup_status: Some(status),
        })
    }

    /// Polls an add flow. Roblox lifts a dead-session mark once a fresh
    /// cookie is stored for the account.
    pub fn poll_add_flow(
        &self,
        backend: &dyn Backend,
        setup_id: &str,
    ) -> BackendResult<AddFlowStatus> {
        self.poll_setup(backend, setup_id, None)
    }

    pub(crate) fn poll_setup(
        &self,
        backend: &dyn Backend,
        setup_id: &str,
        expected: Option<&str>,
    ) -> BackendResult<AddFlowStatus> {
        let status = self.api(backend).get_setup_status(setup_id)?;
        if status.state == "ready" {
            if expected.is_some() && status.account_id.as_deref() != expected {
                return Err(BackendError::new(
                    accshift_core::platforms::RECONNECT_UNVERIFIED,
                ));
            }
            if let Some(account_id) = status.account_id.as_deref().filter(|id| !id.is_empty()) {
                let mut state = self.state();
                if self.kind == AdapterKind::Roblox {
                    state.roblox_sessions.clear_expired(account_id);
                }
                // A new capture holds a fresh session.
                state.session_marks.clear(account_id);
            }
        }
        Ok(status)
    }

    /// Cancels an add flow.
    pub fn cancel_add_flow(&self, backend: &dyn Backend, setup_id: &str) -> BackendResult<()> {
        self.api(backend).cancel_setup(setup_id)
    }

    /// Sets an account's label; an error for a platform without labels.
    pub fn set_account_label(
        &self,
        backend: &dyn Backend,
        account_id: &str,
        label: &str,
    ) -> BackendResult<()> {
        if !self.supports_account_labels() {
            return Err(BackendError::new(format!(
                "{} has no account labels",
                self.id
            )));
        }
        self.api(backend).set_account_label(account_id, label)
    }

    // ------------------------------------------------------------ menu

    /// The platform's own context menu entries for an account.
    pub fn context_menu_actions(
        &self,
        account: &PlatformAccount,
        ctx: &MenuContext<'_>,
    ) -> Vec<MenuAction> {
        let mut actions = match &self.kind {
            AdapterKind::Steam => steam_menu::steam_context_menu_actions(
                account,
                ctx.current_account_id,
                ctx.stores.default_game(&account.id),
            ),
            AdapterKind::Riot => {
                let profile = self.state().riot_profiles.get(&account.id).cloned();
                riot::riot_context_menu_actions(account, profile.as_ref(), ctx.current_account_id)
            }
            AdapterKind::Roblox => roblox::roblox_context_menu_actions(account),
            AdapterKind::Generic(config) => {
                let base = if account.display_name.is_empty() {
                    &account.id
                } else {
                    &account.display_name
                };
                let trimmed = crate::js::trim(base);
                let display = if trimmed.is_empty() {
                    account.id.clone()
                } else {
                    trimmed.to_string()
                };
                let mut forget = crate::menu::platform::ForgetConfig::keys(
                    &config.key("forgetConfirmTitle"),
                    &config.key("forgetConfirmMessage"),
                    &config.key("forget"),
                    &config.key("forgotAccount"),
                );
                forget.toast_params = config.forget_toast_params(&display);
                let restore = account
                    .previous_session
                    .then(|| restore_previous_action(account, &display, ctx.current_account_id));
                let mut actions = build_platform_context_menu(
                    &self.id,
                    account,
                    &config.copy_items(account),
                    &forget,
                    Some(display),
                );
                actions.extend(restore);
                actions
            }
        };
        if let Some(action) = self.reconnect_action(account) {
            // Legacy Riot profiles without a stored PUUID still need their
            // separate, explicit first capture. Reconnect cannot claim them.
            actions.insert(0, action);
        }
        actions
    }

    fn reconnect_action(&self, account: &PlatformAccount) -> Option<MenuAction> {
        use crate::menu::{ConfirmRequest, MenuCommand};
        let id = &account.id;
        let state = self.state();
        let prompt = |message, label, on_confirm| {
            Box::new(ConfirmRequest {
                title: Text::key("session.reconnectAction"),
                message: Text::with(message, [("account", account.display_name.as_str())]),
                confirm_label: Some(Text::key(label)),
                on_confirm,
            })
        };
        let command = match &self.kind {
            AdapterKind::Riot
                if state.riot_sessions.is_expired(id)
                    || state.session_marks.state(id) == Some(SessionState::Expired) =>
            {
                MenuCommand::Task(PlatformTask::RiotOpenClient {
                    profile_id: id.clone(),
                    confirm: prompt(
                        "session.reconnectRiot",
                        "session.verifyAndSave",
                        PlatformTask::RiotCapture {
                            profile_id: id.clone(),
                            display_name: account.display_name.clone(),
                            verified_only: true,
                        },
                    ),
                })
            }
            AdapterKind::Steam => {
                let message = match state.session_marks.state(id)? {
                    SessionState::Expired => "session.reconnectSteam",
                    SessionState::PasswordNeeded => "session.steamEveryTime",
                };
                MenuCommand::Confirm(prompt(
                    message,
                    "session.openSteam",
                    PlatformTask::SteamOpenClient {
                        username: account.username.clone(),
                        steam_id: id.clone(),
                        force_restart: false,
                    },
                ))
            }
            AdapterKind::Roblox if state.roblox_sessions.is_expired(id) => {
                MenuCommand::RobloxReconnect(id.clone())
            }
            _ => return None,
        };
        Some(MenuAction::item(
            format!("session.reconnect.{id}"),
            Some("platform.primary"),
            Text::key("session.reconnectAction"),
            command,
        ))
    }

    /// Fills a submenu loaded on open. Runs on the job pool; the UI groups
    /// the result with [`crate::menu::build_context_menu_items`].
    pub fn load_submenu(
        &self,
        loader: &SubmenuLoader,
        backend: &dyn Backend,
    ) -> BackendResult<Vec<MenuAction>> {
        match loader {
            SubmenuLoader::SteamAccountGames { username, steam_id } => {
                let games = backend.steam_get_account_games(steam_id)?;
                Ok(steam_menu::account_games_submenu(
                    username, steam_id, &games,
                ))
            }
            SubmenuLoader::SteamCopyableGames {
                from_steam_id,
                to_steam_id,
            } => {
                let games = backend.steam_get_copyable_games(from_steam_id)?;
                Ok(steam_menu::copyable_games_submenu(
                    from_steam_id,
                    to_steam_id,
                    &games,
                ))
            }
            SubmenuLoader::RiotInstalledGames { profile_id } => {
                let games = backend.riot_get_installed_games()?;
                Ok(riot::installed_games_submenu(profile_id, &games))
            }
        }
    }

    /// Runs a menu task as a safe action: the effects to apply, in order, a
    /// failure turned into a toast. `close_game`: the running Steam game the
    /// user agreed to close.
    pub fn run_task(
        &self,
        task: &PlatformTask,
        backend: &dyn Backend,
        settings: &AppSettings,
        close_game: &CloseGame,
    ) -> TaskOutcome {
        let mut outcome = TaskOutcome::default();
        run_safe(&mut outcome, |outcome| {
            let result = self.task(task, backend, settings, close_game, outcome);
            let Some(game) = result.as_ref().err().and_then(BackendError::running_game) else {
                return result;
            };
            // Nothing was done: the task runs whole after a yes.
            outcome.effects.clear();
            outcome.push(TaskEffect::SteamGameRunning {
                game: game.to_string(),
                task: task.clone(),
            });
            Ok(())
        });
        outcome
    }

    fn task(
        &self,
        task: &PlatformTask,
        backend: &dyn Backend,
        settings: &AppSettings,
        close_game: &CloseGame,
        outcome: &mut TaskOutcome,
    ) -> BackendResult<()> {
        match task {
            PlatformTask::SteamOpenClient {
                username,
                steam_id,
                force_restart,
            } => {
                let mut params = steam_config(settings, close_game).params();
                params["steamId"] = json!(steam_id);
                params["forceRestart"] = json!(force_restart);
                self.api(backend).switch_account(username, &params, None)
            }
            PlatformTask::SteamSwitchMode {
                username,
                steam_id,
                mode,
            } => steam::api::switch_account_mode(
                backend,
                username,
                steam_id,
                mode,
                &steam_config(settings, close_game),
            ),
            PlatformTask::SteamRunGame {
                username,
                steam_id,
                app_id,
                game_name,
                remember,
            } => {
                if let Some(game) = remember {
                    outcome.push(TaskEffect::SetDefaultGame {
                        steam_id: steam_id.clone(),
                        game: game.clone(),
                    });
                }
                if let Err(error) = steam::api::switch_account_and_launch_game(
                    backend,
                    username,
                    steam_id,
                    app_id,
                    &steam_config(settings, close_game),
                ) {
                    if error.is_pin_locked() || error.running_game().is_some() {
                        return Err(error);
                    }
                    outcome.push(TaskEffect::Toast(Text::with(
                        "steam.gameOnHold",
                        [
                            ("game", game_name.as_str()),
                            ("error", error.message.as_str()),
                        ],
                    )));
                }
                Ok(())
            }
            PlatformTask::SteamClearDefaultGame { steam_id } => {
                outcome.push(TaskEffect::ClearDefaultGame {
                    steam_id: steam_id.clone(),
                });
                Ok(())
            }
            PlatformTask::SteamOpenUserdata { steam_id } => backend.steam_open_userdata(steam_id),
            PlatformTask::SteamClearBrowserCache => {
                backend.steam_clear_browser_cache(&steam_config(settings, close_game).params())?;
                outcome.push(TaskEffect::Toast(Text::key(
                    "steam.clearedIntegratedBrowserCache",
                )));
                Ok(())
            }
            PlatformTask::SteamCopyGameSettings {
                from_steam_id,
                to_steam_id,
                app_id,
                game_name,
            } => {
                let result =
                    backend.steam_copy_game_settings(from_steam_id, to_steam_id, app_id)?;
                let game = ("game", game_name.clone());
                outcome.push(TaskEffect::Toast(if result.total == 0 {
                    Text::with("steam.copiedNoSettings", [game])
                } else if result.copied < result.total {
                    Text::with(
                        "steam.copiedSettingsPartial",
                        [
                            game,
                            ("copied", result.copied.to_string()),
                            ("total", result.total.to_string()),
                        ],
                    )
                } else {
                    Text::with("steam.copiedSettingsToCurrent", [game])
                }));
                Ok(())
            }
            PlatformTask::RiotOpenClient {
                profile_id,
                confirm,
            } => {
                if let Err(error) = backend.riot_open_client(profile_id) {
                    // The profile can be current already when the launch fails.
                    if !error.is_pin_locked() {
                        outcome.push(TaskEffect::RefreshAccounts);
                    }
                    // It closes the client like a switch, and is refused like one.
                    let Some(toast) = riot::switch_error_toast(&error.message) else {
                        return Err(error);
                    };
                    outcome.push(TaskEffect::Toast(toast));
                    return Ok(());
                }
                outcome.push(TaskEffect::RefreshAccounts);
                outcome.push(TaskEffect::OpenConfirm(confirm.clone()));
                Ok(())
            }
            PlatformTask::RiotCapture {
                profile_id,
                display_name,
                verified_only,
            } => {
                if *verified_only {
                    if let Err(error) = backend.riot_reconnect_profile(profile_id) {
                        let key = match error.message.as_str() {
                            accshift_core::platforms::RECONNECT_UNVERIFIED => {
                                "session.reconnectRefused"
                            }
                            accshift_core::platforms::RIOT_SETUP_NOT_PERSISTED => {
                                "riot.setupNotPersisted"
                            }
                            _ => return Err(error),
                        };
                        outcome.push(TaskEffect::Toast(Text::key(key)));
                        return Ok(());
                    }
                } else if let Err(error) = backend.riot_capture_profile(profile_id) {
                    let key = match error.message.as_str() {
                        accshift_core::platforms::RIOT_CAPTURE_SIGN_IN_FIRST => {
                            "riot.captureSignInFirst"
                        }
                        accshift_core::platforms::RIOT_CAPTURE_OTHER_ACCOUNT => {
                            "riot.captureOtherAccount"
                        }
                        accshift_core::platforms::RIOT_CAPTURE_ALREADY_SAVED => {
                            "riot.captureAlreadySaved"
                        }
                        _ => return Err(error),
                    };
                    outcome.push(TaskEffect::Toast(Text::with(
                        key,
                        [("profile", display_name.as_str())],
                    )));
                    return Ok(());
                }
                outcome.push(TaskEffect::Toast(Text::with(
                    "riot.capturedSession",
                    [("profile", display_name.as_str())],
                )));
                outcome.push(TaskEffect::RefreshAccounts);
                Ok(())
            }
            PlatformTask::RiotRunGame {
                profile_id,
                product_id,
            } => {
                if let Err(error) =
                    riot::switch_profile_and_launch_game(backend, profile_id, product_id)
                {
                    if error.message == accshift_core::platforms::RIOT_SIGN_IN_REQUIRED {
                        let label = self
                            .state()
                            .riot_profiles
                            .get(profile_id)
                            .map(|p| riot::to_riot_account(p).display_name)
                            .unwrap_or_else(|| profile_id.clone());
                        outcome.push(TaskEffect::Toast(Text::with(
                            "riot.switchSignInRequired",
                            [("account", label)],
                        )));
                        outcome.push(TaskEffect::RefreshAccounts);
                        return Ok(());
                    }
                    let Some(toast) = riot::switch_error_toast(&error.message) else {
                        return Err(error);
                    };
                    outcome.push(TaskEffect::Toast(toast));
                    return Ok(());
                }
                outcome.push(TaskEffect::RefreshAccounts);
                Ok(())
            }
            PlatformTask::Forget {
                platform_id,
                account_id,
                toast,
            } => {
                PlatformApi::new(backend, platform_id).forget_account(account_id, close_game)?;
                if platform_id == "steam" {
                    outcome.push(TaskEffect::ClearDefaultGame {
                        steam_id: account_id.clone(),
                    });
                }
                if platform_id == "riot" {
                    self.state().riot_profiles.forget(account_id);
                }
                outcome.push(TaskEffect::Toast(toast.clone()));
                outcome.push(TaskEffect::RemoveAccount {
                    platform_id: platform_id.clone(),
                    account_id: account_id.clone(),
                });
                Ok(())
            }
            PlatformTask::RestorePreviousSession {
                account_id,
                display_name,
                ..
            } => {
                if let Err(error) = self.api(backend).restore_previous_session(account_id) {
                    if restored_without_launcher(&error.message) {
                        outcome.push(TaskEffect::Toast(Text::with(
                            "platform.previousRestoredNotStarted",
                            [("display", display_name.as_str())],
                        )));
                        outcome.push(TaskEffect::RefreshAccounts);
                        return Ok(());
                    }
                    let Some(toast) = generic::stopped_toast(&error.message) else {
                        return Err(error);
                    };
                    outcome.push(TaskEffect::Toast(toast));
                    return Ok(());
                }
                outcome.push(TaskEffect::Toast(Text::with(
                    "platform.previousRestored",
                    [("display", display_name.as_str())],
                )));
                outcome.push(TaskEffect::RefreshAccounts);
                Ok(())
            }
            PlatformTask::SetAccountLabel {
                account_id, label, ..
            } => {
                self.set_account_label(backend, account_id, label)?;
                outcome.push(TaskEffect::RefreshAccounts);
                Ok(())
            }
        }
    }

    // ------------------------------------------------------------ profiles

    /// A profile without the persisted caches: Steam and Roblox ask the
    /// backend, Riot reads its profile cache, generic platforms have none.
    pub fn profile_info(
        &self,
        backend: &dyn Backend,
        account_id: &str,
    ) -> BackendResult<Option<PlatformProfileInfo>> {
        match &self.kind {
            AdapterKind::Steam => {
                let profile = backend.steam_get_profile_info(account_id)?;
                Ok(steam::to_platform_profile_info(profile.as_ref()))
            }
            AdapterKind::Riot => Ok(riot::riot_profile_info(
                self.state().riot_profiles.get(account_id),
            )),
            AdapterKind::Roblox => {
                let info = backend.roblox_get_profile_info(account_id)?;
                Ok(roblox::to_roblox_profile_info(Some(&info)))
            }
            AdapterKind::Generic(_) => Ok(None),
        }
    }

    // ------------------------------------------------------------ warnings

    /// The warnings known without a load.
    pub fn cached_warning_states(
        &self,
        stores: &ClientStores,
    ) -> BTreeMap<String, WarningPresentation> {
        match self.kind {
            AdapterKind::Steam => {
                let mut warnings = steam_warnings::cached_warning_states(stores);
                self.overlay_session_marks(&mut warnings);
                warnings
            }
            AdapterKind::Roblox => self.state().roblox_sessions.warning_map().warnings,
            _ => self.session_warning_states().unwrap_or_default(),
        }
    }

    /// Steam's load, first step (UI thread). `None` for other platforms.
    pub fn steam_ban_plan(
        &self,
        stores: &ClientStores,
        settings: &AppSettings,
        accounts: &[PlatformAccount],
        options: WarningLoadOptions,
        now_ms: f64,
    ) -> Option<BanStep> {
        if self.kind != AdapterKind::Steam {
            return None;
        }
        let step = {
            let state = self.state();
            steam_warnings::plan(
                &state.ban_session,
                &state.api_key,
                stores,
                settings,
                accounts,
                options,
                now_ms,
            )
        };
        Some(match step {
            BanStep::Done(mut load) => {
                self.overlay_session_marks(&mut load.warnings);
                BanStep::Done(load)
            }
            fetch => fetch,
        })
    }

    /// Steam's load, last step (UI thread), after
    /// [`steam_warnings::fetch`] ran on the job pool.
    pub fn steam_ban_finish(
        &self,
        plan: &BanPlan,
        fetched: BanFetch,
        stores: &mut ClientStores,
    ) -> WarningLoad {
        let mut load = {
            let mut state = self.state();
            let AdapterState {
                ban_session,
                api_key,
                ..
            } = &mut *state;
            steam_warnings::finish(ban_session, api_key, plan, fetched, stores)
        };
        self.overlay_session_marks(&mut load.warnings);
        load
    }

    /// A warning load in one blocking call: Steam bans or the Roblox session
    /// probe. `None` for platforms without warnings.
    pub fn load_warning_states_blocking(
        &self,
        backend: &dyn Backend,
        stores: &mut ClientStores,
        settings: &AppSettings,
        accounts: &[PlatformAccount],
        options: WarningLoadOptions,
        now_ms: f64,
    ) -> Option<WarningLoad> {
        match self.kind {
            AdapterKind::Steam => {
                let step = self.steam_ban_plan(stores, settings, accounts, options, now_ms)?;
                Some(match step {
                    BanStep::Done(load) => load,
                    BanStep::Fetch(plan) => {
                        let fetched = steam_warnings::fetch(&plan, backend);
                        self.steam_ban_finish(&plan, fetched, stores)
                    }
                })
            }
            AdapterKind::Roblox => {
                let needs_probe = self.state().roblox_sessions.needs_probe(
                    settings,
                    accounts,
                    options.force_refresh,
                );
                if !needs_probe {
                    return Some(self.state().roblox_sessions.warning_map());
                }
                let result = RobloxSessions::probe(backend);
                Some(self.state().roblox_sessions.finish_probe(result))
            }
            _ if self.has_session_marks() => {
                self.check_riot_sessions(backend);
                Some(WarningLoad {
                    warnings: self.session_warning_states().unwrap_or_default(),
                    outcome: None,
                    toasts: Vec::new(),
                })
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------ Steam key

    /// Whether Steam has an API key, memoized for the session.
    pub fn steam_has_api_key(&self, backend: &dyn Backend) -> BackendResult<bool> {
        let generation = {
            let state = self.state();
            if let Some(known) = state.api_key.cached() {
                return Ok(known);
            }
            state.api_key.generation()
        };
        let value = backend.steam_has_api_key()?;
        self.state().api_key.finish_read(generation, value);
        Ok(value)
    }

    /// Stores the Steam API key and forgets the memo.
    pub fn steam_set_api_key(&self, backend: &dyn Backend, key: &str) -> BackendResult<()> {
        backend.steam_set_api_key(key)?;
        self.state().api_key.invalidate();
        Ok(())
    }

    // ------------------------------------------------------------ toasts

    /// The toast for a tab with no accounts.
    pub fn no_accounts_toast(&self) -> Option<Text> {
        Some(match &self.kind {
            AdapterKind::Steam => Text::key(steam::NO_ACCOUNTS_TOAST_KEY),
            AdapterKind::Riot => Text::key(riot::NO_ACCOUNTS_TOAST_KEY),
            AdapterKind::Roblox => Text::key(roblox::NO_ACCOUNTS_TOAST_KEY),
            AdapterKind::Generic(config) => Text::with_optional(
                config.no_accounts_toast_key.clone(),
                config.message_params.clone(),
            ),
        })
    }

    /// The hint for a tab with no accounts.
    pub fn no_accounts_hint(&self) -> Option<Text> {
        match &self.kind {
            AdapterKind::Roblox => Some(Text::key(roblox::NO_ACCOUNTS_HINT_KEY)),
            AdapterKind::Generic(config) => config
                .no_accounts_hint_key
                .as_ref()
                .map(|key| Text::with_optional(key.clone(), config.message_params.clone())),
            _ => None,
        }
    }

    /// The dedicated toast for a failed switch, `None` for the generic one.
    pub fn switch_error_toast(&self, message: &str) -> Option<Text> {
        match self.kind {
            AdapterKind::Steam => steam::switch_error_toast(message),
            AdapterKind::Roblox => roblox::switch_error_toast(message),
            AdapterKind::Riot => riot::switch_error_toast(message),
            AdapterKind::Generic(_) => generic::stopped_toast(message),
        }
    }

    /// The dedicated toast for a failed account load, `None` for the generic
    /// one.
    pub fn load_error_toast(&self, message: &str) -> Option<Text> {
        match self.kind {
            AdapterKind::Steam => steam::load_error_toast(message),
            _ => None,
        }
    }

    /// The dedicated toast for a failed add, `None` for the generic one.
    pub fn add_error_toast(&self, message: &str) -> Option<Text> {
        match self.kind {
            AdapterKind::Riot => riot::add_error_toast(message),
            AdapterKind::Generic(_) => generic::stopped_toast(message),
            _ => None,
        }
    }
}
