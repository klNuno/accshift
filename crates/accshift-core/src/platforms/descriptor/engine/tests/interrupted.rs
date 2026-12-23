//! A restore the machine stopped halfway is undone before anything else runs.
#![cfg(windows)]

use super::captures::hold;
use super::*;

/// The launcher names its account in the registry, next to a session file and
/// a session folder: three steps that a power cut can split.
fn service(live_root: &Path) -> DescriptorService {
    let json = fixture(live_root)
        .replace(
            r#""source": { "kind": "synthetic" }"#,
            r#""source": { "kind": "registry", "root": "HKCU", "key": "Software\\AccshiftTest", "value": "userId" }"#,
        )
        .replace(r#""current": "config""#, r#""current": "identity""#)
        .replace(
            r#""roots": { "files": ["#,
            r#""roots": { "registry": [{ "root": "HKCU", "key": "Software\\AccshiftTest" }], "files": ["#,
        )
        .replace(
            r#""state": {"#,
            r#""state": {
                "registryValues": [
                  { "root": "HKCU", "key": "Software\\AccshiftTest", "value": "userId", "snapshot": "registry_user_id.txt" }
                ],"#,
        );
    DescriptorService::new(
        Descriptor::parse("test", &json).unwrap(),
        DescriptorOrigin::Embedded,
    )
}

fn sign_in(live: &Path, id: &str) {
    seed_live_session(live, id.as_bytes());
    reg::fake::set(RegistryHive::CurrentUser, TEST_KEY, "userId", id);
}

/// The account each of the three live items belongs to.
fn live_owners(live: &Path) -> [String; 3] {
    let text = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
    [
        text(live.join("session.json")),
        reg::read(RegistryHive::CurrentUser, TEST_KEY, "userId").unwrap_or_default(),
        text(live.join("auth").join("nested").join("token.bin")),
    ]
}

fn leftovers(live: &Path) -> Vec<String> {
    fs::read_dir(live)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".accshift-restore-"))
        .collect()
}

/// `aaaa` signed in, `bbbb` captured, and a switch to it cut at `step`.
fn cut(root: &Path, step: usize) -> (DescriptorService, TempCtx, PathBuf) {
    let live = root.join("live");
    let ctx = TempCtx {
        root: root.to_path_buf(),
    };
    let service = service(&live);
    sign_in(&live, "bbbb");
    service.save_snapshot(&ctx, "bbbb").unwrap();
    sign_in(&live, "aaaa");
    *service.probes.power_cut_at.lock().unwrap() = Some(step);
    let dead = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        service.switch(&ctx, "bbbb")
    }));
    assert!(dead.is_err(), "the power was not cut at step {step}");
    *service.probes.power_cut_at.lock().unwrap() = None;
    (service, ctx, live)
}

#[test]
fn the_next_switch_undoes_a_restore_cut_halfway_before_it_captures() {
    let _config = config_guard();
    // The last one is after the third step, before the copies are deleted.
    for step in 0..4 {
        let _registry = reg::fake::install();
        let root = scratch("cut-switch");
        let (service, ctx, live) = cut(&root, step);

        service.switch(&ctx, "bbbb").unwrap();
        assert_eq!(live_owners(&live), ["bbbb", "bbbb", "bbbb"], "step {step}");
        assert_eq!(leftovers(&live), Vec::<String>::new(), "step {step}");
        service.switch(&ctx, "aaaa").unwrap();
        assert_eq!(
            live_owners(&live),
            ["aaaa", "aaaa", "aaaa"],
            "two accounts were captured as one, cut at step {step}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn the_startup_pass_puts_the_outgoing_session_back() {
    let _config = config_guard();
    for (step, owner) in [(0, "aaaa"), (1, "aaaa"), (2, "aaaa"), (3, "bbbb")] {
        let _registry = reg::fake::install();
        let root = scratch("cut-startup");
        let (service, ctx, live) = cut(&root, step);

        service.settle_at_startup(&ctx).unwrap();
        assert_eq!(live_owners(&live), [owner; 3], "step {step}");
        assert_eq!(leftovers(&live), Vec::<String>::new(), "step {step}");
        let journals = crate::storage::restore_journals_dir(&ctx).unwrap();
        assert_eq!(fs::read_dir(journals).unwrap().count(), 0, "step {step}");
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_copy_no_journal_accounts_for_is_never_deleted() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-orphan");
    let (service, ctx, live) = cut(&root, 1);
    fs::remove_dir_all(crate::storage::restore_journals_dir(&ctx).unwrap()).unwrap();

    service.settle_at_startup(&ctx).unwrap();
    service.restore_snapshot(&ctx, "bbbb").unwrap();
    let copy = live.join("session.json.accshift-restore-old");
    assert_eq!(fs::read_to_string(copy).unwrap(), "aaaa");
    assert_eq!(live_owners(&live), ["bbbb", "bbbb", "bbbb"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_undo_that_fails_is_tried_again() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-retry");
    let (service, ctx, live) = cut(&root, 2);

    let held = hold(&live.join("session.json.accshift-restore-old"));
    let error = service.switch(&ctx, "bbbb").unwrap_err();
    assert!(error.contains("interrupted switch"), "{error}");
    drop(held);
    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_capture_cut_between_its_two_renames_comes_back_at_startup() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-capture");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    sign_in(&live, "aaaa");
    service.save_snapshot(&ctx, "aaaa").unwrap();
    let folder = service.snapshot_root(&ctx, "aaaa").unwrap();
    fs::rename(&folder, folder.with_file_name("aaaa.accshift-capture-old")).unwrap();

    service.settle_at_startup(&ctx).unwrap();
    assert!(service.has_snapshot(&ctx, "aaaa"));
    let _ = fs::remove_dir_all(&root);
}
