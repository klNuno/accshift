//! The `Backend` trait: one blocking method per backend command, minus the
//! window controls the egui shell does itself.
//!
//! Method names are the command names the mock's scenario files record.
//! Return values serialize to the JSON those files hold. Every method
//! blocks: call it from [`crate::jobs`], never from the UI thread.

use crate::error::BackendResult;
use crate::types::*;
use accshift_core::platforms::steam::switch_params::CloseGame;
use serde_json::Value;
use std::collections::BTreeMap;

/// Only closed vocabulary codes are retained. The original error and its
/// account, path or custom platform name never enter the clipboard preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SupportDiagnostic {
    platform: &'static str,
    operation: &'static str,
    cause: &'static str,
}

impl SupportDiagnostic {
    pub(crate) fn new(
        platform: &str,
        operation: &str,
        cause: accshift_core::error::PlatformErrorKind,
    ) -> Self {
        use accshift_core::telemetry::{self, OPERATIONS};
        Self {
            platform: telemetry::platform_code(platform),
            operation: match operation {
                "switch" => "switch",
                "load" => "load",
                "setup" => "setup",
                _ => telemetry::code_from(operation, OPERATIONS),
            },
            cause: telemetry::error_code_for_kind(cause),
        }
    }

    pub fn preview(self) -> String {
        format!(
            "Accshift {} · {} · {} · {}",
            crate::lifecycle::updater::APP_VERSION,
            self.platform,
            self.operation,
            self.cause
        )
    }
}

thread_local! {
    static DIAGNOSTIC_MUTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs a backend call nobody asked for: what fails in it on this thread does
/// not replace [`Backend::support_diagnostic`].
pub(crate) fn without_diagnostic<R>(run: impl FnOnce() -> R) -> R {
    /// Unmutes on a panic too: the job threads outlive one.
    struct Unmute;
    impl Drop for Unmute {
        fn drop(&mut self) {
            DIAGNOSTIC_MUTED.set(false);
        }
    }
    DIAGNOSTIC_MUTED.set(true);
    let _unmute = Unmute;
    run()
}

pub(crate) fn diagnostic_muted() -> bool {
    DIAGNOSTIC_MUTED.get()
}

/// The logic layer the UI talks to. `Send + Sync` so one instance serves the
/// whole job pool.
pub trait Backend: Send + Sync {
    /// Last error of this process, in memory only. Safe on the UI thread.
    fn support_diagnostic(&self) -> Option<SupportDiagnostic> {
        None
    }

    // ---------------------------------------------------------------- app

    /// Legacy migration, client storage snapshot, custom themes, runtime OS and
    /// the user descriptor folder, in one call.
    fn get_boot_payload(&self) -> BackendResult<BootPayload>;
    /// `windows`, `macos` or `linux`.
    fn get_runtime_os(&self) -> BackendResult<String>;
    /// True when OBS, Streamlabs, XSplit and the like are running.
    fn detect_streaming_software(&self) -> BackendResult<bool>;
    /// `migrated`, `none` or `error:<message>`.
    fn migrate_legacy_config(&self) -> BackendResult<String>;
    fn load_client_storage_snapshot(&self) -> BackendResult<ClientStorageSnapshot>;
    /// The store's new fingerprint. `None` from the mock, which saves nothing.
    fn save_client_storage_store(
        &self,
        store_id: &str,
        value: &Value,
    ) -> BackendResult<Option<String>>;
    fn get_storage_manifest(&self) -> BackendResult<StorageManifest>;
    fn log_app_event(
        &self,
        level: &str,
        source: &str,
        message: &str,
        details: Option<&str>,
    ) -> BackendResult<()>;
    /// Boot milestones and first-run telemetry. The egui shell shows the
    /// window itself.
    fn finish_boot(&self, source: &str, marks: Option<&Value>) -> BackendResult<()>;
    /// Where downloaded avatars are kept between launches
    /// ([`crate::accounts::avatars::AvatarDiskCache`]). `None` keeps them in
    /// memory only: the mock, whose scenes must not depend on a past run.
    fn avatar_cache_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Launch at system startup, minimized to the tray
    /// ([`crate::lifecycle::autostart`]). Windows only; the mock and other
    /// platforms do nothing.
    fn set_autostart(&self, enabled: bool) -> BackendResult<()> {
        let _ = enabled;
        Ok(())
    }

    // ---------------------------------------------------------------- PIN

    fn pin_unlock(&self, code: &str) -> BackendResult<PinUnlockResult>;
    fn pin_lock(&self) -> BackendResult<()>;

    // ---------------------------------------------------------------- platforms

    /// The platform's own account list (`SteamAccount[]`, Riot profiles,
    /// `RobloxAccount[]`, descriptor accounts), as the command's `Value`.
    fn platform_get_accounts(&self, platform_id: &str) -> BackendResult<Value>;
    /// Accounts and current account in one call; the shape is the platform's.
    fn platform_get_startup_snapshot(&self, platform_id: &str) -> BackendResult<Value>;
    fn platform_get_current_account(&self, platform_id: &str) -> BackendResult<String>;
    /// Refused with the `pin_locked:` message while the PIN session is locked.
    fn platform_switch_account(
        &self,
        platform_id: &str,
        account_id: &str,
        params: &Value,
    ) -> BackendResult<()>;
    /// `close_game`: the user agreed to quit the running Steam game.
    fn platform_forget_account(
        &self,
        platform_id: &str,
        account_id: &str,
        close_game: &CloseGame,
    ) -> BackendResult<()>;
    /// Swaps the account's saved session with the one it replaced. A switch
    /// when the account is the one signed in, so the PIN guards it the same.
    fn platform_restore_previous_session(
        &self,
        platform_id: &str,
        account_id: &str,
    ) -> BackendResult<()>;
    fn platform_begin_setup(&self, platform_id: &str, params: &Value)
        -> BackendResult<SetupStatus>;
    fn platform_get_setup_status(
        &self,
        platform_id: &str,
        setup_id: &str,
    ) -> BackendResult<SetupStatus>;
    fn platform_cancel_setup(&self, platform_id: &str, setup_id: &str) -> BackendResult<()>;
    fn platform_get_path(&self, platform_id: &str) -> BackendResult<String>;
    fn platform_set_path(&self, platform_id: &str, path: &str) -> BackendResult<()>;
    /// Opens a folder picker. Cancelling is an error.
    fn platform_select_path(&self, platform_id: &str) -> BackendResult<String>;
    fn platform_detect_installed(&self) -> BackendResult<Vec<String>>;
    fn platform_set_account_label(
        &self,
        platform_id: &str,
        account_id: &str,
        label: &str,
    ) -> BackendResult<()>;
    fn platform_dry_run(&self, platform_id: &str, account_id: &str) -> BackendResult<DryRunPlan>;

    // ---------------------------------------------------------------- descriptors

    fn reload_user_platforms(&self) -> BackendResult<UserPlatformReport>;
    /// Opens a file picker. Cancelling is an error.
    fn descriptor_select_file(&self) -> BackendResult<String>;
    fn descriptor_preview_file(&self, path: &str) -> BackendResult<DescriptorPreview>;
    /// Installs the file whose preview answered `digest`; an error when it no
    /// longer holds the same text.
    fn descriptor_install_file(
        &self,
        path: &str,
        digest: &str,
    ) -> BackendResult<UserPlatformReport>;
    fn descriptor_remove(&self, platform_id: &str) -> BackendResult<UserPlatformReport>;
    fn open_descriptors_folder(&self) -> BackendResult<()>;

    // ---------------------------------------------------------------- backup

    /// Opens a save dialog titled `title` on `accshift-backup-<date>.json`;
    /// `all_files` names the filter that shows every file. Cancelling is an
    /// error. Same thread rule as [`Self::descriptor_select_file`].
    fn backup_select_export_path(&self, title: &str, all_files: &str) -> BackendResult<String>;
    /// Writes the backup of the current setup to `path`.
    fn backup_export(&self, path: &str) -> BackendResult<BackupReport>;
    /// Opens a file picker titled `title`, as the save dialog. Cancelling is
    /// an error.
    fn backup_select_import_file(&self, title: &str, all_files: &str) -> BackendResult<String>;
    /// What the backup at `path` holds; refused for a newer format or a file
    /// that does not read. Writes nothing.
    fn backup_preview(&self, path: &str) -> BackendResult<BackupPreview>;
    /// Copies the current files to `user/backups/pre-restore-<timestamp>/`,
    /// then replaces the stores with the backup's. Refused, with nothing
    /// written, when the file is no longer the one whose preview answered
    /// `digest`. A failure says whether it left restored files it could not
    /// put back.
    fn backup_restore(&self, path: &str, digest: &str) -> Result<BackupReport, RestoreError>;

    // ---------------------------------------------------------------- utility

    fn open_url(&self, url: &str) -> BackendResult<()>;
    fn open_logs_folder(&self) -> BackendResult<()>;
    /// The folder of `settings.json`, for the lock screen to show.
    fn settings_dir(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn open_settings_folder(&self) -> BackendResult<()>;
    /// `None` when there is nothing to capture (and always from the mock).
    fn get_desktop_wallpaper(&self) -> BackendResult<Option<WallpaperSnapshot>>;

    // ---------------------------------------------------------------- Steam

    fn steam_set_api_key(&self, key: &str) -> BackendResult<()>;
    fn steam_has_api_key(&self) -> BackendResult<bool>;
    fn steam_open_api_key_page(&self) -> BackendResult<()>;
    fn steam_switch_account_and_launch_game(
        &self,
        username: &str,
        app_id: &str,
        run_as_admin: bool,
        launch_options: &str,
        shutdown_mode: &str,
        close_game: &CloseGame,
    ) -> BackendResult<()>;
    fn steam_get_profile_info(&self, steam_id: &str) -> BackendResult<Option<ProfileInfo>>;
    /// Ids without a result are absent from the map.
    fn steam_get_profile_infos(
        &self,
        steam_ids: &[String],
    ) -> BackendResult<BTreeMap<String, ProfileInfo>>;
    fn steam_get_player_bans(&self, steam_ids: &[String]) -> BackendResult<Vec<BanInfo>>;
    fn steam_copy_game_settings(
        &self,
        from_steam_id: &str,
        to_steam_id: &str,
        app_id: &str,
    ) -> BackendResult<GameSettingsCopy>;
    fn steam_config_games(&self, source: &str) -> BackendResult<Vec<CopyableGame>>;
    fn steam_copy_configs(
        &self,
        source: &str,
        game: &str,
        targets: &[String],
    ) -> BackendResult<BulkEditResult>;
    fn steam_get_copyable_games(&self, from_steam_id: &str) -> BackendResult<Vec<CopyableGame>>;
    fn steam_open_userdata(&self, steam_id: &str) -> BackendResult<()>;
    /// `params`: as a Steam switch takes them.
    fn steam_clear_browser_cache(&self, params: &Value) -> BackendResult<()>;
    fn steam_is_running(&self) -> BackendResult<bool>;
    /// The running game that holds back what closes Steam, by name.
    fn steam_running_game(&self) -> BackendResult<Option<String>>;
    fn steam_bulk_edit(&self, request: BulkEditRequest) -> BackendResult<BulkEditResult>;
    fn steam_get_account_games(&self, steam_id: &str) -> BackendResult<Vec<CopyableGame>>;

    // ---------------------------------------------------------------- CS2 bridge

    fn cs2_bridge_get_settings(&self) -> BackendResult<Cs2BridgeSettings>;
    /// `token` `None` keeps the stored token, an empty one clears it.
    fn cs2_bridge_set_settings(
        &self,
        enabled: bool,
        url: &str,
        token: Option<&str>,
    ) -> BackendResult<()>;
    fn cs2_bridge_fetch(&self) -> BackendResult<Vec<Cs2BridgeAccount>>;
    /// `None` when the bridge is off.
    fn cs2_bridge_check(&self, steam_id: &str) -> BackendResult<Option<Cs2BridgeAccount>>;
    fn cs2_bridge_test(&self) -> BackendResult<Cs2BridgeTestResult>;

    // ---------------------------------------------------------------- Riot, Roblox

    fn riot_capture_profile(&self, profile_id: &str) -> BackendResult<()>;
    /// Opens the client to sign in to the profile. Another account in place
    /// is saved and signed out first, and the profile becomes current.
    fn riot_open_client(&self, profile_id: &str) -> BackendResult<()>;
    fn riot_reconnect_profile(&self, profile_id: &str) -> BackendResult<()>;
    /// Riot profile ids whose saved session is past its restore window,
    /// read offline from the snapshots. Unreadable ones are left out.
    fn riot_check_sessions(&self) -> BackendResult<Vec<String>>;
    /// A platform's session marks: after-the-fact ones the backend stored
    /// and the offline "password needed" reads. Unreadable data marks nothing.
    fn session_marks(&self, platform_id: &str)
        -> BackendResult<Vec<crate::types::SessionMarkInfo>>;
    /// Moves when the backend stored or lifted a session mark, for instance
    /// when a watch ends after its switch returned. One atomic read, safe on
    /// the UI thread. Backends without background watches stay at 0.
    fn session_marks_revision(&self) -> u64 {
        0
    }
    /// A post-switch session watch still runs, whatever started the switch
    /// (account, persona, deep link): the UI keeps waking to land its
    /// verdict. Safe on the UI thread.
    fn session_watches_running(&self) -> bool {
        false
    }
    /// The Riot games installed on this machine, in menu order.
    fn riot_get_installed_games(&self) -> BackendResult<Vec<RiotGame>>;
    /// Switches to the profile, then starts `product_id` instead of the bare
    /// Riot Client. Refused behind the PIN like a switch.
    fn riot_switch_profile_and_launch_game(
        &self,
        profile_id: &str,
        product_id: &str,
    ) -> BackendResult<()>;
    fn roblox_add_account_by_cookie(&self, cookie: &str) -> BackendResult<RobloxAccount>;
    fn roblox_get_profile_info(&self, user_id: &str) -> BackendResult<RobloxProfileInfo>;
    /// User ids whose stored session is dead.
    fn roblox_check_sessions(&self) -> BackendResult<Vec<String>>;

    // ---------------------------------------------------------------- themes

    /// Every usable theme file. One that is there but cannot be read is
    /// left out; only a folder that cannot be listed is an error.
    fn list_custom_themes(&self) -> BackendResult<Vec<CustomTheme>>;
    /// [`Self::list_custom_themes`], saying whether a theme file was left
    /// out because it could not be read: a reader that keeps such a list
    /// reads the folder again later. Not a command of its own; the answer of
    /// a backend that cannot tell is the whole list.
    fn read_custom_themes(&self) -> BackendResult<CustomThemeList> {
        Ok(CustomThemeList {
            themes: self.list_custom_themes()?,
            complete: true,
        })
    }
    fn save_custom_theme(&self, theme: &CustomTheme) -> BackendResult<()>;
    fn delete_custom_theme(&self, theme_id: &str) -> BackendResult<()>;

    // ---------------------------------------------------------------- telemetry

    fn telemetry_get_state(&self) -> BackendResult<TelemetryUiState>;
    fn telemetry_set_mode_a(&self, enabled: bool) -> BackendResult<()>;
    fn telemetry_set_mode_b(&self, enabled: bool) -> BackendResult<()>;
    fn telemetry_retry_forget(&self) -> BackendResult<()>;
    fn telemetry_complete_onboarding(
        &self,
        mode_a_enabled: bool,
        mode_b_enabled: bool,
    ) -> BackendResult<()>;
    fn telemetry_track_persona_switch(&self, platforms: u64, succeeded: u64) -> BackendResult<()>;
    fn telemetry_track_account_added(&self, platform_id: &str) -> BackendResult<()>;
    fn telemetry_track_account_add_started(&self, platform_id: &str) -> BackendResult<()>;
    fn telemetry_track_account_add_cancelled(&self, platform_id: &str) -> BackendResult<()>;
    fn telemetry_track_operation_failed(
        &self,
        operation: &str,
        error_code: &str,
        platform_id: Option<&str>,
    ) -> BackendResult<()>;
    /// `stage` is `available`, `downloaded`, `applied` or `failed`.
    fn telemetry_track_update(
        &self,
        stage: &str,
        target_version: Option<&str>,
        error_code: Option<&str>,
    ) -> BackendResult<()>;
    fn telemetry_track_settings_snapshot(&self, snapshot: &SettingsSnapshot) -> BackendResult<()>;
    fn telemetry_track_streamer_mode(&self) -> BackendResult<()>;
    /// What the telemetry backend holds for this install (Mode B).
    fn telemetry_export(&self) -> BackendResult<Value>;
}

#[test]
fn the_diagnostic_discards_personal_fields_and_unknown_codes() {
    let line = SupportDiagnostic::new(
        "player@example.org",
        "C:/users/Player",
        accshift_core::error::PlatformErrorKind::Io,
    )
    .preview();
    assert_eq!(
        line,
        format!(
            "Accshift {} · other · other · io",
            crate::lifecycle::updater::APP_VERSION
        )
    );
}
