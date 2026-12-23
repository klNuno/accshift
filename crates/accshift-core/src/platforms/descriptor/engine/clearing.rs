//! The caches that clearing the live state leaves.

#[allow(unused_imports)]
use super::*;
use crate::fs_utils::{is_link, should_ignore_name};
use crate::platforms::descriptor::schema::DirItem;

/// Stages the removal of a folder of the session. What the captures leave out,
/// a browser cache for the most part, holds no session and may be kept open by a
/// program: the folder then goes piece by piece, around it.
pub(super) fn stage_clear_dir(
    live: PathBuf,
    item: &DirItem,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    /// Whether all of `dir` goes, so that it goes in one piece.
    fn around(dir: &Path, ignored: &[&str], steps: &mut Vec<RestoreStep>) -> Result<bool, String> {
        let unread = |e: std::io::Error| format!("Could not read {}: {e}", dir.display());
        let before = steps.len();
        let mut whole = true;
        for entry in fs::read_dir(dir).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let live = entry.path();
            if should_ignore_name(&entry.file_name().to_string_lossy(), ignored) {
                whole = false;
            } else if live.is_dir() && !is_link(&entry) {
                whole &= around(&live, ignored, steps)?;
            } else {
                steps.push(RestoreStep::RemoveFile { live });
            }
        }
        if whole {
            steps.truncate(before);
            let live = dir.to_path_buf();
            steps.push(RestoreStep::RemoveDir { live });
        }
        Ok(whole)
    }
    let ignored: Vec<&str> = item.ignored_names.iter().map(String::as_str).collect();
    // A link goes alone: what it leads to may be outside the declared roots.
    if ignored.is_empty() || !live.is_dir() || live.is_symlink() {
        steps.push(RestoreStep::RemoveDir { live });
        return Ok(());
    }
    around(&live, &ignored, steps).map(drop)
}

impl DescriptorService {
    /// Removes the caches that are files, and logs one that stays. Clearing
    /// the caches only takes folders. A cache holds no credential, so one that
    /// cannot be removed stops nothing.
    pub(super) fn clear_cache_leftovers(&self, app: &dyn AppContext) {
        let Ok(runtime) = self.runtime(app) else {
            return;
        };
        for template in &runtime.profile.state.caches {
            let removed = match runtime.path(template) {
                Ok(path) => remove(&path),
                Err(error) => Err(error.to_string()),
            };
            if let Err(error) = removed {
                log_platform_error(
                    app,
                    &format!("{}.clear_caches", self.descriptor.id),
                    "A launcher cache stayed on disk",
                    error,
                );
            }
        }
    }
}
