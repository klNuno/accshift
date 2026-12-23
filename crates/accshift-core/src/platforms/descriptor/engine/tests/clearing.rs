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

/// A session that cannot be deleted must not be taken for the new sign-in.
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
    // What is left is part of a session: the next switch must not capture it
    // over the whole one.
    assert_eq!(
        config_bridge::current_account(&*ctx, "gog").as_deref(),
        Some("")
    );
    let stored = service
        .snapshot_root(&*ctx, "aaaa1111")
        .unwrap()
        .join("session.json");
    assert_eq!(read_decrypted_bytes(&stored).unwrap(), b"account-one");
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
    service.switch_steps(&*ctx, "aaaa1111", &mut false).unwrap();
    let left = |name: &str| live.join(name).exists();
    assert!(!left("webcache"));
    assert!(!left("avatar.cache"), "the switch left the cache file");

    seed_caches(&live);
    service.begin_steps(&*ctx, &mut false).unwrap();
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
