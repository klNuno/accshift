//! Reading the signed-in EA account out of the app's per-account settings.
//!
//! The session itself is sealed. Beside it, the EA app keeps one
//! `user_<number>.ini` for each account that ever signed in here, plus
//! `user_unknown.ini` for nobody, and writes the one of the live account each
//! time it starts. The newest one therefore names the account the app last ran
//! on, not the session that is in place: a session put there by a switch is
//! still under the name of the account that left.
//!
//! PRIVACY CONSTRAINT: only the account id leaves this module.

use std::path::Path;
use std::time::SystemTime;

use super::{HookContext, HookIdentity, NativeHook};

/// The folder of the settings files.
const USERS_PATH: &str = "users";
/// The session, which names nobody.
const SESSION_PATH: &str = "session";

/// How long after the settings, in milliseconds, a session is still the one of
/// their account: the app writes both when it starts. An estimate, no real start
/// was timed.
const SAME_START: u64 = 60_000;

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
        let mut files = Vec::new();
        for entry in std::fs::read_dir(ctx.path(USERS_PATH)?).ok()? {
            let entry = entry.ok()?;
            if is_user_file(&entry.file_name().to_string_lossy()) {
                // One whose date is unknown may be the newest.
                files.push((written(&entry.path())?, entry.path()));
            }
        }
        let newest = files.iter().map(|(written, _)| *written).max()?;
        if !ctx.is_current(newest) {
            return None;
        }
        // Renewed since, or the one of somebody who signed in since: the next
        // start of the app tells.
        let session = ctx.path(SESSION_PATH).and_then(written);
        if session.is_some_and(|session| session > newest + SAME_START) {
            return None;
        }
        // An older one names another account, so nobody is better than a guess
        // when the newest cannot be read, or two were written at once.
        let mut ids = files
            .iter()
            .filter(|(written, _)| *written == newest)
            .map(|(_, path)| user_id(&text(&std::fs::read(path).ok()?)));
        let id = ids.next()??;
        ids.all(|other| other.as_ref() == Some(&id))
            .then_some(HookIdentity {
                id,
                display_name: None,
            })
    }

    fn late_session(&self) -> Option<&'static str> {
        Some(SESSION_PATH)
    }
}

/// `user_unknown.ini` is the one of nobody.
fn is_user_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("user_") && name.ends_with(".ini") && name != "user_unknown.ini"
}

fn written(path: &Path) -> Option<u64> {
    let modified = path.metadata().ok()?.modified().ok()?;
    let since = modified.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Some(since.as_millis() as u64)
}

/// The settings hold what the user typed, a folder for one, in an encoding
/// nothing promises. The key and the number read the same in all of them, once
/// the zeros of UTF-16 and a leading byte order mark are gone.
fn text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes).replace('\0', "");
    let mark = ['\u{feff}', '\u{fffd}'];
    text.trim_start_matches(mark).to_string()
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
            "user_unknown.ini",
        ] {
            assert!(!is_user_file(other));
        }
    }

    const ONE: &str = "user.userid=1000000000001\r\n";
    const TWO: &str = "user.userid=1000000000002\r\n";

    struct Users(crate::test_fs::TempDir);

    impl Users {
        fn new() -> Self {
            Self(crate::test_fs::TempDir::new("accshift-ea-users"))
        }

        /// Writes a settings file, last written `at` seconds after 1970.
        fn write(&self, name: &str, body: &[u8], at: u64) -> &Self {
            std::fs::write(self.0.join(name), body).unwrap();
            let file = std::fs::File::options()
                .write(true)
                .open(self.0.join(name))
                .unwrap();
            let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at);
            file.set_modified(at).unwrap();
            self
        }

        fn named(&self) -> Option<String> {
            let paths = [
                (USERS_PATH.to_string(), self.0.to_path_buf()),
                (SESSION_PATH.to_string(), self.0.join("cookie.ini")),
            ];
            let ctx = HookContext::new(paths.into_iter().collect());
            USER_FILES.identity(&ctx).map(|found| found.id)
        }
    }

    #[test]
    fn settings_in_any_encoding_name_their_account() {
        let wide = |text: &str| -> Vec<u8> {
            let units = text.encode_utf16().flat_map(u16::to_le_bytes);
            [0xFF, 0xFE].into_iter().chain(units).collect()
        };
        for body in [
            // A folder name in the encoding of an older Windows.
            [b"user.downloads=D:/T\xE9l\xE9\r\n", TWO.as_bytes()].concat(),
            [b"\xEF\xBB\xBF", TWO.as_bytes()].concat(),
            wide(TWO),
            wide(&format!("user.language=fr_FR\r\n{TWO}")),
        ] {
            let users = Users::new();
            users.write("user_1.ini", ONE.as_bytes(), 1000);
            users.write("user_2.ini", &body, 2000);
            assert_eq!(users.named().as_deref(), Some("1000000000002"));
        }
    }

    #[test]
    fn a_newest_file_that_names_nobody_does_not_leave_it_to_an_older_one() {
        let users = Users::new();
        users.write("user_1.ini", ONE.as_bytes(), 1000);
        users.write("user_unknown.ini", b"user.language=fr_FR\r\n", 3000);
        assert_eq!(users.named().as_deref(), Some("1000000000001"));

        // Written, and not yet with an id.
        users.write("user_2.ini", b"user.language=fr_FR\r\n", 2000);
        assert_eq!(users.named(), None);

        let held = crate::test_fs::Unreadable::new(&users.0.join("user_2.ini"), TWO.as_bytes());
        assert_eq!(users.named(), None);
        drop(held);
        assert_eq!(users.named().as_deref(), Some("1000000000002"));
    }

    #[test]
    fn a_session_much_newer_than_the_settings_is_not_said_to_be_theirs() {
        let users = Users::new();
        users.write("user_1.ini", ONE.as_bytes(), 1000);
        let margin = SAME_START / 1000;
        for (at, named) in [
            (500, true),
            (1000 + margin, true),
            (1001 + margin, false),
            (1000 + 48 * 3600, false),
        ] {
            users.write("cookie.ini", b"sealed", at);
            assert_eq!(users.named().is_some(), named, "session written at {at}");
        }
    }

    #[test]
    fn two_newest_files_that_disagree_name_nobody() {
        let users = Users::new();
        users.write("user_1.ini", ONE.as_bytes(), 1000);
        users.write("user_2.ini", TWO.as_bytes(), 1000);
        assert_eq!(users.named(), None);
        users.write("user_2.ini", ONE.as_bytes(), 1000);
        assert_eq!(users.named().as_deref(), Some("1000000000001"));
        users.write("user_3.ini", TWO.as_bytes(), 2000);
        assert_eq!(users.named().as_deref(), Some("1000000000002"));
    }
}
