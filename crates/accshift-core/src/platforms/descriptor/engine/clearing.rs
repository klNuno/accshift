//! The caches that clearing the live state leaves.

#[allow(unused_imports)]
use super::*;
use crate::fs_utils::{is_reparse_point, should_ignore_name};
use crate::platforms::descriptor::schema::DirItem;

/// Deletes a folder of the session. What the captures leave out, a browser
/// cache for the most part, holds no session: it may stay when a program still
/// has it open.
pub(super) fn remove_captured(path: &Path, item: &DirItem) -> Result<(), String> {
    fn clear(dir: &Path, ignored: &[&str]) -> Result<(), String> {
        let entries =
            fs::read_dir(dir).map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
        let mut left = Ok(());
        for entry in entries {
            let entry = entry.map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
            let path = entry.path();
            let link = path.is_symlink() || is_reparse_point(&entry);
            let gone = if should_ignore_name(&entry.file_name().to_string_lossy(), ignored) {
                Ok(())
            } else if path.is_dir() && !link {
                // Stays when something the captures leave out is inside.
                clear(&path, ignored).inspect(|()| drop(fs::remove_dir(&path)))
            } else {
                remove(&path)
            };
            left = left.and(gone);
        }
        left
    }
    let ignored: Vec<&str> = item.ignored_names.iter().map(String::as_str).collect();
    // A link goes alone: what it leads to may be outside the declared roots.
    if ignored.is_empty() || !path.is_dir() || path.is_symlink() {
        return remove(path);
    }
    let cleared = clear(path, &ignored);
    let _ = remove(path);
    cleared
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
