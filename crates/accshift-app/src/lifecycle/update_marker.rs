//! What an install ended on, told by the next launch.
//!
//! The process that starts an install cannot report its outcome: on Windows
//! it hands over to the NSIS setup and exits, elsewhere it relaunches at
//! once. So [`super::update_flow::run_command`] writes a small marker (the
//! version it ran, the version it installs) right before the install, and
//! the next launch reads it: running the target version, the install took
//! (`update_applied`); still the old one, it failed (`update_failed` with
//! `install_failed`). The marker is deleted either way. A missing, corrupt
//! or unreadable marker is no outcome, never an error: boot goes on.

use super::boot::track_update;
use super::update_flow::{UpdateErrorCode, UpdateStage};
use crate::backend::Backend;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The marker's file name in the app's local data folder.
pub const FILE_NAME: &str = "update-install.json";

/// The marker in `dir`, the app's local data folder.
pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// The marker of the app whose folders `ctx` gives; `None` without a local
/// data folder.
pub fn path_for(ctx: &dyn accshift_core::AppContext) -> Option<PathBuf> {
    ctx.app_local_data_dir().ok().map(|dir| path_in(&dir))
}

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    from: String,
    target: String,
}

/// Writes the marker of an install from `from` to `target`, its folder
/// made if needed.
pub fn write(path: &Path, from: &str, target: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let marker = Marker {
        from: from.to_string(),
        target: target.to_string(),
    };
    let text = serde_json::to_string(&marker).map_err(std::io::Error::other)?;
    std::fs::write(path, text)
}

/// Deletes the marker, if any: the install failed in this process and was
/// reported here.
pub fn clear(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// What the last install ended on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastInstall {
    /// This launch runs the version it installed.
    Applied { version: String },
    /// This launch still runs the version it replaced.
    Failed { version: String },
}

impl LastInstall {
    /// The update telemetry of this outcome: stage, target version, error
    /// code.
    pub fn track(&self) -> (UpdateStage, &str, Option<UpdateErrorCode>) {
        match self {
            Self::Applied { version } => (UpdateStage::Applied, version, None),
            Self::Failed { version } => (
                UpdateStage::Failed,
                version,
                Some(UpdateErrorCode::InstallFailed),
            ),
        }
    }
}

/// Reads and deletes the marker. `None`: no marker, a corrupt one, or a
/// launch of neither version (another install since).
pub fn take(path: &Path, running: &str) -> Option<LastInstall> {
    let text = std::fs::read_to_string(path).ok();
    clear(path);
    let text = text?;
    // Any install since the failure settles it; only a new failure stays.
    let _ = std::fs::remove_file(failed_path(path));
    let marker: Marker = serde_json::from_str(&text).ok()?;
    if running == marker.target {
        Some(LastInstall::Applied {
            version: marker.target,
        })
    } else if running == marker.from {
        let _ = std::fs::write(failed_path(path), &marker.target);
        Some(LastInstall::Failed {
            version: marker.target,
        })
    } else {
        None
    }
}

/// Beside the marker at `marker`: the version whose install failed.
fn failed_path(marker: &Path) -> PathBuf {
    marker.with_file_name("update-failed-target")
}

/// The version an earlier launch failed to install: it installs again only
/// on a click, launch after launch, until an install goes through.
pub fn failed_target(marker: &Path) -> Option<String> {
    let text = std::fs::read_to_string(failed_path(marker)).ok()?;
    let version = text.trim();
    (!version.is_empty()).then(|| version.to_string())
}

/// [`take`], then its telemetry. Called once per launch, after the
/// telemetry queue started.
pub fn report_last_install(backend: &dyn Backend, path: &Path, running: &str) {
    if let Some(last) = take(path, running) {
        let (stage, version, code) = last.track();
        track_update(
            backend,
            stage.as_str(),
            Some(version),
            code.map(UpdateErrorCode::as_str),
        );
    }
}
