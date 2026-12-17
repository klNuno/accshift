//! The setups earlier Windows updates left behind.
//!
//! The install writes the NSIS setup to a kept temp folder,
//! `{app}-{version}-updater-XXXXXX` ([`super::Update::extract`]), since the
//! setup runs after this process exits. Nothing deletes it then, so each
//! update left one in the temp folder for good. A later launch deletes them,
//! best effort and off the UI thread.

use semver::Version;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A setup folder younger than this may belong to an install that runs
/// now: it is left alone.
pub const STALE_SETUP_AGE: Duration = Duration::from_secs(60 * 60);

/// Deletes the setup folders of `app_name` in `temp` that are at least
/// [`STALE_SETUP_AGE`] old at `now`, and returns those it deleted. Only
/// folders (never a link or a file) named exactly as the install names
/// them; any error skips the entry.
pub fn remove_stale_setups(temp: &Path, app_name: &str, now: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|name| is_setup_folder(name, app_name))
        {
            continue;
        }
        // `symlink_metadata`: a link is never followed nor deleted.
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let old_enough = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_SETUP_AGE);
        if metadata.is_dir() && old_enough && std::fs::remove_dir_all(entry.path()).is_ok() {
            removed.push(entry.path());
        }
    }
    removed
}

/// `{app}-{version}-updater-XXXXXX`: a semver version and the six letters
/// or digits `tempfile` adds.
fn is_setup_folder(name: &str, app_name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix(app_name)
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    let Some((version, random)) = rest.rsplit_once("-updater-") else {
        return false;
    };
    random.len() == 6
        && random.chars().all(|c| c.is_ascii_alphanumeric())
        && Version::parse(version).is_ok()
}
