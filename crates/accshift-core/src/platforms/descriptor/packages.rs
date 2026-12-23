//! Where Windows keeps the packages a descriptor names.

use super::schema::PackageCandidate;
use std::path::PathBuf;

/// The folders this package has here, one per installed version.
pub fn folders(package: &PackageCandidate) -> Vec<PathBuf> {
    #[cfg(test)]
    if let Some(found) = fake::folders(package) {
        return found;
    }
    crate::os::package_folders(&package.family, &package.application_id)
}

/// The installed packages of the current test thread.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static INSTALLED: RefCell<Option<Vec<(String, PathBuf)>>> = const { RefCell::new(None) };
    }

    /// Makes `folders`, each with its application, the only packages of this
    /// thread.
    #[cfg(windows)]
    pub fn install(folders: &[(&str, PathBuf)]) {
        let folders = folders
            .iter()
            .map(|(app, folder)| (app.to_string(), folder.clone()))
            .collect();
        INSTALLED.with(|installed| *installed.borrow_mut() = Some(folders));
    }

    pub(super) fn folders(package: &PackageCandidate) -> Option<Vec<PathBuf>> {
        INSTALLED.with(|installed| {
            installed.borrow().as_ref().map(|installed| {
                installed
                    .iter()
                    .filter(|(app, _)| *app == package.app_user_model_id())
                    .map(|(_, folder)| folder.clone())
                    .collect()
            })
        })
    }
}
