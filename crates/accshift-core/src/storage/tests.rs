use super::*;

#[test]
fn fnv1a64_empty_returns_offset_basis() {
    assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
}

#[test]
fn fnv1a64_deterministic() {
    let a = fnv1a64(b"hello");
    let b = fnv1a64(b"hello");
    assert_eq!(a, b);
}

#[test]
fn fnv1a64_different_inputs() {
    assert_ne!(fnv1a64(b"hello"), fnv1a64(b"world"));
}

#[test]
fn fnv1a64_order_matters() {
    assert_ne!(fnv1a64(b"ab"), fnv1a64(b"ba"));
}

#[test]
fn fnv1a64_known_vector() {
    // FNV-1a 64-bit hash of "a" is a known value
    assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
}

fn unique_test_root(tag: &str) -> crate::test_fs::TempDir {
    crate::test_fs::TempDir::new(format!("accshift-storage-test-{tag}"))
}

#[test]
fn write_bytes_atomic_round_trip() {
    let root = unique_test_root("write-round-trip");
    let path = root.join("data.json");

    write_bytes_atomic(&path, b"hello").unwrap();

    assert_eq!(fs::read(&path).unwrap(), b"hello");
}

#[test]
fn finalize_copy_over_ignores_bak_removal_failure() {
    // Regression test: once the copy onto `path` has succeeded, the
    // write is already durable. A leftover `.bak` that fails to
    // delete (here forced by making it a directory, so remove_file
    // errors with something other than NotFound) must not turn that
    // success into a reported failure.
    let root = unique_test_root("finalize-bak-failure");
    let path = root.join("data.json");
    let tmp_path = root.join("data.json.tmp");
    let bak_path = root.join("data.bak");

    fs::write(&path, b"old content").unwrap();
    fs::write(&tmp_path, b"new content").unwrap();
    fs::create_dir_all(&bak_path).unwrap();

    let result = finalize_copy_over(&tmp_path, &path, &bak_path);

    assert!(
        result.is_ok(),
        "a failed .bak cleanup must not fail an already-durable write: {result:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"new content");
}

#[test]
fn a_successful_write_drops_a_stale_bak() {
    let root = unique_test_root("stale-bak");
    let path = root.join("store.json");
    fs::write(root.join("store.bak"), b"\"old\"").unwrap();

    write_json_atomic(&path, &"new").unwrap();
    fs::write(&path, b"{ truncated").unwrap();

    assert!(!root.join("store.bak").exists());
    assert!(
        read_json_if_exists::<String>(&path).is_err(),
        "with the stale .bak gone, a corrupt primary must surface, not roll back"
    );
}

#[test]
fn a_launcher_file_write_leaves_the_users_own_bak_alone() {
    let root = unique_test_root("foreign-bak");
    for name in ["loginusers.vdf", "registry.vdf", "Battle.net.config"] {
        let path = root.join(name);
        let theirs = path.with_extension("bak");
        fs::write(&path, b"old").unwrap();
        fs::write(&theirs, b"hand copy").unwrap();

        write_bytes_atomic(&path, b"new").unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read(&theirs).unwrap(), b"hand copy", "{name}");
    }
    assert_eq!(
        backup_path(&root.join("loginusers.vdf")),
        root.join("loginusers.vdf.accshift-bak")
    );
    assert_eq!(
        backup_path(&root.join("store.json")),
        root.join("store.bak")
    );
}

#[test]
fn a_corrupt_primary_is_served_from_bak_without_touching_it() {
    let root = unique_test_root("bak-recovery");
    let path = root.join("store.json");
    fs::write(&path, b"{ truncated").unwrap();
    fs::write(root.join("store.bak"), b"\"saved\"").unwrap();

    let value = read_json_if_exists::<String>(&path).unwrap();

    assert_eq!(value.as_deref(), Some("saved"));
    assert_eq!(fs::read(&path).unwrap(), b"{ truncated");
}

#[test]
fn an_unreadable_primary_does_not_fall_back_to_bak() {
    let root = unique_test_root("bak-io-error");
    let path = root.join("store.json");
    // A directory in place of the file: reading it fails with an IO error
    // that is not NotFound, like a sharing violation would.
    fs::create_dir_all(&path).unwrap();
    fs::write(root.join("store.bak"), b"\"older\"").unwrap();

    assert!(read_json_if_exists::<String>(&path).is_err());
}

#[test]
fn migrate_file_if_missing_moves_content_and_removes_source() {
    let root = unique_test_root("migrate-file");
    let from = root.join("legacy.json");
    let to = root.join("new").join("current.json");
    fs::write(&from, b"legacy data").unwrap();

    migrate_file_if_missing(&from, &to).unwrap();

    assert!(!from.exists(), "legacy file should be gone after migration");
    assert_eq!(fs::read(&to).unwrap(), b"legacy data");
}

#[test]
fn migrate_dir_if_missing_moves_tree_and_removes_source() {
    let root = unique_test_root("migrate-dir");
    let from = root.join("legacy");
    let to = root.join("new").join("current");
    fs::create_dir_all(&from).unwrap();
    fs::write(from.join("theme.json"), b"theme data").unwrap();

    migrate_dir_if_missing(&from, &to).unwrap();

    assert!(!from.exists(), "legacy dir should be gone after migration");
    assert_eq!(fs::read(to.join("theme.json")).unwrap(), b"theme data");
}

/// Over a folder a test keeps, or its own.
struct TestCtx<R = PathBuf> {
    root: R,
}

impl<R: AsRef<Path> + Send + Sync> AppContext for TestCtx<R> {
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

#[test]
fn backup_and_migrate_file_does_not_cache_a_failed_migration() {
    // Regression test for the migration_checked/mark_migration_checked
    // split: a migration that fails must not be recorded as done, or a
    // transient failure would permanently strand the legacy file with
    // no retry and no error on every later call.
    let root = unique_test_root("migration-checked-failure");
    let ctx = TestCtx { root: root.clone() };

    let from = root.join("legacy.json");
    fs::write(&from, b"legacy data").unwrap();

    // `to`'s parent is a plain file, so creating it as a directory
    // during migration is guaranteed to fail on every platform.
    let blocker = root.join("blocker");
    fs::write(&blocker, b"not a directory").unwrap();
    let to = blocker.join("current.json");

    let first = backup_and_migrate_file(&ctx, &from, &to);
    assert!(
        first.is_err(),
        "migration should fail when the target parent can't be created"
    );
    assert!(from.exists(), "source must survive a failed migration");

    let second = backup_and_migrate_file(&ctx, &from, &to);
    assert!(
        second.is_err(),
        "a failed migration must not be cached as done: retrying must still surface the error, not silently succeed"
    );
}

#[test]
fn purge_migrated_snapshot_backups_removes_only_migrated_session_copies() {
    let root = unique_test_root("purge-snapshot-backups");
    let ctx = TestCtx { root: root.clone() };
    let local = app_local_data_root(&ctx).unwrap();
    let backups = local.join("backups").join("pre-migration");
    for name in [
        "Roaming_com.accshift.desktop_riot-profiles",
        "local_platforms_epic_snapshots",
        "local_platforms_gog_snapshots",
    ] {
        fs::create_dir_all(backups.join(name)).unwrap();
        fs::write(backups.join(name).join("cookie"), b"plaintext").unwrap();
    }
    fs::write(backups.join("x_state_config.json"), b"{}").unwrap();
    for platform in ["riot", "epic"] {
        fs::create_dir_all(local.join("platforms").join(platform).join("snapshots")).unwrap();
    }

    let mut failures = Vec::new();
    let removed =
        purge_migrated_snapshot_backups(&ctx, &mut |m, d| failures.push(format!("{m} {d}")));

    assert_eq!((removed, failures.len()), (2, 0));
    assert!(!backups
        .join("Roaming_com.accshift.desktop_riot-profiles")
        .exists());
    assert!(!backups.join("local_platforms_epic_snapshots").exists());
    assert!(
        backups.join("local_platforms_gog_snapshots").exists(),
        "a platform whose live snapshots do not exist yet keeps its backup"
    );
    assert!(backups.join("x_state_config.json").exists());
}

#[test]
fn one_corrupt_store_is_set_aside_and_the_others_still_load() {
    // Regression: one unparsable store file failed the whole snapshot, and
    // with it the boot, on every launch.
    let root = unique_test_root("corrupt-store-boot");
    let ctx = TestCtx { root: root.clone() };
    let settings = client_store_path(&ctx, STORE_SETTINGS).unwrap();
    let folders = client_store_path(&ctx, STORE_FOLDERS).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, b"{\"theme\":\"dark\"}").unwrap();
    fs::write(&folders, b"{ not json").unwrap();

    let (snapshot, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();

    assert_eq!(snapshot.stores[STORE_SETTINGS]["theme"], "dark");
    assert!(snapshot.stores[STORE_FOLDERS].is_null());
    assert_eq!(recovered, [STORE_FOLDERS]);
    assert!(
        !folders.exists(),
        "the bad file must not fail the next boot"
    );
    assert_eq!(
        fs::read(folders.with_extension("corrupt")).unwrap(),
        b"{ not json",
        "the user's bytes are kept for a manual repair"
    );

    // The next boot is clean.
    let (_, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();
    assert!(recovered.is_empty());
}

#[test]
fn a_reset_settings_store_keeps_its_pin_lock() {
    // Regression: a settings file that no longer parses was moved aside and
    // loaded empty, so the boot turned the PIN lock off without the PIN.
    use crate::pin::{read_pin_lock, PinLock, PinSession};
    let root = unique_test_root("corrupt-settings-pin");
    let ctx = TestCtx { root: root.clone() };
    let settings = client_store_path(&ctx, STORE_SETTINGS).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let hash = format!("{}:{}", "ab".repeat(16), "cd".repeat(32));
    let damaged = format!(r#"{{"pinEnabled":true,"pinHash":"{hash}","themeId":"da"#);
    fs::write(&settings, &damaged).unwrap();

    let (snapshot, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();

    assert_eq!(recovered, [STORE_SETTINGS]);
    assert_eq!(
        snapshot.stores[STORE_SETTINGS],
        serde_json::json!({ "pinEnabled": true, "pinHash": hash })
    );
    assert_eq!(
        fs::read(settings.with_extension("corrupt")).unwrap(),
        damaged.as_bytes()
    );
    assert_eq!(read_pin_lock(&ctx), PinLock::On(hash.clone()));
    assert!(PinSession::new().ensure_unlocked(&ctx).is_err());

    // The next boot is clean and still locked.
    let (_, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();
    assert!(recovered.is_empty());
    assert_eq!(read_pin_lock(&ctx), PinLock::On(hash));
}

#[test]
fn a_pin_lock_that_cannot_be_written_back_fails_the_boot() {
    // Regression: the damaged file was moved aside before its PIN was written
    // back. When that write failed, no settings file was left, the boot
    // succeeded and the backend read the lock as off.
    use crate::pin::{read_pin_lock, PinLock, PinSession};
    let root = unique_test_root("corrupt-settings-pin-write-fails");
    let ctx = TestCtx { root: root.clone() };
    let settings = client_store_path(&ctx, STORE_SETTINGS).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let hash = format!("{}:{}", "ab".repeat(16), "cd".repeat(32));
    let damaged = format!(r#"{{"pinEnabled":true,"pinHash":"{hash}","themeId":"da"#);
    fs::write(&settings, &damaged).unwrap();
    // The write cannot stage its temp file, so it fails.
    let blocker = block_temp_file(&settings);

    let error = load_client_storage_snapshot_reporting(&ctx).unwrap_err();

    assert!(error.contains("PIN lock"), "{error}");
    assert_eq!(fs::read(&settings).unwrap(), damaged.as_bytes());
    assert!(matches!(read_pin_lock(&ctx), PinLock::Unreadable(_)));
    assert!(PinSession::new().ensure_unlocked(&ctx).is_err());

    // Once the write goes through, the boot resets the file and stays locked.
    drop(blocker);
    let (_, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();
    assert_eq!(recovered, [STORE_SETTINGS]);
    assert_eq!(read_pin_lock(&ctx), PinLock::On(hash));
}

#[test]
fn a_reset_settings_store_without_a_pin_loads_empty() {
    let root = unique_test_root("corrupt-settings-no-pin");
    let ctx = TestCtx { root: root.clone() };
    let settings = client_store_path(&ctx, STORE_SETTINGS).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        br#"{"pinEnabled":false,"pinHash":"","themeId":"da"#,
    )
    .unwrap();

    let (snapshot, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();

    assert_eq!(recovered, [STORE_SETTINGS]);
    assert!(snapshot.stores[STORE_SETTINGS].is_null());
    assert!(!settings.exists());
}

#[test]
fn a_corrupt_store_with_a_valid_bak_is_served_not_reset() {
    let root = unique_test_root("corrupt-store-bak");
    let ctx = TestCtx { root: root.clone() };
    let folders = client_store_path(&ctx, STORE_FOLDERS).unwrap();
    fs::create_dir_all(folders.parent().unwrap()).unwrap();
    fs::write(&folders, b"{ not json").unwrap();
    fs::write(folders.with_extension("bak"), b"{\"saved\":true}").unwrap();

    let (snapshot, recovered) = load_client_storage_snapshot_reporting(&ctx).unwrap();

    assert_eq!(snapshot.stores[STORE_FOLDERS]["saved"], true);
    assert!(recovered.is_empty());
    assert!(folders.exists(), "a read never moves a recoverable store");
}

#[test]
fn a_debug_build_leaves_the_release_build_data_in_place() {
    // Regression: a debug build resolved its stores under `dev/` and moved
    // the files it found at the un-scoped root, which belong to an installed
    // release build, into it. The release build then booted as a fresh install.
    // A release test build has no `dev/` scope, so there is nothing to keep
    // apart from.
    if !cfg!(debug_assertions) {
        return;
    }
    let root = unique_test_root("debug-keeps-release-data");
    let ctx = TestCtx { root: root.clone() };
    let release_files = [
        root.join("user").join("settings.json"),
        root.join("state").join("portable-config.json"),
        root.join("state").join("local-config.json"),
        root.join("config.json"),
        root.join("steam").join("profiles.json"),
        root.join("platforms").join("roblox").join("accounts.json"),
        root.join("themes").join("mine.json"),
        root.join("riot-profiles").join("snapshot.bin"),
        root.join("platforms")
            .join("riot")
            .join("snapshots")
            .join("snapshot.bin"),
    ];
    for file in &release_files {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, b"release data").unwrap();
    }

    let snapshot = load_client_storage_snapshot(&ctx).unwrap();
    portable_config_path(&ctx).unwrap();
    local_config_path(&ctx).unwrap();
    roblox_accounts_path(&ctx).unwrap();
    let themes = themes_dir(&ctx).unwrap();
    let riot = platform_snapshots_dir(&ctx, "riot").unwrap();
    let legacy = legacy_config_path(&ctx).unwrap();

    for file in &release_files {
        assert_eq!(
            fs::read(file).unwrap(),
            b"release data",
            "{} must stay where the release build reads it",
            file.display()
        );
    }
    let dev = root.join(DEV_SCOPE_DIR);
    for path in [&themes, &riot, &legacy] {
        assert!(path.starts_with(&dev), "{} is outside dev/", path.display());
    }
    assert!(snapshot.stores[STORE_SETTINGS].is_null());
    assert!(!themes.exists() && !riot.exists());
}

#[test]
fn a_moved_cache_store_migrates_inside_its_own_scope() {
    let root = unique_test_root("cache-store-layout-move");
    let ctx = TestCtx { root: root.clone() };
    let old = app_cache_root(&ctx)
        .unwrap()
        .join("steam")
        .join("profiles.json");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, b"{\"a\":1}").unwrap();

    let current = client_store_path(&ctx, STORE_STEAM_PROFILE_CACHE).unwrap();

    assert_eq!(fs::read(&current).unwrap(), b"{\"a\":1}");
    assert!(!old.exists());
}

/// The two config files of a manifest.
fn config_fingerprints(ctx: &TestCtx<crate::test_fs::TempDir>) -> [String; 2] {
    let stores = build_storage_manifest(ctx).unwrap().stores;
    [TARGET_APP_CONFIG_PORTABLE, TARGET_APP_CONFIG_LOCAL].map(|id| stores[id].clone())
}

fn move_window(ctx: &TestCtx<crate::test_fs::TempDir>, x: f64) {
    crate::config::save_window_geometry(ctx, 1000.0 + x, 700.0, Some((x, 60.0)), Some(1.25))
        .unwrap();
}

#[test]
fn a_window_move_is_no_outside_change() {
    // Regression: the next focus read the saved geometry as a change made
    // by another program and reloaded every account.
    let _io = crate::config::config_io_test_mutex()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let ctx = TestCtx {
        root: unique_test_root("window-move"),
    };
    crate::config::update_config(&ctx, |cfg| cfg.steam.path_override = "D:/Steam".into()).unwrap();
    let before = config_fingerprints(&ctx);
    move_window(&ctx, 40.0);
    move_window(&ctx, 90.0);
    let saved = crate::config::load_window(&ctx).position;
    assert_eq!(saved, Some((90.0, 60.0)));
    assert_eq!(config_fingerprints(&ctx), before);
}

#[test]
fn the_first_window_move_is_no_outside_change() {
    // Regression: the save that creates the files, or that puts a file
    // edited by hand in this app's order, read as another program's.
    let _io = crate::config::config_io_test_mutex()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let ctx = TestCtx {
        root: unique_test_root("window-move-first"),
    };
    let before = config_fingerprints(&ctx);
    move_window(&ctx, 40.0);
    assert!(portable_config_path(&ctx).unwrap().exists());
    assert_eq!(config_fingerprints(&ctx), before);

    let path = local_config_path(&ctx).unwrap();
    fs::write(
        &path,
        r#"{ "window_x": 1.0, "epic": {}, "steam": { "path_override": "D:/Steam" } }"#,
    )
    .unwrap();
    let edited = config_fingerprints(&ctx);
    assert_ne!(edited, before);
    move_window(&ctx, 90.0);
    assert_eq!(config_fingerprints(&ctx), edited);
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn an_outside_change_between_two_window_moves_still_shows() {
    let _io = crate::config::config_io_test_mutex()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let ctx = TestCtx {
        root: unique_test_root("window-move-outside"),
    };
    crate::config::update_config(&ctx, |cfg| cfg.steam.path_override = "D:/Steam".into()).unwrap();
    let before = config_fingerprints(&ctx);
    move_window(&ctx, 40.0);
    // Another program writes a file of the same length.
    let path = local_config_path(&ctx).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("D:/Steam"), "{text}");
    fs::write(&path, text.replace("D:/Steam", "E:/Steam")).unwrap();
    move_window(&ctx, 80.0);
    let after = config_fingerprints(&ctx);
    assert_eq!(after[0], before[0]);
    assert_ne!(after[1], before[1]);

    // A file nobody can parse is a change too.
    fs::write(&path, "{ not json").unwrap();
    assert_ne!(config_fingerprints(&ctx)[1], after[1]);
}

/// A write stopped before its rename leaves the whole new file beside the old.
#[test]
fn only_old_temp_files_of_the_app_are_deleted() {
    let root = unique_test_root("stale-temp");
    let ctx = TestCtx { root: root.clone() };
    let state = app_data_root(&ctx).unwrap().join("state");
    let user = client_store_path(&ctx, STORE_FOLDERS).unwrap();
    let user = user.parent().unwrap();
    let account = platform_snapshots_dir(&ctx, "epic").unwrap().join("4242");
    let write = |path: PathBuf, minutes: u64| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{}").unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        let age = std::time::Duration::from_secs(minutes * 60);
        file.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        path
    };
    let gone = [
        write(state.join(".accshift-4242-0.tmp"), 61),
        write(user.join(".accshift-1-17.tmp"), 9000),
        write(account.join(".accshift-1-18.tmp"), 9000),
        write(account.join("Saved/Config/.accshift-1-19.tmp"), 9000),
    ];
    let kept = [
        write(state.join(".accshift-4242-1.tmp"), 5),
        write(state.join(".accshift-x-1.tmp"), 9000),
        write(state.join(".accshift-4242.tmp"), 9000),
        write(state.join("portable-config.json"), 9000),
        write(user.join("notes.tmp"), 9000),
        write(account.join(".accshift-1-20.tmp"), 5),
        write(account.join("Saved/Config/session.ini"), 9000),
        write(root.join(".accshift-4242-2.tmp"), 9000),
    ];
    assert_eq!(remove_stale_temp_files(&ctx), 4);
    for path in gone {
        assert!(!path.exists(), "{}", path.display());
    }
    for path in kept {
        assert!(path.exists(), "{}", path.display());
    }
}
