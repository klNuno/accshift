//! The real backend: every command runs on `accshift-core`, on the user's
//! app directories.
//!
//! The process state (boot state, PIN session, HTTP client, telemetry)
//! lives in [`RealBackend`]. Window work (show, backdrop subclass,
//! geometry, the boot failsafe) is the shell's.
//!
//! Every method blocks the calling thread: call them from `crate::jobs`,
//! never the UI thread. Switch, forget, setup, Steam tools, Riot capture and
//! the Roblox cookie add take the cross-process lock file the CLI and older
//! installs also take (`accshift_core::lock`), so two apps can never switch
//! together.

mod app;
mod backup;
mod boot;
mod context;
mod descriptors;
mod pin;
mod platform;
mod riot;
mod roblox;
mod steam;
mod telemetry;
mod utility;
mod wallpaper;

pub use app::{UI_DETAILS_MAX_BYTES, UI_LOG_CAP};
pub use boot::BootState;
pub use context::{EguiAppContext, BUNDLE_IDENTIFIER};
pub use descriptors::{SELECT_FILTERS, SELECT_TITLE};
pub use platform::busy_status;
pub use telemetry::{
    app_version, complete_mode_b_forget, note_mode_b_not_found, process_pending_forgets,
    stage_mode_b_opt_out, telemetry_install_ids, FORGET_NOT_FOUND, NO_ENDPOINT,
    SHUTDOWN_FLUSH_DEADLINE, SURFACE,
};

use crate::backend::Backend;
use crate::error::{BackendError, BackendResult};
use crate::types::*;
use accshift_core::error::PlatformError;
use accshift_core::pin::PinSession;
use accshift_core::platforms::steam::switch_params::CloseGame;
use accshift_core::telemetry::Event;
use accshift_core::AppCtx;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Cross-process lock budget of every mutating command.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// Budget for cancelling a setup: a detached Riot or Steam setup launch holds
/// the lock for up to about 20 s, and a cancel waits it out.
pub const CANCEL_SETUP_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the last store writes and the window geometry wait at close for
/// a running operation, their window already hidden. Longer than the slowest switch: Riot waits
/// 45 s for an identity it cannot confirm, on top of its close and launch.
pub const CLOSE_LOCK_TIMEOUT: Duration = Duration::from_secs(120);

/// Takes the cross-process exclusive lock (`accshift_core::lock`, the file
/// `<local data>/state/.accshift.lock` the CLI and older installs also
/// take) on this thread, runs `f`, releases it. The nested config writes `f`
/// makes see the guard on their own thread and skip re-locking, which is
/// why the lock and `f` share the thread.
///
/// A second instance, an older install still running or the CLI holding the
/// lock past `timeout` makes this fail with `LockContended`, "Another
/// accshift instance is holding the lock".
pub(super) fn locked_within<T>(
    c: &AppCtx,
    timeout: Duration,
    f: impl FnOnce(AppCtx) -> Result<T, PlatformError>,
) -> Result<T, PlatformError> {
    let _lock = accshift_core::lock::acquire_exclusive(&**c, timeout)?;
    f(c.clone())
}

/// [`locked_within`] with the 2 s budget.
pub(super) fn locked<T>(
    c: &AppCtx,
    f: impl FnOnce(AppCtx) -> Result<T, PlatformError>,
) -> Result<T, PlatformError> {
    locked_within(c, LOCK_TIMEOUT, f)
}

/// See the module documentation. One per process: the PIN session, the boot
/// state and the UI log cap are per instance.
pub struct RealBackend {
    ctx: accshift_core::AppCtx,
    boot: BootState,
    pin: PinSession,
    http: OnceLock<accshift_core::http::Client>,
    ui_logs_written: AtomicU32,
    telemetry: telemetry::Telemetry,
    diagnostic: Mutex<Option<crate::backend::SupportDiagnostic>>,
    /// The outcome of [`Self::migrate_config_early`], for the next boot
    /// payload to report.
    early_migration: Mutex<Option<String>>,
}

impl RealBackend {
    /// On the user's real app directories, with the HTTP client built lazily
    /// on first use and telemetry pointed at the build-time endpoint
    /// (`accshift_core::telemetry::TELEMETRY_URL`). The queue itself starts
    /// with [`Self::start_telemetry`].
    pub fn new() -> Result<Self, String> {
        Ok(Self::build(
            Arc::new(EguiAppContext::new()?),
            Some(accshift_core::telemetry::TELEMETRY_URL.to_string()),
        ))
    }

    /// On any directory layout (tests, a parity scratch folder). The HTTP
    /// client is built on first use. No telemetry endpoint: nothing is ever
    /// sent, and `/forget` or `/export` answer [`NO_ENDPOINT`].
    pub fn with_context(ctx: accshift_core::AppCtx) -> Self {
        Self::build(ctx, None)
    }

    fn build(ctx: accshift_core::AppCtx, telemetry_endpoint: Option<String>) -> Self {
        Self {
            ctx,
            boot: BootState::default(),
            pin: PinSession::new(),
            http: OnceLock::new(),
            ui_logs_written: AtomicU32::new(0),
            telemetry: telemetry::Telemetry::new(telemetry_endpoint),
            diagnostic: Mutex::default(),
            early_migration: Mutex::new(None),
        }
    }

    /// Migrates a pre-1.0 config now rather than in the next
    /// [`Backend::get_boot_payload`], which reports this outcome instead.
    /// The shell runs it before anything else reads the config (the
    /// telemetry consent), while the rest of the boot runs alongside.
    pub fn migrate_config_early(&self) {
        let outcome = app::migrate_legacy_config(&self.ctx);
        *self
            .early_migration
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(outcome);
    }

    pub fn context(&self) -> &accshift_core::AppCtx {
        &self.ctx
    }

    /// The boot state `finish_boot` marks; the shell reads it for its
    /// failsafe.
    pub fn boot_state(&self) -> &BootState {
        &self.boot
    }

    /// The PIN session every switch command checks
    /// (`PinSession::ensure_unlocked`).
    pub fn pin_session(&self) -> &PinSession {
        &self.pin
    }

    /// The shared HTTP client (`boot::build_http_client`).
    pub fn http_client(&self) -> Result<&accshift_core::http::Client, String> {
        if let Some(client) = self.http.get() {
            return Ok(client);
        }
        let client = boot::build_http_client()?;
        Ok(self.http.get_or_init(|| client))
    }
}

impl Backend for RealBackend {
    fn support_diagnostic(&self) -> Option<crate::backend::SupportDiagnostic> {
        *self.diagnostic.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get_boot_payload(&self) -> BackendResult<BootPayload> {
        let early = self
            .early_migration
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        app::boot_payload(&self.ctx, early)
    }
    fn get_runtime_os(&self) -> BackendResult<String> {
        Ok(app::runtime_os())
    }
    fn detect_streaming_software(&self) -> BackendResult<bool> {
        Ok(utility::streaming_software_running())
    }
    fn migrate_legacy_config(&self) -> BackendResult<String> {
        Ok(app::migrate_legacy_config(&self.ctx))
    }
    fn load_client_storage_snapshot(&self) -> BackendResult<ClientStorageSnapshot> {
        app::load_snapshot(&self.ctx)
    }
    fn save_client_storage_store(
        &self,
        store_id: &str,
        value: &Value,
    ) -> BackendResult<Option<String>> {
        app::save_store(self, store_id, value)
    }
    fn get_storage_manifest(&self) -> BackendResult<StorageManifest> {
        app::manifest(&self.ctx)
    }
    fn log_app_event(
        &self,
        level: &str,
        source: &str,
        message: &str,
        details: Option<&str>,
    ) -> BackendResult<()> {
        app::log_app_event(self, level, source, message, details)
    }
    fn finish_boot(&self, source: &str, marks: Option<&Value>) -> BackendResult<()> {
        app::finish_boot(self, source, marks)
    }
    fn avatar_cache_dir(&self) -> Option<std::path::PathBuf> {
        self.ctx.app_cache_dir().ok().map(|dir| dir.join("avatars"))
    }
    /// Only the shipped `accshift-gui` release exe writes the Run value, the
    /// same guard the scheme registration uses: a debug or renamed build
    /// would register a path the installed app never launches.
    #[cfg(windows)]
    fn set_autostart(&self, enabled: bool) -> BackendResult<()> {
        use crate::lifecycle::autostart;
        if !autostart::manages_current_exe() {
            return Ok(());
        }
        autostart::apply(enabled).map_err(BackendError::new)
    }
    fn pin_unlock(&self, code: &str) -> BackendResult<PinUnlockResult> {
        pin::unlock(self, code)
    }
    fn pin_lock(&self) -> BackendResult<()> {
        pin::lock(self);
        Ok(())
    }
    fn platform_get_accounts(&self, platform_id: &str) -> BackendResult<Value> {
        platform::get_accounts(self, platform_id)
    }
    fn platform_get_startup_snapshot(&self, platform_id: &str) -> BackendResult<Value> {
        platform::get_startup_snapshot(self, platform_id)
    }
    fn platform_get_current_account(&self, platform_id: &str) -> BackendResult<String> {
        platform::get_current_account(self, platform_id)
    }
    fn platform_switch_account(
        &self,
        platform_id: &str,
        account_id: &str,
        params: &Value,
    ) -> BackendResult<()> {
        platform::switch_account(self, platform_id, account_id, params)
    }
    fn platform_forget_account(
        &self,
        platform_id: &str,
        account_id: &str,
        close_game: &CloseGame,
    ) -> BackendResult<()> {
        platform::forget_account(self, platform_id, account_id, close_game)
    }
    fn platform_restore_previous_session(
        &self,
        platform_id: &str,
        account_id: &str,
    ) -> BackendResult<()> {
        platform::restore_previous_session(self, platform_id, account_id)
    }
    /// Blocks while the platform's launcher is stopped and its session
    /// cleared; the egui wizard then polls `platform_get_setup_status`.
    fn platform_begin_setup(
        &self,
        platform_id: &str,
        params: &Value,
    ) -> BackendResult<SetupStatus> {
        platform::begin_setup(self, platform_id, params)
    }
    fn platform_get_setup_status(
        &self,
        platform_id: &str,
        setup_id: &str,
    ) -> BackendResult<SetupStatus> {
        platform::get_setup_status(self, platform_id, setup_id)
    }
    fn platform_cancel_setup(&self, platform_id: &str, setup_id: &str) -> BackendResult<()> {
        platform::cancel_setup(self, platform_id, setup_id)
    }
    fn platform_get_path(&self, platform_id: &str) -> BackendResult<String> {
        platform::get_path(self, platform_id)
    }
    fn platform_set_path(&self, platform_id: &str, path: &str) -> BackendResult<()> {
        platform::set_path(self, platform_id, path)
    }
    /// The platform's folder dialog: same thread rule as
    /// [`Self::descriptor_select_file`].
    fn platform_select_path(&self, platform_id: &str) -> BackendResult<String> {
        platform::select_path(platform_id)
    }
    fn platform_detect_installed(&self) -> BackendResult<Vec<String>> {
        Ok(platform::detect_installed(self))
    }
    fn platform_set_account_label(
        &self,
        platform_id: &str,
        account_id: &str,
        label: &str,
    ) -> BackendResult<()> {
        platform::set_account_label(self, platform_id, account_id, label)
    }
    fn platform_dry_run(&self, platform_id: &str, account_id: &str) -> BackendResult<DryRunPlan> {
        platform::dry_run(self, platform_id, account_id)
    }
    /// A folder or file that cannot be read is in the answer
    /// (`incomplete`), not an error: the platforms that did read stay usable.
    fn reload_user_platforms(&self) -> BackendResult<UserPlatformReport> {
        Ok(descriptors::reload(&self.ctx))
    }
    /// Thread constraint: the `rfd` dialog runs on the thread that calls this
    /// and blocks it until the user picks or cancels, so the egui shell
    /// chooses that thread. On Windows and Linux (xdg portal) any thread
    /// works: give it a job thread, never the UI thread, or the window
    /// freezes behind the dialog. On macOS `rfd` hops to the main thread
    /// itself, so the UI thread must keep running its event loop while the
    /// job waits. The dialog has no parent window: it is not modal to ours.
    fn descriptor_select_file(&self) -> BackendResult<String> {
        descriptors::select_file()
    }
    fn descriptor_preview_file(&self, path: &str) -> BackendResult<DescriptorPreview> {
        descriptors::preview(&self.ctx, path)
    }
    fn descriptor_install_file(
        &self,
        path: &str,
        digest: &str,
    ) -> BackendResult<UserPlatformReport> {
        descriptors::install(&self.ctx, path, digest)
    }
    fn descriptor_remove(&self, platform_id: &str) -> BackendResult<UserPlatformReport> {
        descriptors::remove(&self.ctx, platform_id)
    }
    fn open_descriptors_folder(&self) -> BackendResult<()> {
        descriptors::open_folder(&self.ctx)
    }
    /// The save dialog: same thread rule as [`Self::descriptor_select_file`].
    fn backup_select_export_path(&self, title: &str, all_files: &str) -> BackendResult<String> {
        backup::select_export_path(title, all_files)
    }
    fn backup_export(&self, path: &str) -> BackendResult<BackupReport> {
        backup::export(&self.ctx, path)
    }
    /// The file picker: same thread rule as [`Self::descriptor_select_file`].
    fn backup_select_import_file(&self, title: &str, all_files: &str) -> BackendResult<String> {
        backup::select_import_file(title, all_files)
    }
    fn backup_preview(&self, path: &str) -> BackendResult<BackupPreview> {
        backup::preview(&self.ctx, path)
    }
    fn backup_restore(&self, path: &str, digest: &str) -> Result<BackupReport, RestoreError> {
        backup::restore(&self.ctx, path, digest)
    }
    fn open_url(&self, url: &str) -> BackendResult<()> {
        utility::open_url(url)
    }
    fn open_logs_folder(&self) -> BackendResult<()> {
        utility::open_logs_folder(&self.ctx)
    }
    fn settings_dir(&self) -> Option<std::path::PathBuf> {
        utility::settings_dir(&self.ctx).ok()
    }
    fn open_settings_folder(&self) -> BackendResult<()> {
        utility::open_settings_folder(&self.ctx)
    }
    /// Captures on the calling thread (a job thread): see `real/wallpaper.rs`.
    fn get_desktop_wallpaper(&self) -> BackendResult<Option<WallpaperSnapshot>> {
        Ok(wallpaper::desktop_wallpaper())
    }
    fn steam_set_api_key(&self, key: &str) -> BackendResult<()> {
        steam::set_api_key(self, key)
    }
    fn steam_has_api_key(&self) -> BackendResult<bool> {
        Ok(steam::has_api_key(self))
    }
    fn steam_open_api_key_page(&self) -> BackendResult<()> {
        steam::open_api_key_page()
    }
    fn steam_switch_account_and_launch_game(
        &self,
        username: &str,
        app_id: &str,
        run_as_admin: bool,
        launch_options: &str,
        shutdown_mode: &str,
        close_game: &CloseGame,
    ) -> BackendResult<()> {
        steam::switch_and_launch_game(
            self,
            username,
            app_id,
            run_as_admin,
            launch_options,
            shutdown_mode,
            close_game,
        )
    }
    fn steam_get_profile_info(&self, steam_id: &str) -> BackendResult<Option<ProfileInfo>> {
        steam::profile_info(self, steam_id)
    }
    fn steam_get_profile_infos(
        &self,
        steam_ids: &[String],
    ) -> BackendResult<BTreeMap<String, ProfileInfo>> {
        steam::profile_infos(self, steam_ids)
    }
    fn steam_get_player_bans(&self, steam_ids: &[String]) -> BackendResult<Vec<BanInfo>> {
        steam::player_bans(self, steam_ids)
    }
    fn steam_copy_game_settings(
        &self,
        from_steam_id: &str,
        to_steam_id: &str,
        app_id: &str,
    ) -> BackendResult<GameSettingsCopy> {
        steam::copy_game_settings(self, from_steam_id, to_steam_id, app_id)
    }
    fn steam_config_games(&self, source: &str) -> BackendResult<Vec<CopyableGame>> {
        steam::config_games(self, source)
    }
    fn steam_copy_configs(
        &self,
        source: &str,
        game: &str,
        targets: &[String],
    ) -> BackendResult<BulkEditResult> {
        steam::copy_configs(self, source, game, targets)
    }
    fn steam_get_copyable_games(&self, from_steam_id: &str) -> BackendResult<Vec<CopyableGame>> {
        steam::copyable_games(self, from_steam_id)
    }
    fn steam_open_userdata(&self, steam_id: &str) -> BackendResult<()> {
        steam::open_userdata(self, steam_id)
    }
    fn steam_clear_browser_cache(&self, params: &Value) -> BackendResult<()> {
        steam::clear_browser_cache(self, params)
    }
    fn steam_is_running(&self) -> BackendResult<bool> {
        Ok(accshift_core::platforms::steam::is_running())
    }
    fn steam_running_game(&self) -> BackendResult<Option<String>> {
        let ctx = self.ctx.clone();
        Ok(accshift_core::platforms::steam::running_game(ctx))
    }
    fn steam_bulk_edit(&self, request: BulkEditRequest) -> BackendResult<BulkEditResult> {
        steam::bulk_edit(self, request)
    }
    fn steam_get_account_games(&self, steam_id: &str) -> BackendResult<Vec<CopyableGame>> {
        steam::account_games(self, steam_id)
    }
    fn cs2_bridge_get_settings(&self) -> BackendResult<Cs2BridgeSettings> {
        Ok(steam::cs2_get_settings(self))
    }
    fn cs2_bridge_set_settings(
        &self,
        enabled: bool,
        url: &str,
        token: Option<&str>,
    ) -> BackendResult<()> {
        steam::cs2_set_settings(self, enabled, url, token)
    }
    fn cs2_bridge_fetch(&self) -> BackendResult<Vec<Cs2BridgeAccount>> {
        steam::cs2_fetch(self)
    }
    fn cs2_bridge_check(&self, steam_id: &str) -> BackendResult<Option<Cs2BridgeAccount>> {
        steam::cs2_check(self, steam_id)
    }
    fn cs2_bridge_test(&self) -> BackendResult<Cs2BridgeTestResult> {
        steam::cs2_test(self)
    }
    fn riot_capture_profile(&self, profile_id: &str) -> BackendResult<()> {
        riot::capture_profile(self, profile_id)
    }

    fn riot_open_client(&self, profile_id: &str) -> BackendResult<()> {
        riot::open_client(self, profile_id)
    }

    fn riot_reconnect_profile(&self, profile_id: &str) -> BackendResult<()> {
        riot::reconnect(self, profile_id)
    }
    fn session_marks_revision(&self) -> u64 {
        accshift_core::platforms::session_marks::revision()
    }
    fn session_watches_running(&self) -> bool {
        accshift_core::platforms::session_marks::watches_running()
    }
    fn riot_check_sessions(&self) -> BackendResult<Vec<String>> {
        riot::check_sessions(self)
    }
    fn session_marks(
        &self,
        platform_id: &str,
    ) -> BackendResult<Vec<crate::types::SessionMarkInfo>> {
        let marks =
            accshift_core::platforms::session_marks::platform_marks(self.ctx.clone(), platform_id)?;
        Ok(marks
            .into_iter()
            .map(|mark| crate::types::SessionMarkInfo {
                account_id: mark.account_id,
                state: match mark.state {
                    accshift_core::platforms::session_marks::SessionState::Expired => "expired",
                    accshift_core::platforms::session_marks::SessionState::PasswordNeeded => {
                        "passwordNeeded"
                    }
                }
                .to_string(),
            })
            .collect())
    }
    fn riot_get_installed_games(&self) -> BackendResult<Vec<RiotGame>> {
        riot::installed_games()
    }
    fn riot_switch_profile_and_launch_game(
        &self,
        profile_id: &str,
        product_id: &str,
    ) -> BackendResult<()> {
        riot::switch_and_launch_game(self, profile_id, product_id)
    }
    fn roblox_add_account_by_cookie(&self, cookie: &str) -> BackendResult<RobloxAccount> {
        roblox::add_account_by_cookie(self, cookie)
    }
    fn roblox_get_profile_info(&self, user_id: &str) -> BackendResult<RobloxProfileInfo> {
        roblox::profile_info(self, user_id)
    }
    fn roblox_check_sessions(&self) -> BackendResult<Vec<String>> {
        roblox::check_sessions(self)
    }
    fn list_custom_themes(&self) -> BackendResult<Vec<CustomTheme>> {
        utility::list_themes(&self.ctx)
    }
    fn read_custom_themes(&self) -> BackendResult<CustomThemeList> {
        utility::read_themes(&self.ctx)
    }
    fn save_custom_theme(&self, theme: &CustomTheme) -> BackendResult<()> {
        utility::save_theme(&self.ctx, theme)
    }
    fn delete_custom_theme(&self, theme_id: &str) -> BackendResult<()> {
        utility::delete_theme(&self.ctx, theme_id)
    }
    fn telemetry_get_state(&self) -> BackendResult<TelemetryUiState> {
        Ok(telemetry::get_state(&*self.ctx))
    }
    fn telemetry_set_mode_a(&self, enabled: bool) -> BackendResult<()> {
        telemetry::set_mode_a(self, enabled)
    }
    fn telemetry_set_mode_b(&self, enabled: bool) -> BackendResult<()> {
        telemetry::set_mode_b(self, enabled)
    }
    fn telemetry_retry_forget(&self) -> BackendResult<()> {
        telemetry::retry_forget(self)
    }
    fn telemetry_complete_onboarding(
        &self,
        mode_a_enabled: bool,
        mode_b_enabled: bool,
    ) -> BackendResult<()> {
        telemetry::complete_onboarding(self, mode_a_enabled, mode_b_enabled)
    }
    /// The `telemetry_track_*` commands (commands/telemetry.rs lines
    /// 192-318) only queue; the queue drops whatever the consent refuses.
    fn telemetry_track_persona_switch(&self, platforms: u64, succeeded: u64) -> BackendResult<()> {
        self.telemetry.track(Event::PersonaSwitch {
            platforms,
            succeeded,
        });
        Ok(())
    }
    fn telemetry_track_account_added(&self, platform_id: &str) -> BackendResult<()> {
        self.telemetry.track(Event::AccountAdded {
            platform: platform_id.to_string(),
        });
        Ok(())
    }
    fn telemetry_track_account_add_started(&self, platform_id: &str) -> BackendResult<()> {
        self.telemetry.track(Event::AccountAddStarted {
            platform: platform_id.to_string(),
        });
        Ok(())
    }
    fn telemetry_track_account_add_cancelled(&self, platform_id: &str) -> BackendResult<()> {
        self.telemetry.track(Event::AccountAddCancelled {
            platform: platform_id.to_string(),
        });
        Ok(())
    }
    fn telemetry_track_operation_failed(
        &self,
        operation: &str,
        error_code: &str,
        platform_id: Option<&str>,
    ) -> BackendResult<()> {
        self.telemetry.track(Event::OperationFailed {
            operation: operation.to_string(),
            platform: platform_id.map(str::to_string),
            error_code: error_code.to_string(),
        });
        Ok(())
    }
    fn telemetry_track_update(
        &self,
        stage: &str,
        target_version: Option<&str>,
        error_code: Option<&str>,
    ) -> BackendResult<()> {
        if let Some(event) = telemetry::update_event(stage, target_version, error_code) {
            self.telemetry.track(event);
        }
        Ok(())
    }
    fn telemetry_track_settings_snapshot(&self, snapshot: &SettingsSnapshot) -> BackendResult<()> {
        self.telemetry
            .track(telemetry::settings_snapshot_event(snapshot));
        Ok(())
    }
    fn telemetry_track_streamer_mode(&self) -> BackendResult<()> {
        self.telemetry.track(Event::StreamerModeActivated);
        Ok(())
    }
    fn telemetry_export(&self) -> BackendResult<Value> {
        telemetry::export(self)
    }
}

/// The error of a command this OS does not have (`Command <name> not
/// found`): the Riot and Roblox commands off Windows.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn not_registered(command: &str) -> BackendError {
    BackendError::new(format!("Command {command} not found"))
}

#[cfg(test)]
mod tests {
    use super::RealBackend;

    #[test]
    fn real_backend_new_defers_http_client_until_first_use() {
        let backend = RealBackend::new().unwrap();
        assert!(
            backend.http.get().is_none(),
            "RealBackend::new must not build the HTTP client eagerly on the launch path"
        );
        let first: *const accshift_core::http::Client = backend.http_client().unwrap();
        assert!(backend.http.get().is_some());
        let second: *const accshift_core::http::Client = backend.http_client().unwrap();
        assert_eq!(first, second);
    }
}
