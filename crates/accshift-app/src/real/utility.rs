//! Utility commands: open a URL, open the logs or the settings folder,
//! custom themes, streaming detection.

use crate::error::BackendResult;
use crate::types::{CustomTheme, CustomThemeList};
use accshift_core::error::PlatformError;
use accshift_core::{os, storage, themes, AppContext};
use std::path::PathBuf;

/// Backs `Backend::open_url`: `accshift_core::os::open_url`, which
/// trims, refuses any scheme outside `http`, `https`, `mailto`, `steam` and
/// `roblox-player`, then hands the URL to `open::that_detached`.
pub(super) fn open_url(url: &str) -> BackendResult<()> {
    os::open_url(url).map_err(|e| PlatformError::from(e).into())
}

/// Backs `Backend::open_logs_folder`.
pub(super) fn open_logs_folder(c: &dyn AppContext) -> BackendResult<()> {
    let dir = storage::app_log_root(c).map_err(PlatformError::other)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| PlatformError::other(format!("create log dir: {e}")))?;
    os::open_folder(&dir).map_err(|e| PlatformError::from(e).into())
}

/// Backs `Backend::settings_dir`.
pub(super) fn settings_dir(c: &dyn AppContext) -> Result<PathBuf, String> {
    let file = storage::client_store_path(c, storage::STORE_SETTINGS)?;
    let dir = file.parent().ok_or("settings.json has no folder")?;
    Ok(dir.to_path_buf())
}

/// Backs `Backend::open_settings_folder`.
pub(super) fn open_settings_folder(c: &dyn AppContext) -> BackendResult<()> {
    let dir = settings_dir(c).map_err(PlatformError::other)?;
    os::open_folder(&dir).map_err(|e| PlatformError::from(e).into())
}

/// Backs `Backend::detect_streaming_software`.
pub(super) fn streaming_software_running() -> bool {
    os::is_streaming_software_running()
}

/// Backs `Backend::list_custom_themes`.
pub(super) fn list_themes(c: &dyn AppContext) -> BackendResult<Vec<CustomTheme>> {
    Ok(themes::list_custom_themes(c)?)
}

/// Backs `Backend::read_custom_themes`.
pub(super) fn read_themes(c: &dyn AppContext) -> BackendResult<CustomThemeList> {
    Ok(themes::read_custom_themes(c)?)
}

/// Backs `Backend::save_custom_theme`.
pub(super) fn save_theme(c: &dyn AppContext, theme: &CustomTheme) -> BackendResult<()> {
    Ok(themes::save_custom_theme(c, theme)?)
}

/// Backs `Backend::delete_custom_theme`.
pub(super) fn delete_theme(c: &dyn AppContext, theme_id: &str) -> BackendResult<()> {
    Ok(themes::delete_custom_theme(c, theme_id)?)
}
