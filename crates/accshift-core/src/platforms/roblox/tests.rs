use super::*;

#[test]
fn unwrap_registry_cookie_strips_envelope() {
    assert_eq!(
        unwrap_registry_cookie("COOK::<abc123>"),
        Some("abc123".to_string())
    );
}

#[test]
fn unwrap_registry_cookie_falls_back_to_raw() {
    // Older format / manual edit without the COOK::<> wrapper.
    assert_eq!(
        unwrap_registry_cookie("rawcookievalue"),
        Some("rawcookievalue".to_string())
    );
}

#[test]
fn unwrap_registry_cookie_trims_whitespace() {
    assert_eq!(
        unwrap_registry_cookie("COOK::<  spaced  >"),
        Some("spaced".to_string())
    );
}

#[test]
fn unwrap_registry_cookie_empty_is_none() {
    assert_eq!(unwrap_registry_cookie(""), None);
    assert_eq!(unwrap_registry_cookie("COOK::<>"), None);
    assert_eq!(unwrap_registry_cookie("   "), None);
}

#[test]
fn unwrap_registry_cookie_roundtrips_write_format() {
    // The value write_cookie_to_registry would set must read back identically.
    let cookie = "_|WARNING:-DO-NOT-SHARE-THIS.--Sharing-this-will...|_FAKE";
    let written = format!("COOK::<{cookie}>");
    assert_eq!(unwrap_registry_cookie(&written), Some(cookie.to_string()));
}

#[test]
fn a_switch_never_kills_roblox_studio() {
    // Studio can hold unsaved work: only the game client is closed.
    assert_eq!(ROBLOX_SWITCH_KILL_NAMES, ["RobloxPlayerBeta.exe"]);
}

// -- The live Studio cookie is saved to the account it authenticates ------

struct TempCtx {
    root: PathBuf,
}

impl AppContext for TempCtx {
    fn app_config_dir(&self) -> Result<PathBuf, String> {
        Ok(self.root.clone())
    }
    fn app_data_dir(&self) -> Result<PathBuf, String> {
        Ok(self.root.clone())
    }
    fn app_local_data_dir(&self) -> Result<PathBuf, String> {
        Ok(self.root.clone())
    }
    fn app_cache_dir(&self) -> Result<PathBuf, String> {
        Ok(self.root.clone())
    }
}

/// A store in a temp folder, removed on drop.
struct Store(TempCtx);

impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.root);
    }
}

impl Store {
    /// `(user id, cookie, last_used_at)`; an empty cookie is an account
    /// carried from another machine without one.
    fn new(tag: &str, accounts: &[(&str, &str, u64)]) -> Self {
        let root = env::temp_dir().join(format!(
            "accshift-roblox-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let store = Self(TempCtx { root });
        let accounts: Vec<_> = accounts
            .iter()
            .map(|(id, cookie, last_used_at)| RobloxAccountConfig {
                user_id: (*id).into(),
                username: format!("user-{id}"),
                display_name: format!("User {id}"),
                cookie_encrypted: if cookie.is_empty() {
                    String::new()
                } else {
                    crate::os::encrypt_secret(cookie).unwrap()
                },
                last_used_at: Some(*last_used_at),
            })
            .collect();
        save_account_configs(&store.0, &accounts).unwrap();
        store
    }

    /// Runs the save before a switch with `live` in the registry, which
    /// Roblox says belongs to `owner` (`None`: it refuses the cookie).
    fn persist(&self, live: &str, owner: Option<u64>) -> bool {
        let refused = CookieCheckError::from_status(crate::http::StatusCode::UNAUTHORIZED);
        self.persist_checked(live, owner.ok_or(refused)).unwrap()
    }

    /// [`Self::persist`] with Roblox's whole answer: the owner, or why it did
    /// not name one.
    fn persist_checked(
        &self,
        live: &str,
        answer: Result<u64, CookieCheckError>,
    ) -> Result<bool, String> {
        persist_rotated_cookie(
            &self.0,
            &load_account_configs(&self.0),
            || Ok(Some(live.to_string())),
            |cookie| {
                assert_eq!(cookie, live);
                answer.map(|id| AuthenticatedUserResponse {
                    id,
                    name: format!("user-{id}"),
                    display_name: format!("User {id}"),
                })
            },
        )
    }

    fn cookie(&self, id: &str) -> String {
        let accounts = load_account_configs(&self.0);
        let account = accounts.iter().find(|a| a.user_id == id).unwrap();
        if account.cookie_encrypted.is_empty() {
            return String::new();
        }
        crate::os::decrypt_secret(&account.cookie_encrypted).unwrap()
    }
}

#[test]
fn a_rotated_cookie_is_saved_to_its_account_after_another_one_was_added() {
    // Studio renewed 11's cookie in the registry, then 22 was added: 22 is
    // the most recent account but never wrote the registry.
    let store = Store::new(
        "added",
        &[("11", "old-11", 1_000), ("22", "cookie-22", 2_000)],
    );

    assert!(store.persist("new-11", Some(11)), "nothing was saved");

    assert_eq!(store.cookie("11"), "new-11");
    assert_eq!(store.cookie("22"), "cookie-22");
}

#[test]
fn a_rotated_cookie_is_saved_when_a_carried_account_is_more_recent() {
    // The portable config half drops Roblox cookies, so a config carried to
    // another machine has accounts with a recent date but no cookie.
    let store = Store::new("carried", &[("11", "old-11", 1_000), ("22", "", 2_000)]);

    assert!(store.persist("new-11", Some(11)));

    assert_eq!(store.cookie("11"), "new-11");
    assert_eq!(store.cookie("22"), "");
}

#[test]
fn a_live_cookie_of_an_unknown_or_unverified_account_changes_nothing() {
    let store = Store::new(
        "unknown",
        &[("11", "old-11", 1_000), ("22", "cookie-22", 2_000)],
    );

    for owner in [Some(33), None] {
        assert!(!store.persist("live-33", owner));
        assert_eq!(store.cookie("11"), "old-11");
        assert_eq!(store.cookie("22"), "cookie-22");
        assert_eq!(load_account_configs(&store.0).len(), 2);
    }
}

#[test]
fn a_live_cookie_already_saved_is_not_sent_to_roblox() {
    let store = Store::new(
        "saved",
        &[("11", "cookie-11", 1_000), ("22", "cookie-22", 2_000)],
    );

    let rewritten = persist_rotated_cookie(
        &store.0,
        &load_account_configs(&store.0),
        || Ok(Some("cookie-11".to_string())),
        |_| panic!("asked Roblox about a cookie that is already saved"),
    );

    assert_eq!(rewritten, Ok(false));
}

/// Why Roblox did not name a cookie's account, per HTTP status.
fn check_failed(status: u16) -> CookieCheckError {
    CookieCheckError::from_status(crate::http::StatusCode::from_u16(status).unwrap())
}

#[test]
fn a_live_cookie_nobody_could_check_stops_the_switch() {
    let store = Store::new(
        "unchecked",
        &[("11", "old-11", 1_000), ("22", "cookie-22", 2_000)],
    );
    // No answer at all: offline, no HTTP client, a body nobody could read.
    let unanswered = CookieCheckError::from("Could not read user response".to_string());

    for error in [
        unanswered,
        check_failed(404),
        check_failed(408),
        check_failed(429),
        check_failed(500),
        check_failed(503),
    ] {
        assert_eq!(
            store.persist_checked("new-11", Err(error.clone())),
            Err(crate::platforms::ROBLOX_LIVE_SESSION_UNCHECKED.to_string()),
            "{}: the switch overwrites the only copy of the session",
            error.message
        );
        assert_eq!(store.cookie("11"), "old-11");
        assert_eq!(store.cookie("22"), "cookie-22");
    }
}

#[test]
fn a_live_cookie_roblox_rejects_does_not_stop_the_switch() {
    let store = Store::new("rejected", &[("11", "old-11", 1_000)]);

    for status in [401, 403] {
        assert_eq!(
            store.persist_checked("dead-11", Err(check_failed(status))),
            Ok(false),
            "HTTP {status}"
        );
        assert_eq!(store.cookie("11"), "old-11");
    }
}
