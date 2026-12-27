//! Platforms described as data instead of code.
//!
//! A descriptor says where a launcher lives, how to read the signed-in account
//! id, which files, folders and registry values make up a session, how to close
//! the launcher and how to start it again. [`engine::DescriptorService`] does
//! the rest, so adding a platform means adding a JSON file, not a Rust module.
//!
//! Shipped descriptors are compiled in and read-only. Every one of them is
//! validated by the test at the bottom of this file, so a broken descriptor
//! fails the build rather than a user's switch.
//!
//! Descriptors the user writes live in [`user_dir`] and are read at run time,
//! so adding a platform takes a file and a reload, never a compiler. They
//! never override a shipped one: an id this build already answers for is
//! refused by name, so a dropped-in file cannot quietly take over Steam.
//!
//! Four platforms stay hand-written, because none of them is a session made of
//! files. Steam parses VDF, reads ban state and edits accounts in bulk.
//! Battle.net has no per-account snapshot at all: switching rewrites one
//! quote-aware CSV field inside a shared config. Roblox keeps its session in a
//! single registry cookie and needs an HTTP client for quick-login codes and
//! avatars. Riot fits the state model but not the account model: it exposes
//! profiles carrying a tag line and a puuid, which the engine's accounts do not
//! describe. Forcing any of them through a descriptor would mean a descriptor
//! that is mostly a native hook, which is the code path this module replaces.

pub mod config_bridge;
pub mod cred;
pub mod engine;
pub mod hooks;
pub mod library;
mod packages;
pub mod paths;
pub mod plan;
pub mod reg;
pub mod schema;

use crate::context::AppContext;
use std::path::PathBuf;
use std::sync::OnceLock;

pub use engine::{
    launcher_replaced, launcher_still_running, never_started, restored_without_launcher,
    switched_without_launcher, unnamed_auto_sign_in, unnamed_session, unnamed_sign_in, unnamed_yet,
    write_refused, DescriptorOrigin, DescriptorService,
};
pub use schema::{Descriptor, DescriptorError};

/// The descriptors shipped with the app, as `(source name, body)`.
const EMBEDDED: &[(&str, &str)] = &[
    ("gog.json", include_str!("descriptors/gog.json")),
    ("jagex.json", include_str!("descriptors/jagex.json")),
    ("epic.json", include_str!("descriptors/epic.json")),
    ("ubisoft.json", include_str!("descriptors/ubisoft.json")),
    ("discord.json", include_str!("descriptors/discord.json")),
    ("ea.json", include_str!("descriptors/ea.json")),
    ("rockstar.json", include_str!("descriptors/rockstar.json")),
    ("chatgpt.json", include_str!("descriptors/chatgpt.json")),
    ("claude.json", include_str!("descriptors/claude.json")),
    (
        "antigravity.json",
        include_str!("descriptors/antigravity.json"),
    ),
    ("genshin.json", include_str!("descriptors/genshin.json")),
    ("starrail.json", include_str!("descriptors/starrail.json")),
    ("zenless.json", include_str!("descriptors/zenless.json")),
    (
        "petitplanet.json",
        include_str!("descriptors/petitplanet.json"),
    ),
];

/// Parses every shipped descriptor, keeping the failures rather than hiding
/// them: the caller decides whether a bad descriptor is fatal.
pub fn load_embedded() -> (Vec<Descriptor>, Vec<DescriptorError>) {
    let mut loaded = Vec::new();
    let mut errors = Vec::new();
    for (name, body) in EMBEDDED {
        match Descriptor::parse_shipped(&format!("embedded:{name}"), body) {
            Ok(descriptor) => loaded.push(descriptor),
            Err(error) => errors.push(error),
        }
    }
    (loaded, errors)
}

/// Every descriptor-driven service usable on this OS, built once.
///
/// A descriptor with no profile for the running OS is skipped: the platform is
/// simply absent here, which is not an error. Services are leaked because the
/// platform registry hands out `&'static dyn PlatformService` and they live as
/// long as the process anyway.
pub fn services() -> &'static [&'static DescriptorService] {
    &embedded().0
}

/// The accounts of a shipped descriptor platform whose snapshot says the
/// launcher does not keep the sign-in. An unknown platform reads as none.
pub fn not_remembered_ids(app: &dyn AppContext, platform_id: &str) -> Vec<String> {
    services()
        .iter()
        .find(|service| service.id() == platform_id)
        .map(|service| service.not_remembered_ids(app))
        .unwrap_or_default()
}

/// Undoes every restore and every capture the last run did not live to finish.
/// Returns what went wrong, for the log: the next operation on the platform
/// tries again.
pub fn settle_interrupted_operations(app: &dyn AppContext) -> Vec<String> {
    let user = user_services(app);
    services()
        .iter()
        .copied()
        .chain(&user)
        .filter_map(|service| {
            let error = service.settle_at_startup(app).err()?;
            Some(format!("{}: {error}", service.id()))
        })
        .collect()
}

/// The files among `files`, sorted as [`read_user`] does, that the registry
/// picks. One it skips answers for an id that is not its own.
pub(crate) fn picked(files: Vec<(PathBuf, Descriptor)>) -> Vec<(PathBuf, Descriptor)> {
    let mut taken = std::collections::HashSet::new();
    files
        .into_iter()
        .filter(|(_, descriptor)| {
            !super::is_shipped(&descriptor.id)
                && descriptor.current_profile().is_some()
                && taken.insert(descriptor.id.clone())
        })
        .collect()
}

/// The user's platforms as the registry would pick them, which may not be
/// filled yet.
fn user_services(app: &dyn AppContext) -> Vec<DescriptorService> {
    picked(read_user(app).loaded)
        .into_iter()
        .map(|(path, descriptor)| DescriptorService::new(descriptor, DescriptorOrigin::User(path)))
        .collect()
}

/// Why each shipped descriptor that did not validate was dropped.
fn embedded_rejections() -> &'static [String] {
    &embedded().1
}

/// The shipped services, and the reasons the rejected descriptors were
/// dropped.
type Embedded = (Vec<&'static DescriptorService>, Vec<String>);

fn embedded() -> &'static Embedded {
    static SERVICES: OnceLock<Embedded> = OnceLock::new();
    SERVICES.get_or_init(|| {
        let (descriptors, errors) = load_embedded();
        // A shipped descriptor that does not validate is a build mistake, and
        // `embedded_descriptors_all_validate` catches it in CI. In a debug
        // build it is loud here too; in release the platform is dropped rather
        // than taking the app down with it, and the reason reaches the log
        // through `log_embedded_rejections`.
        debug_assert!(
            errors.is_empty(),
            "shipped descriptor rejected: {}",
            errors
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        );
        let services = descriptors
            .into_iter()
            .filter(|descriptor| descriptor.current_profile().is_some())
            .map(|descriptor| {
                let service = DescriptorService::new(descriptor, DescriptorOrigin::Embedded);
                &*Box::leak(Box::new(service))
            })
            .collect();
        (services, errors.iter().map(ToString::to_string).collect())
    })
}

/// Writes each dropped shipped descriptor to the app log, once per process.
/// [`services`] runs with no context to log through, so the first load of the
/// user's descriptors, which has one, reports for it.
fn log_embedded_rejections(app: &dyn AppContext, rejections: &[String]) {
    for rejection in rejections {
        crate::platforms::log_platform_error(
            app,
            "descriptor.load_embedded",
            "A shipped platform descriptor was rejected",
            rejection.as_str(),
        );
    }
}

/// Where a user drops a descriptor of their own.
///
/// Next to the custom themes, under the config root rather than the local data
/// root: a descriptor is something the user wrote and would want to keep, not
/// a cache this machine happens to hold.
pub fn user_dir(app: &dyn AppContext) -> Result<PathBuf, String> {
    Ok(crate::storage::app_config_root(app)?.join("descriptors"))
}

/// Every `*.json` in [`user_dir`], parsed, each with the file it came from.
///
/// A missing folder is not an error: it means the user added none. A file that
/// does not validate is kept as an error rather than dropped, so whatever
/// lists them can name the file and the field instead of showing one platform
/// fewer than the user put there.
pub fn load_user(app: &dyn AppContext) -> (Vec<(PathBuf, Descriptor)>, Vec<DescriptorError>) {
    let read = read_user(app);
    (read.loaded, read.errors)
}

/// What [`read_user`] found in the user's descriptor folder.
pub struct UserDescriptors {
    pub loaded: Vec<(PathBuf, Descriptor)>,
    pub errors: Vec<DescriptorError>,
    /// False when the folder, an entry or a file that is there could not be
    /// read (denied, locked): a platform may be missing for that alone, and
    /// a reader that needs every one reads again later. A file that reads
    /// but does not validate leaves it true.
    pub complete: bool,
}

/// [`load_user`], saying whether every file there was read. Each error that
/// makes it incomplete is in `errors` too, so the folder's listing names it.
pub fn read_user(app: &dyn AppContext) -> UserDescriptors {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| log_embedded_rejections(app, embedded_rejections()));

    let mut read = UserDescriptors {
        loaded: Vec::new(),
        errors: Vec::new(),
        complete: true,
    };
    let unread = |read: &mut UserDescriptors, source: &str, e: String| {
        read.errors.push(DescriptorError::new(
            source,
            "",
            format!("could not be read: {e}"),
        ));
        read.complete = false;
    };

    let dir = match user_dir(app) {
        Ok(dir) => dir,
        Err(e) => {
            unread(&mut read, "user descriptors", e);
            return read;
        }
    };
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return read,
        Err(e) => {
            unread(&mut read, "user descriptors", e.to_string());
            return read;
        }
    };

    // Sorted, so two machines with the same folder report in the same order
    // and a collision always names the same file as the loser.
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(e) => {
                unread(&mut read, "user descriptors", e.to_string());
                continue;
            }
        };
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => files.push(path),
            // A folder, or a file gone since the folder was listed.
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => unread(&mut read, &source_of(&path), e.to_string()),
        }
    }
    files.sort();

    for path in files {
        let source = source_of(&path);
        match std::fs::read_to_string(&path) {
            Ok(body) => match Descriptor::parse(&source, &body) {
                Ok(descriptor) => read.loaded.push((path, descriptor)),
                Err(error) => read.errors.push(error),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Not UTF-8: read whole, and no descriptor.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => read.errors.push(
                DescriptorError::new(&source, "", format!("could not be read: {e}")),
            ),
            Err(e) => unread(&mut read, &source, e.to_string()),
        }
    }

    read
}

/// The file name of `path`, as the user sees it in the folder.
fn source_of(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::path::Path;

    /// An app whose every root is one scratch directory.
    pub struct TempCtx<R = PathBuf> {
        pub root: R,
    }

    impl<R: AsRef<Path> + Send + Sync> AppContext for TempCtx<R> {
        fn app_config_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.as_ref().to_path_buf())
        }
        fn app_data_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.as_ref().to_path_buf())
        }
        fn app_local_data_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.as_ref().to_path_buf())
        }
        fn app_cache_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.as_ref().to_path_buf())
        }
    }

    pub fn scratch(tag: &str) -> crate::test_fs::TempDir {
        crate::test_fs::TempDir::new(format!("accshift-user-descriptors-{tag}"))
    }

    /// A descriptor for `id` that nothing on this machine can satisfy: it
    /// detects on a path under the scratch root that is never created, so
    /// registering it can never make a test think a launcher is installed.
    pub fn fixture(id: &str, live_root: &Path) -> String {
        let live = live_root.display().to_string().replace('\\', "/");
        let profile = format!(
            r#"{{
              "roots": {{ "files": ["{live}"] }},
              "detect": {{ "pathExists": ["{live}/never-here"] }},
              "identity": {{
                "source": {{ "kind": "synthetic" }},
                "format": {{ "charset": "alphanumeric", "maxLength": 64 }},
                "current": "config"
              }},
              "state": {{
                "files": [
                  {{ "live": "{live}/session.json", "snapshot": "session.json", "snapshotMarker": true }}
                ]
              }},
              "close": {{ "processes": ["nothing-here.exe"] }},
              "setup": {{ "missingSnapshotHint": "Add this account through setup first." }}
            }}"#
        );
        format!(
            r#"{{
              "id": "{id}",
              "schemaVersion": 1,
              "name": "Fixture Launcher",
              "shortName": "Fixture",
              "os": {{ "windows": {profile}, "linux": {profile}, "macos": {profile} }}
            }}"#
        )
    }

    /// Held by every test that reloads the process-wide user registry, so
    /// two of them never swap it under each other.
    pub fn registry_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Writes `body` into the user descriptor folder as `name`.
    pub fn drop_in(app: &dyn AppContext, name: &str, body: &str) {
        let dir = user_dir(app).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), body).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::platforms::ids;

    #[test]
    fn a_folder_that_was_never_created_is_no_descriptors_and_no_errors() {
        let root = scratch("absent");
        let ctx = TempCtx { root: root.clone() };

        let (loaded, errors) = load_user(&ctx);

        assert!(loaded.is_empty());
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn a_descriptor_the_user_wrote_is_read_with_the_file_it_came_from() {
        let root = scratch("read");
        let ctx = TempCtx { root: root.clone() };
        drop_in(&ctx, "acme.json", &fixture("acme", &root));

        let (loaded, errors) = load_user(&ctx);

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].1.id, "acme");
        assert_eq!(loaded[0].0.file_name().unwrap(), "acme.json");
    }

    // Regression: a file the registry skips settled the journal of the platform
    // it shares its id with, and dropped every undo outside its own folders.
    #[test]
    fn startup_settles_only_the_platforms_the_registry_picks() {
        let root = scratch("startup-pick");
        let ctx = TempCtx { root: root.clone() };
        drop_in(&ctx, "acme.json", &fixture("acme", &root));
        drop_in(&ctx, "acme-again.json", &fixture("acme", &root));
        drop_in(&ctx, "steam.json", &fixture("steam", &root));

        let services = user_services(&ctx);
        let ids: Vec<&str> = services.iter().map(|service| service.id()).collect();
        assert_eq!(ids, ["acme"]);
    }

    #[test]
    fn a_file_that_is_not_a_descriptor_is_refused_by_name_and_never_dropped() {
        // Silently skipping it would show one platform fewer than the user put
        // in the folder, with nothing saying which file lost.
        let root = scratch("bad");
        let ctx = TempCtx { root: root.clone() };
        drop_in(&ctx, "broken.json", "{ not json at all");
        drop_in(&ctx, "good.json", &fixture("acme", &root));

        let (loaded, errors) = load_user(&ctx);

        assert_eq!(loaded.len(), 1, "the valid file still loads");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].source, "broken.json");
    }

    #[test]
    fn an_invalid_field_is_reported_with_the_field_and_what_was_expected() {
        let root = scratch("field");
        let ctx = TempCtx { root: root.clone() };
        let body = fixture("acme", &root).replace("\"schemaVersion\": 1", "\"schemaVersion\": 99");
        drop_in(&ctx, "acme.json", &body);

        let (loaded, errors) = load_user(&ctx);

        assert!(loaded.is_empty());
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].field, "schemaVersion", "{}", errors[0]);
        assert!(errors[0].problem.contains('1'), "{}", errors[0]);
    }

    #[test]
    fn anything_that_is_not_a_json_file_is_left_alone() {
        // The folder is a place a human works in: notes and backups live there
        // too, and neither is a platform nor an error.
        let root = scratch("other-files");
        let ctx = TempCtx { root: root.clone() };
        drop_in(&ctx, "notes.txt", "remember to finish this");
        drop_in(&ctx, "acme.json.bak", "{ half a descriptor");

        let (loaded, errors) = load_user(&ctx);

        assert!(loaded.is_empty());
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn embedded_descriptors_all_validate() {
        let (loaded, errors) = load_embedded();
        assert!(
            errors.is_empty(),
            "{}",
            errors
                .iter()
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(loaded.len(), EMBEDDED.len());
    }

    #[test]
    fn embedded_ids_are_unique_and_known_to_the_app() {
        // An id the rest of the app does not know about would register a
        // service nothing can reach.
        let (loaded, _) = load_embedded();
        let mut seen = Vec::new();
        for descriptor in &loaded {
            assert!(
                ids::ALL.contains(&descriptor.id.as_str()),
                "{} is not in ids::ALL",
                descriptor.id
            );
            assert!(
                !seen.contains(&descriptor.id),
                "duplicate id {}",
                descriptor.id
            );
            seen.push(descriptor.id.clone());
        }
    }

    #[test]
    fn shipped_descriptors_keep_the_error_strings_the_cli_classifies_on() {
        // `accshift switch` maps exit codes by matching these substrings, so
        // renaming a platform in its descriptor would silently change them.
        let (loaded, _) = load_embedded();
        for (id, short_name, name) in [
            (ids::GOG, "GOG", "GOG Galaxy"),
            (ids::JAGEX, "Jagex", "Jagex Launcher"),
            (ids::EPIC, "Epic", "Epic Games Launcher"),
            (ids::UBISOFT, "Ubisoft", "Ubisoft Connect"),
            (ids::DISCORD, "Discord", "Discord"),
            (ids::EA, "EA", "EA app"),
            (ids::ROCKSTAR, "Rockstar", "Rockstar Games Launcher"),
            (ids::CHATGPT, "ChatGPT", "ChatGPT"),
            (ids::CLAUDE, "Claude", "Claude"),
            (ids::ANTIGRAVITY, "Antigravity", "Antigravity"),
            (ids::GENSHIN, "Genshin", "Genshin Impact"),
            (ids::STARRAIL, "Star Rail", "Honkai: Star Rail"),
            (ids::ZENLESS, "Zenless", "Zenless Zone Zero"),
            (ids::PETITPLANET, "Petit Planet", "Petit Planet"),
        ] {
            let descriptor = loaded.iter().find(|d| d.id == id).unwrap();
            assert_eq!(descriptor.short_name, short_name);
            assert_eq!(descriptor.name, name);
        }
    }

    #[test]
    fn ubisoft_keeps_its_own_wording_for_a_bad_account_id() {
        // The generic message would read "Invalid Ubisoft account ID", and the
        // CLI classifies the exit code on the string the module used to emit.
        let (loaded, _) = load_embedded();
        let ubisoft = loaded.iter().find(|d| d.id == ids::UBISOFT).unwrap();
        let profile = ubisoft.os.values().next().unwrap();
        assert_eq!(
            profile.identity.format.invalid_message,
            "Invalid Ubisoft account UUID"
        );
    }

    // Regression: a shipped descriptor rejected in a release build vanished
    // with nothing in the log to explain the missing platform.
    #[test]
    fn a_rejected_shipped_descriptor_is_logged() {
        let root = crate::test_fs::TempDir::new("accshift-embedded-rejection");
        let app = test_support::TempCtx { root: root.clone() };
        log_embedded_rejections(&app, &["gog.json: identity.format: too long".to_string()]);
        let log = std::fs::read_to_string(crate::logging::log_file_path(&app).unwrap()).unwrap();
        assert!(log.contains("gog.json: identity.format: too long"), "{log}");
    }

    #[test]
    fn every_shipped_descriptor_is_accepted() {
        assert!(
            embedded_rejections().is_empty(),
            "{:?}",
            embedded_rejections()
        );
    }

    #[cfg(windows)]
    #[test]
    fn every_shipped_platform_has_a_service_on_windows() {
        let ids: Vec<&str> = services().iter().map(|s| s.id()).collect();
        for expected in [
            "gog",
            "jagex",
            "epic",
            "ubisoft",
            "discord",
            "ea",
            "rockstar",
            "chatgpt",
            "claude",
            "antigravity",
            "genshin",
            "starrail",
            "zenless",
            "petitplanet",
        ] {
            assert!(ids.contains(&expected), "{expected} has no service");
        }
    }

    // -----------------------------------------------------------------------
    // copy scoping: identity is captured, pure render cache is not
    // -----------------------------------------------------------------------

    fn windows_profile(id: &str) -> super::schema::OsProfile {
        let (loaded, _) = load_embedded();
        let descriptor = loaded.iter().find(|d| d.id == id).unwrap();
        descriptor.os.values().next().unwrap().clone()
    }

    #[test]
    fn gog_webcache_skips_render_caches_but_keeps_session_files() {
        // Proven on a real Galaxy profile: Cache + Code Cache + GPUCache +
        // DawnCache are ~94% of webcache/common and the client recreates them
        // on launch, while Cookies / Local Storage / IndexedDB carry the
        // sessions and must keep being captured.
        let profile = windows_profile(ids::GOG);
        let webcache = profile
            .state
            .directories
            .iter()
            .find(|d| d.snapshot == "webcache-common")
            .unwrap();
        for ignored in ["Cache", "Code Cache", "GPUCache", "DawnCache"] {
            assert!(
                webcache.ignored_names.iter().any(|n| n == ignored),
                "webcache-common no longer ignores {ignored}"
            );
        }
        // The integrations database is user data, never a cache.
        assert!(profile
            .state
            .directories
            .iter()
            .any(|d| d.snapshot == "storage"));
    }

    #[test]
    fn discord_network_cache_is_wiped_not_copied() {
        // Chromium HTTP cache: no cookies (separate file, not captured
        // either), no tokens (leveldb). Copied on every switch before,
        // deleted after the restore now.
        let profile = windows_profile(ids::DISCORD);
        assert!(
            !profile
                .state
                .directories
                .iter()
                .any(|d| d.snapshot == "network"),
            "discord Network is captured again"
        );
        assert!(
            profile
                .state
                .caches
                .iter()
                .any(|c| c.as_str().ends_with("/Network")),
            "discord Network is not wiped post-switch"
        );
        // The session itself still travels.
        assert!(profile
            .state
            .directories
            .iter()
            .any(|d| d.snapshot == "local_storage_leveldb"));
    }

    #[test]
    fn chromium_launchers_quit_before_capture() {
        // Galaxy holds its LevelDB LOCK exclusively while running: capturing
        // first always fails file sharing (os error 33, proven live), so the
        // abort-guard would only ever produce errors. Quit first, capture
        // quiesced files, like Discord already does. Jagex names nobody: a
        // capture taken before a close that is refused would be one more to
        // file under the account on the next try.
        let (loaded, _) = load_embedded();
        for id in [ids::GOG, ids::DISCORD, ids::JAGEX] {
            let descriptor = loaded.iter().find(|d| d.id == id).unwrap();
            let profile = descriptor.os.values().next().unwrap();
            assert!(
                profile.close.before_capture,
                "{id} must quit before capture"
            );
        }
    }

    #[test]
    fn half_a_jagex_session_is_not_captured() {
        // Nothing names the account: what is left of a session would be listed
        // as one more. An account is only added once both halves are there.
        let (loaded, _) = load_embedded();
        let jagex = loaded.iter().find(|d| d.id == ids::JAGEX).unwrap();
        for profile in jagex.os.values() {
            let gate = &profile.state.capture_when;
            assert_eq!(gate.len(), 2);
            assert_eq!(format!("{gate:?}"), format!("{:?}", profile.setup.confirm));
        }
    }
}
