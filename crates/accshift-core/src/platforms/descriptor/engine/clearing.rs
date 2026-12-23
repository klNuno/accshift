//! The caches that clearing the live state leaves.

#[allow(unused_imports)]
use super::*;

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
