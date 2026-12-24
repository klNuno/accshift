//! A restore the machine stopped halfway is undone before anything else runs.
#![cfg(windows)]

use super::captures::hold;
use super::*;

/// The launcher names its account in the registry, next to a session file and
/// a session folder: three steps that a power cut can split.
pub(super) fn service(live_root: &Path) -> DescriptorService {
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

/// Where a restore of one step can be cut: before it, before its account is
/// recorded, before it is marked done, before the copies go.
const CUTS_OF_ONE_STEP: usize = 4;
/// Every step of [`cut`] went through: only copies are left to delete.
const DONE: usize = 5;

pub(super) fn sign_in(live: &Path, id: &str) {
    seed_live_session(live, id.as_bytes());
    reg::fake::set(RegistryHive::CurrentUser, TEST_KEY, "userId", id);
}

/// The account each of the three live items belongs to.
pub(super) fn live_owners(live: &Path) -> [String; 3] {
    let text = |path: PathBuf| fs::read_to_string(path).unwrap_or_default();
    [
        text(live.join("session.json")),
        reg::read(RegistryHive::CurrentUser, TEST_KEY, "userId").unwrap_or_default(),
        text(live.join("auth").join("nested").join("token.bin")),
    ]
}

/// The copies a restore left, at any depth: each sits beside its live item.
pub(super) fn leftovers(live: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(live).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".accshift-restore-") {
            found.push(name);
        } else if entry.path().is_dir() {
            found.extend(leftovers(&entry.path()));
        }
    }
    found
}

/// `aaaa` signed in, `bbbb` captured, and a switch to it cut at `step`.
pub(super) fn cut(root: &Path, step: usize) -> (DescriptorService, TempCtx, PathBuf) {
    let live = root.join("live");
    let ctx = TempCtx {
        root: root.to_path_buf(),
    };
    let service = service(&live);
    sign_in(&live, "bbbb");
    service.save_snapshot(&ctx, "bbbb").unwrap();
    sign_in(&live, "aaaa");
    cut_switch(&service, &ctx, "bbbb", step);
    (service, ctx, live)
}

pub(super) fn cut_switch(
    service: &DescriptorService,
    ctx: &dyn AppContext,
    target: &str,
    step: usize,
) {
    *service.probes.power_cut_at.lock().unwrap() = Some(step);
    let dead =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| service.switch(ctx, target)));
    assert!(dead.is_err(), "the power was not cut at step {step}");
    *service.probes.power_cut_at.lock().unwrap() = None;
}

#[test]
fn the_next_switch_undoes_a_restore_cut_halfway_before_it_captures() {
    let _config = config_guard();
    for step in 0..=DONE {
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

/// The same launcher, whose add clears the three items and goes around a cache.
fn clearing_service(live: &Path) -> DescriptorService {
    let mut descriptor = service(live).descriptor;
    for profile in descriptor.os.values_mut() {
        profile.state.registry_values[0].clear_on_setup = true;
        profile.state.directories[0].ignored_names = vec!["Cache".to_string()];
    }
    DescriptorService::new(descriptor, DescriptorOrigin::Embedded)
}

/// Before each of the three steps of an add, then before it is marked done.
#[test]
fn an_add_cut_halfway_gives_the_session_back_to_the_next_operation() {
    let _config = config_guard();
    for step in 0..=4 {
        let _registry = reg::fake::install();
        let root = scratch("cut-add");
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = clearing_service(&live);
        sign_in(&live, "bbbb");
        service.save_snapshot(&ctx, "bbbb").unwrap();
        sign_in(&live, "aaaa");
        config_bridge::touch_account(&ctx, "gog", "aaaa", 1).unwrap();
        fs::create_dir_all(live.join("auth/Cache")).unwrap();
        fs::write(live.join("auth/Cache/data_0"), "pictures").unwrap();

        *service.probes.power_cut_at.lock().unwrap() = Some(step);
        let add = std::panic::AssertUnwindSafe(|| begin(&service, &ctx).map(drop));
        assert!(std::panic::catch_unwind(add).is_err(), "not cut at {step}");
        *service.probes.power_cut_at.lock().unwrap() = None;
        assert_eq!(service.current_account_id(&ctx), None, "step {step}");
        // What was signed in is told from the capture the add made of it.
        service.delete_snapshot(&ctx, "aaaa");

        service.switch(&ctx, "bbbb").unwrap();
        assert_eq!(live_owners(&live), ["bbbb", "bbbb", "bbbb"], "step {step}");
        assert_eq!(leftovers(&live), Vec::<String>::new(), "step {step}");
        service.switch(&ctx, "aaaa").unwrap();
        assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"], "step {step}");
    }
}

#[test]
fn a_generation_that_has_no_folder_here_does_not_hold_the_undo_back() {
    let _config = config_guard();
    let root = scratch("cut-other-generation");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let mut value: Value = serde_json::from_str(&fixture(&live)).unwrap();
    let first = &mut value["os"]["windows"];
    let mut next = first.clone();
    next["executable"] = serde_json::json!({
        "fileName": "next.exe",
        "candidates": [{ "kind": "path", "template": "${ProgramFiles}/next.exe" }],
    });
    // The first one lived in its install folder, gone with it.
    first["executable"] = serde_json::json!({
        "fileName": "first.exe",
        "candidates": [{ "kind": "path", "template": "${ProgramFiles}/first.exe" }],
    });
    first["roots"]["files"] = serde_json::json!(["${installDir}/data"]);
    first["state"] = serde_json::json!({ "files": [{
        "live": "${installDir}/data/session.json",
        "snapshot": "first.json",
        "snapshotMarker": true,
    }] });
    first["successor"] = next;
    let service = DescriptorService::new(
        Descriptor::parse("test", &value.to_string()).unwrap(),
        DescriptorOrigin::Embedded,
    )
    .with_environment([("ProgramFiles", root.display().to_string())]);
    fs::write(root.join("next.exe"), "binary").unwrap();
    for id in ["aaaa", "bbbb"] {
        seed_live_session(&live, id.as_bytes());
        service.save_snapshot(&ctx, id).unwrap();
        config_bridge::touch_account(&ctx, "gog", id, 1).unwrap();
        config_bridge::set_current_account(&ctx, "gog", id).unwrap();
    }
    cut_switch(&service, &ctx, "aaaa", 1);

    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"bbbb");
    service.switch(&ctx, "aaaa").unwrap();
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"aaaa");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_startup_pass_puts_the_outgoing_session_back() {
    let _config = config_guard();
    for step in 0..=DONE {
        let owner = if step == DONE { "bbbb" } else { "aaaa" };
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

/// Regression: the folder was put back over the new session, piece by piece.
#[test]
fn a_session_signed_in_to_after_an_add_was_cut_stays_whole() {
    let _config = config_guard();
    for step in 0..=3 {
        let _registry = reg::fake::install();
        let root = scratch("cut-add-used");
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = clearing_service(&live);
        sign_in(&live, "aaaa");
        config_bridge::touch_account(&ctx, "gog", "aaaa", 1).unwrap();
        fs::create_dir_all(live.join("auth/Cache")).unwrap();
        fs::write(live.join("auth/Cache/data_0"), "pictures").unwrap();

        *service.probes.power_cut_at.lock().unwrap() = Some(step);
        let add = std::panic::AssertUnwindSafe(|| begin(&service, &ctx).map(drop));
        assert!(std::panic::catch_unwind(add).is_err(), "not cut at {step}");
        *service.probes.power_cut_at.lock().unwrap() = None;
        sign_in(&live, "cccccc");

        service.undo_interrupted_restore(&ctx).unwrap();
        assert_eq!(live_owners(&live), ["cccccc"; 3], "step {step}");
        assert_eq!(leftovers(&live), Vec::<String>::new(), "step {step}");
    }
}

// Regression: the launcher was started again on a mix of two accounts.
#[test]
fn a_launcher_is_not_started_again_on_a_half_undone_session() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("undo-no-launch");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    sign_in(&live, "bbbb");
    service.save_snapshot(&ctx, "bbbb").unwrap();
    sign_in(&live, "aaaa");

    // The folder cannot go, and the file before it cannot come back.
    let held: Arc<Mutex<Vec<fs::File>>> = Arc::default();
    let (holding, folder) = (held.clone(), live.clone());
    *service.probes.at_restore_step.lock().unwrap() = Some(Box::new(move |step| {
        if step == 2 {
            holding.lock().unwrap().extend([
                hold(&folder.join("session.json.accshift-restore-old")),
                hold(&folder.join("auth").join("nested").join("token.bin")),
            ]);
        }
    }));
    let error = service.switch(&ctx, "bbbb").unwrap_err();
    *service.probes.at_restore_step.lock().unwrap() = None;
    assert!(error.contains("could not undo"), "{error}");
    assert_eq!(launches(&service), 0);

    // Nor by the next one, which cannot finish the undo either.
    service.switch(&ctx, "bbbb").unwrap_err();
    assert_eq!(launches(&service), 0);

    held.lock().unwrap().clear();
    service.switch(&ctx, "bbbb").unwrap();
    assert_eq!(live_owners(&live), ["bbbb", "bbbb", "bbbb"]);
    assert_eq!(launches(&service), 1);
    service.switch(&ctx, "aaaa").unwrap();
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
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

// Regression: the launcher's log named the account signed in to after the
// cut, so its good capture was replaced by the outgoing session.
#[test]
fn an_undone_switch_is_not_captured_as_the_account_the_log_names() {
    let _config = config_guard();
    for step in 0..CUTS_OF_ONE_STEP {
        let root = scratch("cut-log");
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = log_service(&live);
        for (id, session) in [(UUID_TWO, "two"), (UUID_ONE, "one")] {
            write_log(&live, id, Duration::ZERO);
            fs::write(live.join("user.dat"), session).unwrap();
            service.save_snapshot(&ctx, id).unwrap();
            config_bridge::touch_account(&ctx, "ubisoft", id, 1).unwrap();
        }
        cut_switch(&service, &ctx, UUID_TWO, step);
        append_log(
            &live,
            &format!("[00:01] AccountStartupUser.cpp - User: {UUID_TWO} logged in"),
        );

        service.settle_at_startup(&ctx).unwrap();
        service.capture_current_account(&ctx).unwrap();
        for (id, session) in [(UUID_ONE, "one"), (UUID_TWO, "two")] {
            let stored = service.snapshot_root(&ctx, id).unwrap().join("user.dat");
            assert_eq!(
                String::from_utf8(read_decrypted_bytes(&stored).unwrap()).unwrap(),
                session,
                "cut at step {step}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_session_nobody_could_name_is_not_captured_as_the_one_the_log_names() {
    let _config = config_guard();
    let root = scratch("cut-unnamed");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = log_service(&live);
    write_log(&live, UUID_TWO, Duration::ZERO);
    fs::write(live.join("user.dat"), "two").unwrap();
    service.save_snapshot(&ctx, UUID_TWO).unwrap();
    let log = live.join("logs").join("launcher_log.txt");
    fs::write(&log, "UbisoftConnect.cpp - launcher starting\n").unwrap();
    fs::write(live.join("user.dat"), "unnamed").unwrap();
    cut_switch(&service, &ctx, UUID_TWO, 1);
    let signed_in = format!("[00:01] AccountStartupUser.cpp - User: {UUID_TWO} logged in");
    append_log(&live, &signed_in);

    service.settle_at_startup(&ctx).unwrap();
    service.capture_current_account(&ctx).unwrap();
    let stored = service.snapshot_root(&ctx, UUID_TWO).unwrap();
    assert_eq!(
        read_decrypted_bytes(&stored.join("user.dat")).unwrap(),
        b"two"
    );
    append_log(&live, &signed_in);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(UUID_TWO));
    let _ = fs::remove_dir_all(&root);
}

/// A platform tracked through the config, cut while switching from the first
/// account to the second.
fn marker_after_a_cut(
    platform: &str,
    service: &DescriptorService,
    ctx: &TempCtx,
    [outgoing, incoming]: [&str; 2],
    step: usize,
) -> Option<String> {
    for id in [outgoing, incoming] {
        config_bridge::touch_account(ctx, platform, id, 1).unwrap();
    }
    config_bridge::set_current_account(ctx, platform, outgoing).unwrap();
    cut_switch(service, ctx, incoming, step);
    service.settle_at_startup(ctx).unwrap();
    config_bridge::current_account(ctx, platform)
}

#[test]
fn a_cut_switch_names_the_account_the_session_store_holds() {
    let _config = config_guard();
    const TARGET: &str = "111111111111111111";
    for step in 0..CUTS_OF_ONE_STEP {
        let root = scratch("cut-hook");
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = hook_service(&live);
        for id in [TARGET, SNOWFLAKE] {
            seed_store(&live, id, None);
            service.save_snapshot(&ctx, id).unwrap();
        }
        let marker = marker_after_a_cut("discord", &service, &ctx, [SNOWFLAKE, TARGET], step);
        assert_eq!(marker, service.read_identity(&ctx), "cut at step {step}");
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_cut_switch_still_captures_a_session_that_names_nobody() {
    let _config = config_guard();
    // A file and a folder.
    for step in 0..CUTS_OF_ONE_STEP + 1 {
        let root = scratch("cut-synthetic");
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = super::service(&live);
        for id in ["bbbb2222", "aaaa1111"] {
            seed_live_session(&live, id.as_bytes());
            service.save_snapshot(&ctx, id).unwrap();
        }
        let marker = marker_after_a_cut("gog", &service, &ctx, ["aaaa1111", "bbbb2222"], step);
        let owner = fs::read_to_string(live.join("session.json")).unwrap();
        assert_eq!(marker, Some(owner.clone()), "cut at step {step}");

        // The launcher refreshes that session, then the next capture takes it.
        seed_live_session(&live, b"refreshed");
        service.capture_current_account(&ctx).unwrap();
        let stored = service
            .snapshot_root(&ctx, &owner)
            .unwrap()
            .join("session.json");
        assert_eq!(read_decrypted_bytes(&stored).unwrap(), b"refreshed");
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_forgotten_account_does_not_come_back_with_the_session_put_back() {
    let _config = config_guard();
    let root = scratch("cut-forget");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = super::service(&live);
    for id in ["bbbb2222", "aaaa1111"] {
        seed_live_session(&live, id.as_bytes());
        service.save_snapshot(&ctx, id).unwrap();
        config_bridge::touch_account(&ctx, "gog", id, 1).unwrap();
    }
    config_bridge::set_current_account(&ctx, "gog", "aaaa1111").unwrap();
    cut_switch(&service, &ctx, "bbbb2222", 1);
    service.forget(&ctx, "aaaa1111").unwrap();

    service.switch(&ctx, "bbbb2222").unwrap();
    assert!(!service.has_snapshot(&ctx, "aaaa1111"));
    // Nothing says that the session put back is the forgotten one: it is kept,
    // like any other that no account has.
    let accounts = config_bridge::accounts(&ctx, "gog");
    assert!(accounts.iter().all(|row| row.account_id != "aaaa1111"));
    assert_eq!(accounts.len(), 2);
    let _ = fs::remove_dir_all(&root);
}

// Regression: the journal went with its only trace of a decrypted copy that
// an antivirus was holding.
#[test]
fn a_copy_that_cannot_be_deleted_yet_is_deleted_later() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-held-copy");
    let (service, ctx, live) = cut(&root, DONE);
    let journal = service.journal_path(&ctx).unwrap();
    let copy = live.join("session.json.accshift-restore-old");

    let held = hold(&copy);
    service.settle_at_startup(&ctx).unwrap();
    assert!(journal.exists(), "nothing knows the copy is still there");
    // A whole switch in between does not lose it.
    service.switch(&ctx, "aaaa").unwrap();
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
    assert!(copy.exists() && journal.exists());
    drop(held);

    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(leftovers(&live), Vec::<String>::new());
    assert!(!journal.exists());
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_journal_that_cannot_be_deleted_fails_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;

    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-held-journal");
    let (service, ctx, live) = cut(&root, DONE);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(service.journal_path(&ctx).unwrap())
        .unwrap();
    let settled = service.settle_at_startup(&ctx);
    assert!(settled.is_ok(), "{settled:?}");
    assert_eq!(leftovers(&live), Vec::<String>::new());
    drop(held);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_item_2_0_3_left_aside_in_a_capture_comes_back_at_startup() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-old-capture");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    sign_in(&live, "aaaa");
    service.save_snapshot(&ctx, "aaaa").unwrap();
    let folder = service.snapshot_root(&ctx, "aaaa").unwrap();
    fs::rename(
        folder.join("auth"),
        folder.join("auth.accshift-capture-old"),
    )
    .unwrap();

    service.settle_at_startup(&ctx).unwrap();
    assert!(folder.join("auth").is_dir());
    let _ = fs::remove_dir_all(&root);
}

/// Others may read and write the file, and nobody deletes or replaces it.
fn hold_in_place(path: &Path, share: u32) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = fs::OpenOptions::new();
    options.read(true).share_mode(share).open(path).unwrap()
}

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

// Regression: the journal still asked for an undo that had been made, and the
// next pass made it again over the session signed in to since.
#[test]
fn an_undo_that_was_made_is_not_made_again() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-undone-journal");
    let (service, ctx, live) = cut(&root, 2);
    let journal = service.journal_path(&ctx).unwrap();

    let held = hold_in_place(&journal, FILE_SHARE_READ | FILE_SHARE_WRITE);
    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
    drop(held);
    assert!(journal.exists());

    sign_in(&live, "cccc");
    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(live_owners(&live), ["cccc", "cccc", "cccc"]);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some("cccc"));
    assert!(!journal.exists());
    let _ = fs::remove_dir_all(&root);
}

// Regression: put back by a copy, and the journal gone with its only trace.
#[test]
fn a_copy_left_by_an_undo_is_deleted_later() {
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-undone-copy");
    let (service, ctx, live) = cut(&root, 2);
    let copy = live.join("session.json.accshift-restore-old");

    let held = hold_in_place(&copy, FILE_SHARE_READ);
    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
    assert!(copy.exists());
    assert!(service.journal_path(&ctx).unwrap().exists());
    drop(held);

    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(live_owners(&live), ["aaaa", "aaaa", "aaaa"]);
    assert_eq!(leftovers(&live), Vec::<String>::new());
    assert!(!service.journal_path(&ctx).unwrap().exists());
    let _ = fs::remove_dir_all(&root);
}

// Regression: only the files a journal names were held to the roots of the
// descriptor, not its registry values.
#[test]
fn a_journal_writes_no_registry_value_outside_the_roots() {
    const ELSEWHERE: &str = "Software\\AccshiftElsewhere";
    let _config = config_guard();
    let _registry = reg::fake::install();
    let root = scratch("cut-roots");
    let (service, ctx, live) = cut(&root, 1);
    let path = service.journal_path(&ctx).unwrap();
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut moved = 0;
    for step in journal["steps"].as_array_mut().unwrap() {
        if let Some(key) = step.pointer_mut("/value/item/key") {
            *key = ELSEWHERE.into();
            moved += 1;
        }
    }
    assert_eq!(moved, 1);
    fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();

    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(
        reg::read(RegistryHive::CurrentUser, ELSEWHERE, "userId"),
        None
    );
    assert_eq!(live_owners(&live), ["aaaa"; 3]);
    let _ = fs::remove_dir_all(&root);
}
