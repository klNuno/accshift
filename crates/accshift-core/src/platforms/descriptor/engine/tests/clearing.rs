//! What adding an account and switching remove from the live state.

use super::*;

/// `path` read by another program that lets nobody delete it: a capture
/// works, a deletion does not.
#[cfg(windows)]
pub(super) fn hold(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .unwrap()
}

/// A session that cannot be deleted must not be taken for the new sign-in, and
/// the user still has it.
#[cfg(windows)]
#[test]
fn a_session_that_cannot_be_deleted_stops_an_added_account() {
    let _config = config_guard();
    let root = scratch("held-setup");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = service(&live);
    seed_live_session(&live, b"account-one");
    service.save_snapshot(&*ctx, "aaaa1111").unwrap();
    config_bridge::touch_account(&*ctx, "gog", "aaaa1111", 1).unwrap();

    let held = hold(&live.join("auth").join("nested").join("token.bin"));
    config_bridge::set_current_account(&*ctx, "gog", "aaaa1111").unwrap();
    let result = service.begin_setup(ctx.clone(), Value::Null);
    drop(held);

    let error = result.expect_err("the sign-in started over the old session");
    assert!(
        error.message.starts_with("Could not remove "),
        "{}",
        error.message
    );
    let listed: Vec<String> = config_bridge::accounts(&*ctx, "gog")
        .into_iter()
        .map(|account| account.account_id)
        .collect();
    assert_eq!(listed, ["aaaa1111"]);
    // Put back whole, it is still the one of its account, which the next switch
    // captures again.
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"account-one");
    assert_eq!(
        files_under(&live),
        ["auth/nested/token.bin", "session.json"]
    );
    assert_eq!(
        config_bridge::current_account(&*ctx, "gog").as_deref(),
        Some("aaaa1111")
    );
    let stored = service
        .snapshot_root(&*ctx, "aaaa1111")
        .unwrap()
        .join("session.json");
    assert_eq!(read_decrypted_bytes(&stored).unwrap(), b"account-one");
    let _ = fs::remove_dir_all(&root);
}

/// Every file below `dir`, in order.
#[cfg(windows)]
fn files_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() {
            let below = files_under(&entry.path());
            found.extend(below.into_iter().map(|path| format!("{name}/{path}")));
        } else {
            found.push(name);
        }
    }
    found.sort();
    found
}

/// The fixture with a cache the captures leave out of its folder.
fn service_ignoring_a_cache(live: &Path) -> DescriptorService {
    let mut json: Value = serde_json::from_str(&fixture(live)).unwrap();
    for os in json["os"].as_object_mut().unwrap().values_mut() {
        os["state"]["directories"][0]["ignoredNames"] = serde_json::json!(["Cache"]);
    }
    DescriptorService::new(
        Descriptor::parse("test", &json.to_string()).unwrap(),
        DescriptorOrigin::Embedded,
    )
}

/// What a link leads to may be outside the folders the platform declares.
#[test]
fn an_add_empties_no_folder_behind_a_link() {
    let _config = config_guard();
    let root = scratch("linked-folder");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = service_ignoring_a_cache(&live);
    seed_live_session(&live, b"account-one");
    config_bridge::set_current_account(&*ctx, "gog", "aaaa1111").unwrap();
    let (auth, elsewhere) = (live.join("auth"), root.join("elsewhere"));
    fs::rename(&auth, &elsewhere).unwrap();
    crate::test_fs::link_folder(&auth, &elsewhere);

    service.begin_setup(ctx.clone(), Value::Null).unwrap();
    assert!(!auth.exists(), "the session is still in place");
    assert!(elsewhere.join("nested").join("token.bin").is_file());
    let _ = fs::remove_dir_all(&root);
}

/// A cache a program still holds is not a session, and the last deletion must
/// not stop on it before the session is gone.
#[cfg(windows)]
#[test]
fn a_held_file_the_captures_leave_out_stops_no_add() {
    let _config = config_guard();
    let root = scratch("held-cache");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = service_ignoring_a_cache(&live);
    seed_live_session(&live, b"account-one");
    let auth = live.join("auth");
    let cached = auth.join("Cache").join("data_0");
    fs::create_dir_all(cached.parent().unwrap()).unwrap();
    fs::write(&cached, b"pictures").unwrap();
    config_bridge::set_current_account(&*ctx, "gog", "aaaa1111").unwrap();

    let held = hold(&cached);
    let result = service.begin_setup(ctx.clone(), Value::Null);
    drop(held);

    result.unwrap();
    assert!(!auth.join("nested").exists(), "part of the session is left");
    let _ = fs::remove_dir_all(&root);
}

/// Such a folder goes piece by piece, around its caches.
#[cfg(windows)]
#[test]
fn a_held_piece_of_a_folder_with_caches_puts_the_others_back() {
    let _config = config_guard();
    let root = scratch("held-piece");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = service_ignoring_a_cache(&live);
    seed_live_session(&live, b"account-one");
    for file in ["Cache/data_0", "other/Cache/data_1", "other/token.bin"] {
        let path = live.join("auth").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"account-one").unwrap();
    }
    let whole = files_under(&live);
    assert_eq!(whole.len(), 5);
    config_bridge::set_current_account(&*ctx, "gog", "aaaa1111").unwrap();

    for file in ["auth/nested/token.bin", "auth/other/token.bin"] {
        let held = hold(&live.join(file));
        let result = service.begin_setup(ctx.clone(), Value::Null);
        drop(held);
        result.unwrap_err();
        assert_eq!(files_under(&live), whole, "{file} held");
    }
    service.begin_setup(ctx.clone(), Value::Null).unwrap();
    assert_eq!(files_under(&live), Vec::<String>::new());
}

/// The log platform, with every file cleared by an add.
fn clearing_log_service(live: &Path) -> DescriptorService {
    let mut json: Value = serde_json::from_str(&log_fixture(live)).unwrap();
    for os in json["os"].as_object_mut().unwrap().values_mut() {
        for file in os["state"]["files"].as_array_mut().unwrap() {
            file["clearOnSetup"] = true.into();
        }
    }
    DescriptorService::new(
        Descriptor::parse("test", &json.to_string()).unwrap(),
        DescriptorOrigin::Embedded,
    )
}

/// Writes one of the two files its settings may be.
fn write_settings(live: &Path, folder: &str) -> PathBuf {
    let path = live.join("Config").join(folder).join("settings.ini");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, folder).unwrap();
    path
}

// Regression: the list was read again once its first file was gone, and the
// next one, which no capture holds, was deleted too.
#[test]
fn an_add_leaves_the_next_file_of_a_list() {
    let _config = config_guard();
    let root = scratch("next-of-a-list");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = clearing_log_service(&live);
    let captured = write_settings(&live, "Windows");
    let next = write_settings(&live, "WindowsEditor");
    fs::write(live.join("user.dat"), b"account-one").unwrap();

    begin(&service, &ctx).unwrap();
    assert!(!live.join("user.dat").exists());
    assert!(!captured.exists());
    assert_eq!(fs::read(&next).unwrap(), b"WindowsEditor");
    let _ = fs::remove_dir_all(&root);
}

/// The first account signed in and named by the log, the second captured.
/// `add` clears the session, then the launcher writes its own signed out one.
fn switch_after_an_add(tag: &str, add: impl FnOnce(&DescriptorService, &TempCtx, &Path)) {
    let _config = config_guard();
    let root = scratch(tag);
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = clearing_log_service(&live);
    let user = live.join("user.dat");
    write_settings(&live, "Windows");
    fs::write(&user, b"account-two").unwrap();
    service.save_snapshot(&ctx, UUID_TWO).unwrap();
    fs::write(&user, b"account-one").unwrap();
    write_log(&live, UUID_ONE, Duration::ZERO);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(UUID_ONE));

    add(&service, &ctx, &live);
    // One that failed left the session in place.
    if !user.exists() {
        fs::write(&user, b"signed-out!").unwrap();
        append_log(&live, "UbisoftConnect.cpp - launcher starting");
        assert_eq!(service.current_account_id(&ctx), None);
    }

    service.switch(&ctx, UUID_TWO).unwrap();
    let stored = service.snapshot_root(&ctx, UUID_ONE).unwrap();
    assert_eq!(
        read_decrypted_bytes(&stored.join("user.dat")).unwrap(),
        b"account-one"
    );
    assert_eq!(fs::read(&user).unwrap(), b"account-two");
    let _ = fs::remove_dir_all(&root);
}

// Regression: the log went on naming the account, and the next switch stored
// the signed out session over its good capture.
#[test]
fn an_add_nobody_finished_replaces_no_good_capture() {
    switch_after_an_add("log-abandoned-add", |service, ctx, live| {
        begin(service, ctx).unwrap();
        assert!(!live.join("user.dat").exists());
    });
}

#[cfg(windows)]
#[test]
fn an_add_that_failed_replaces_no_good_capture() {
    switch_after_an_add("log-failed-add", |service, ctx, live| {
        let held = hold(&live.join("Config").join("Windows").join("settings.ini"));
        let added = begin(service, ctx);
        drop(held);
        assert!(added.is_err());
        assert!(service.jobs.is_empty());
        assert_eq!(fs::read(live.join("user.dat")).unwrap(), b"account-one");
        assert_eq!(service.current_account_id(ctx).as_deref(), Some(UUID_ONE));
    });
}

#[test]
fn an_add_that_cannot_record_who_is_in_clears_nothing_and_leaves_no_job() {
    let _config = config_guard();
    let root = scratch("unrecorded-add");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    seed_live_session(&live, b"account-one");
    let config = crate::storage::portable_config_path(&ctx).unwrap();
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, b"{ half a file").unwrap();

    assert!(begin(&service, &ctx).is_err());
    assert!(service.jobs.is_empty(), "a pending add was left behind");
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"account-one");
    let _ = fs::remove_dir_all(&root);
}

/// The fixture with one cache that is a file and one that is a folder.
fn service_with_caches(live: &Path) -> DescriptorService {
    let base = live.display().to_string().replace('\\', "/");
    let mut json: Value = serde_json::from_str(&fixture(live)).unwrap();
    for os in json["os"].as_object_mut().unwrap().values_mut() {
        os["state"]["caches"] =
            serde_json::json!([format!("{base}/avatar.cache"), format!("{base}/webcache"),]);
    }
    DescriptorService::new(
        Descriptor::parse("test", &json.to_string()).unwrap(),
        DescriptorOrigin::Embedded,
    )
}

fn seed_caches(live: &Path) {
    fs::create_dir_all(live.join("webcache")).unwrap();
    fs::write(live.join("webcache").join("page.bin"), b"cached").unwrap();
    fs::write(live.join("avatar.cache"), b"cached").unwrap();
}

#[test]
fn a_cache_that_is_a_file_goes_like_one_that_is_a_folder() {
    let _config = config_guard();
    let root = scratch("file-cache");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = service_with_caches(&live);
    seed_live_session(&live, b"account-one");
    service.save_snapshot(&*ctx, "aaaa1111").unwrap();
    config_bridge::touch_account(&*ctx, "gog", "aaaa1111", 1).unwrap();

    seed_caches(&live);
    let start = service.generation().unwrap();
    service
        .switch_steps(&*ctx, "aaaa1111", Capture::Latest, &start, &mut false)
        .unwrap();
    let left = |name: &str| live.join(name).exists();
    assert!(!left("webcache"));
    assert!(!left("avatar.cache"), "the switch left the cache file");

    seed_caches(&live);
    begin(&service, &*ctx).unwrap();
    assert!(!left("webcache"));
    assert!(!left("avatar.cache"), "adding left the cache file");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_plans_say_whether_a_cache_is_a_file_or_a_folder() {
    let _config = config_guard();
    let root = scratch("file-cache-plan");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service_with_caches(&live);
    seed_live_session(&live, b"account-one");
    seed_caches(&live);

    let mut setup = DryRunPlan::new("gog", "setup", "sample");
    service.plan_setup_clear(&ctx, &mut setup);
    let switch = service.plan_switch(&ctx, "aaaa1111").unwrap();
    for plan in [setup, switch] {
        for (name, kind) in [
            ("avatar.cache", PlanTargetKind::File),
            ("webcache", PlanTargetKind::Directory),
        ] {
            let step = plan
                .steps
                .iter()
                .find(|step| step.target.ends_with(name))
                .unwrap();
            assert_eq!(step.kind, kind, "{} of {name}", plan.operation);
            assert_ne!(step.note, "not present", "{} of {name}", plan.operation);
        }
    }
    let _ = fs::remove_dir_all(&root);
}
