//! Reading the signed-in EA account out of the app's per-account settings.
//!
//! The session itself is sealed. Beside it, the EA app keeps one
//! `user_<number>.ini` for each account that ever signed in here, plus
//! `user_unknown.ini` for nobody, and writes the one of the live account each
//! time it starts. The newest one that holds an id therefore names the account
//! the app last ran on, not the session that is in place: a session put there
//! by a switch is still under the name of the account that left.
//!
//! PRIVACY CONSTRAINT: only the account id leaves this module.

use std::path::Path;
use std::time::SystemTime;

use super::{HookContext, HookIdentity, NativeHook};

/// The folder of the settings files.
const USERS_PATH: &str = "users";
/// The session, which names nobody.
const SESSION_PATH: &str = "session";

pub struct UserFilesHook;

pub static USER_FILES: UserFilesHook = UserFilesHook;

impl NativeHook for UserFilesHook {
    fn name(&self) -> &'static str {
        "ea-user-files"
    }

    fn required_paths(&self) -> &'static [&'static str] {
        &[USERS_PATH, SESSION_PATH]
    }

    fn identity(&self, ctx: &HookContext) -> Option<HookIdentity> {
        let mut files: Vec<_> = std::fs::read_dir(ctx.path(USERS_PATH)?)
            .ok()?
            .flatten()
            .filter(|entry| is_user_file(&entry.file_name().to_string_lossy()))
            .filter_map(|entry| Some((written(&entry.path())?, entry.path())))
            .filter(|(written, _)| ctx.is_current(*written))
            .collect();
        files.sort();
        let id = files.iter().rev().find_map(|(_, path)| {
            // One nobody signed in to holds no id.
            user_id(&std::fs::read_to_string(path).ok()?)
        })?;
        Some(HookIdentity {
            id,
            display_name: None,
        })
    }

    fn late_session(&self) -> Option<&'static str> {
        Some(SESSION_PATH)
    }
}

fn is_user_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("user_") && name.ends_with(".ini")
}

fn written(path: &Path) -> Option<u64> {
    let modified = path.metadata().ok()?.modified().ok()?;
    let since = modified.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some(since.as_millis() as u64)
}

fn user_id(settings: &str) -> Option<String> {
    settings.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        let named = key.trim().eq_ignore_ascii_case("user.userid");
        (named && !value.trim().is_empty()).then(|| value.trim().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_account_id_is_read() {
        let settings = "user.language=fr_FR\r\nuser.userid=1000000000001\r\nuser.other=2\r\n";
        assert_eq!(user_id(settings).as_deref(), Some("1000000000001"));
        for nobody in ["", "user.language=fr_FR", "user.userid=", "[user.userid]"] {
            assert_eq!(user_id(nobody), None);
        }
    }

    #[test]
    fn only_the_settings_of_accounts_are_looked_at() {
        assert!(is_user_file("user_123.ini"));
        for other in [
            "cookie.ini",
            "telemetry.ini",
            "machine.ini",
            "user_1.ini.bak",
        ] {
            assert!(!is_user_file(other));
        }
    }
}
