//! A forgotten PIN, on the data folder a 2.0.3 install leaves: deleting
//! `settings.json`, and nothing else, starts without a PIN and keeps the rest.

use accshift_app::legacy_web_storage::{self, LegacyRead};
use accshift_app::real::RealBackend;
use accshift_app::secure::SecureScreen;
use accshift_app::storage::{initialize, LegacyLocalStorage, CLIENT_STORE_IDS};
use accshift_app::stores::{ClientStores, StoreContext};
use accshift_app::Backend;
use accshift_core::pin::{read_pin_lock, PinLock};
use accshift_core::storage::{client_store_path, platform_snapshots_dir};
use accshift_core::AppContext;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const STEAM_ID: &str = "76561198000000001";
/// `user/settings.json` as 2.0.3 writes it, bar the fields at their default.
const SETTINGS: &str = r#"{
  "language": "fr",
  "themeId": "midnight",
  "enabledPlatforms": ["steam", "epic"],
  "inactivityBlurSeconds": 60,
  "pinEnabled": true,
  "pinHash": "000102030405060708090a0b0c0d0e0f:e19d9507e40b77fbb7503faedce7cb4ebf8c6820a8b746d9dfa9fcab899ec65d"
}"#;
const USER_FILES: [(&str, &str); 8] = [
    ("settings.json", SETTINGS),
    (
        "folders.json",
        r#"{"version": 1, "folders": [{"id": "f1", "name": "Smurfs", "parentId": null, "platform": "steam"}],
            "itemOrder": {"root:steam": [{"type": "folder", "id": "f1"}], "f1": [{"type": "account", "id": "76561198000000001"}]}}"#,
    ),
    (
        "personas.json",
        r##"[{"id": "p1", "name": "Main", "color": "#a1b2c3", "image": null,
             "assignments": [{"platformId": "steam", "accountId": "76561198000000001"}]}]"##,
    ),
    (
        "account-card-notes.json",
        r#"{"76561198000000001": "ranked only"}"#,
    ),
    (
        "account-card-colors.json",
        r##"{"76561198000000001": "#8b5cf6"}"##,
    ),
    (
        "account-default-game.json",
        r#"{"76561198000000001": {"appId": "730", "name": "Counter-Strike 2"}}"#,
    ),
    ("folder-card-colors.json", r##"{"f1": "#f97316"}"##),
    ("view-mode.json", r#""list""#),
];

/// The app folders of one install, on a scratch folder removed on drop.
struct Install(PathBuf);

impl Install {
    fn of_2_0_3(tag: &str) -> Arc<Self> {
        let root = std::env::temp_dir().join(format!("accshift-pin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = Arc::new(Self(root));
        let user = install.settings_file().parent().unwrap().to_path_buf();
        for (name, text) in USER_FILES {
            write(&user.join(name), text);
        }
        // A saved session, a Steam account and the config that finds it.
        let epic = platform_snapshots_dir(&*install, "epic").unwrap();
        write(&epic.join("0123abcd").join("session.dat"), "sealed");
        let steam = install.0.join("steam");
        write(
            &steam.join("config").join("loginusers.vdf"),
            &format!(
                "\"users\"\n{{\n\t\"{STEAM_ID}\"\n\t{{\n\t\t\"AccountName\"\t\"alpha\"\n\t\t\
                 \"PersonaName\"\t\"Alpha\"\n\t\t\"MostRecent\"\t\"1\"\n\t}}\n}}\n"
            ),
        );
        RealBackend::with_context(install.clone())
            .platform_set_path("steam", steam.to_str().unwrap())
            .unwrap();
        install
    }

    fn settings_file(&self) -> PathBuf {
        client_store_path(self, accshift_core::storage::STORE_SETTINGS).unwrap()
    }

    /// Every file under the install but the logs, with its bytes.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let (mut files, mut folders) = (BTreeMap::new(), vec![self.0.clone()]);
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if !path.is_dir() {
                    files.insert(path.clone(), std::fs::read(&path).unwrap());
                } else if !path.ends_with("logs") {
                    folders.push(path);
                }
            }
        }
        files
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl AppContext for Install {
    fn app_config_dir(&self) -> Result<PathBuf, String> {
        Ok(self.0.join("config"))
    }
    fn app_data_dir(&self) -> Result<PathBuf, String> {
        Ok(self.0.join("data"))
    }
    fn app_local_data_dir(&self) -> Result<PathBuf, String> {
        Ok(self.0.join("local"))
    }
    fn app_cache_dir(&self) -> Result<PathBuf, String> {
        Ok(self.0.join("cache"))
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// One start of the app, `web` being what its first releases left in the
/// WebView storage.
fn start(install: &Arc<Install>, web: &LegacyLocalStorage) -> (RealBackend, ClientStores) {
    let real = RealBackend::with_context(install.clone());
    real.migrate_legacy_config().unwrap();
    let legacy = legacy_web_storage::read_for_boot_with(&**install, || LegacyRead {
        storage: web.clone(),
        notes: Vec::new(),
    });
    let legacy = legacy.map(|read| read.storage);
    let (storage, report) = initialize(&real, None, legacy.as_ref(), false);
    assert_eq!(report.load_error, None);
    (real, ClientStores::new(storage, StoreContext::shipped()))
}

fn asks_for_a_pin(stores: &ClientStores) -> bool {
    SecureScreen::new(stores.settings(), Instant::now()).is_pin_locked()
}

#[test]
fn deleting_only_the_settings_file_drops_the_pin_and_keeps_the_rest() {
    let install = Install::of_2_0_3("delete");
    let web = LegacyLocalStorage::new();
    let (real, stores) = start(&install, &web);
    assert!(asks_for_a_pin(&stores));
    assert!(matches!(read_pin_lock(&*install), PinLock::On(_)));

    let mut kept = install.files();
    // The folder the lock screen shows and opens.
    let settings = real.settings_dir().unwrap().join("settings.json");
    assert!(kept.remove(&settings).is_some());
    std::fs::remove_file(&settings).unwrap();

    let (real, stores) = start(&install, &web);
    assert!(!asks_for_a_pin(&stores));
    // The CLI and the switch commands read the lock from disk.
    assert!(matches!(read_pin_lock(&*install), PinLock::Off));
    assert_eq!(real.pin_unlock("0000").unwrap().status, "not_configured");

    assert_eq!(install.files(), kept, "another file changed");
    assert_eq!(stores.folders().folders[0].name, "Smurfs");
    assert_eq!(stores.personas()[0].name, "Main");
    assert_eq!(stores.account_card_note(STEAM_ID), "ranked only");
    assert_eq!(stores.account_card_color(STEAM_ID), "#8b5cf6");
    assert_eq!(stores.folder_card_color("f1"), "#f97316");
    let accounts = real.platform_get_accounts("steam").unwrap();
    assert!(accounts.to_string().contains(STEAM_ID), "{accounts}");
}

/// An install whose stores all exist has nothing left to take from the
/// WebView storage, and never takes its old settings, PIN included, back.
#[test]
fn the_oldest_settings_do_not_bring_the_pin_back() {
    let install = Install::of_2_0_3("web");
    for id in CLIENT_STORE_IDS {
        let path = client_store_path(&*install, id).unwrap();
        if !path.exists() {
            write(&path, "{}");
        }
    }
    let web: LegacyLocalStorage = [("accshift_settings".to_string(), SETTINGS.to_string())].into();
    let (_, stores) = start(&install, &web);
    assert!(asks_for_a_pin(&stores));

    std::fs::remove_file(install.settings_file()).unwrap();
    let (_, stores) = start(&install, &web);
    assert!(!asks_for_a_pin(&stores));
}
