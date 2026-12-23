//! Neither an add nor a switch erases a session that has no copy: on a launcher
//! that does not say whose session it holds, one that no account has is listed.

use super::previous::{add, captures, like_jagex, live_session, setup, sign_out};
use super::previous::{ANNA, CARLA, SETTINGS};
use super::*;
use crate::test_fs::TempDir;

type Ctx = TempCtx<TempDir>;

fn listed(service: &DescriptorService, ctx: &Ctx) -> Vec<String> {
    let accounts = service.read_accounts(ctx).unwrap();
    accounts.into_iter().map(|row| row.account_id).collect()
}

/// Presses "+": the state it answers, and the account.
fn press_add(service: &DescriptorService, ctx: &Ctx) -> (String, String) {
    let status = service.begin(ctx).unwrap();
    // Closing the window of the add is how the user leaves it.
    let _ = service.jobs.cancel(&status.setup_id);
    (status.state, status.account_id)
}

/// The live session became an account, whole and in place, beside `others`.
fn assert_added(
    service: &DescriptorService,
    ctx: &Ctx,
    live: &Path,
    session: &str,
    others: &[&str],
) {
    let (state, id) = press_add(service, ctx);
    assert_eq!(
        (state.as_str(), live_session(live).as_str()),
        ("ready", session),
        "a session with no copy was erased"
    );
    assert_eq!(captures(service, ctx, &id), [session, ""]);
    assert_eq!(service.current_account_id(ctx).as_ref(), Some(&id));
    let mut expected: Vec<&str> = others.to_vec();
    expected.push(&id);
    assert_eq!(listed(service, ctx), expected);
}

/// The add went on to the sign-in screen, and listed nobody.
fn assert_waits(service: &DescriptorService, ctx: &Ctx, live: &Path, accounts: &[&str]) {
    let (state, _) = press_add(service, ctx);
    assert_eq!(
        (state.as_str(), live_session(live).as_str()),
        ("waiting_for_client", "")
    );
    assert_eq!(listed(service, ctx), accounts);
    let folders = fs::read_dir(crate::storage::platform_snapshots_dir(ctx, "gog").unwrap());
    assert_eq!(folders.map_or(0, Iterator::count), accounts.len());
}

#[test]
fn the_first_add_takes_the_session_already_signed_in() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-first");
    seed_live_session(&live, b"anna");
    let process = service.profile().unwrap().close.processes[0].clone();
    *service.probes.open.lock().unwrap() = Some(process);
    assert_added(&service, &ctx, &live, "anna", &[]);
    assert_eq!(launches(&service), 1, "the launcher was open");

    // The second one is for another account.
    let anna = listed(&service, &ctx).remove(0);
    assert_waits(&service, &ctx, &live, &[&anna]);
    assert_eq!(captures(&service, &ctx, &anna), ["anna", ""]);
}

#[test]
fn a_launcher_signed_out_adds_no_empty_account() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-signed-out");
    seed_live_session(&live, b"anna");
    sign_out(&live);
    assert!(live.join(SETTINGS).is_file());
    assert_waits(&service, &ctx, &live, &[]);
}

/// The same launcher, which only holds a session when every one of `paths` does.
fn gated(live: &Path, paths: &[&str]) -> DescriptorService {
    let mut json = like_jagex(live);
    let folder = live.display().to_string().replace('\\', "/");
    let conditions: Vec<_> = paths
        .iter()
        .map(|path| {
            serde_json::json!({
                "kind": "pathNonEmpty",
                "path": format!("{folder}/{path}"),
                "recursive": true
            })
        })
        .collect();
    for profile in json["os"].as_object_mut().unwrap().values_mut() {
        profile["state"]["captureWhen"] = conditions.clone().into();
    }
    let descriptor = Descriptor::parse("test", &json.to_string()).unwrap();
    DescriptorService::new(descriptor, DescriptorOrigin::Embedded)
}

/// `captureWhen` and the markers both have to say that there is a session.
#[test]
fn what_the_capture_gate_refuses_is_not_a_session() {
    let _config = config_guard();
    let (_, ctx, live) = setup("uncopied-gate");
    let service = gated(&live, &["token"]);
    seed_live_session(&live, b"left");
    assert_waits(&service, &ctx, &live, &[]);
    seed_live_session(&live, b"anna");
    fs::write(live.join("token"), b"anna").unwrap();
    assert_added(&service, &ctx, &live, "anna", &[]);
}

/// A launcher that starts signed out may write one of the two again.
#[test]
fn what_is_left_of_a_session_is_not_an_account() {
    let _config = config_guard();
    let (_, ctx, live) = setup("uncopied-rest");
    let service = gated(&live, &["session.json", "auth"]);
    add(&service, &ctx, &live, ANNA, "anna");
    let leave_a_rest = || {
        config_bridge::set_current_account(&ctx, "gog", "").unwrap();
        seed_live_session(&live, b"signed out");
        fs::remove_file(live.join("session.json")).unwrap();
    };
    leave_a_rest();
    assert_waits(&service, &ctx, &live, &[ANNA]);
    leave_a_rest();
    service.switch(&ctx, ANNA).unwrap();
    assert_eq!(listed(&service, &ctx), [ANNA]);
    assert_eq!(live_session(&live), "anna");
}

#[test]
fn the_account_in_place_takes_the_session_as_before() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-in-place");
    add(&service, &ctx, &live, ANNA, "anna");
    seed_live_session(&live, b"boris");
    assert_waits(&service, &ctx, &live, &[ANNA]);
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);
}

/// Nothing remembers whose session it was: its capture went with the account.
#[test]
fn a_forgotten_account_still_signed_in_is_listed_again() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-forgotten");
    add(&service, &ctx, &live, ANNA, "anna");
    service.forget(&ctx, ANNA).unwrap();
    assert_added(&service, &ctx, &live, "anna", &[]);
}

#[test]
fn a_sign_in_the_last_add_did_not_wait_for_is_kept() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-cancelled");
    add(&service, &ctx, &live, ANNA, "anna");
    assert_waits(&service, &ctx, &live, &[ANNA]);
    assert_waits(&service, &ctx, &live, &[ANNA]);
    seed_live_session(&live, b"boris");
    assert_added(&service, &ctx, &live, "boris", &[ANNA]);
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", ""]);
}

/// Part of a session is left, and an account has the whole of it.
#[cfg(windows)]
#[test]
fn what_an_add_could_not_delete_is_not_another_account() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-held");
    let beside = live.join("auth").join("beside.bin");
    let stop_halfway = || {
        fs::create_dir_all(live.join("auth")).unwrap();
        fs::write(&beside, b"anna").unwrap();
        add(&service, &ctx, &live, ANNA, "anna");
        let held = super::clearing::hold(&live.join("auth/nested/token.bin"));
        assert!(service.begin(&ctx).is_err());
        drop(held);
        assert!(!beside.exists() && live.join("auth/nested/token.bin").exists());
    };
    stop_halfway();
    assert_waits(&service, &ctx, &live, &[ANNA]);

    // Unless the user signed in since.
    stop_halfway();
    seed_live_session(&live, b"boris");
    assert_added(&service, &ctx, &live, "boris", &[ANNA]);
}

/// Without a row nothing leads to the capture, and each try makes an id.
#[test]
fn a_session_that_cannot_be_listed_stays_and_leaves_no_capture() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-not-listed");
    seed_live_session(&live, b"anna");
    let config = crate::storage::portable_config_path(&ctx).unwrap();
    let blocked = crate::storage::block_temp_file(&config);
    let refused = service.begin(&ctx);
    drop(blocked);
    assert!(refused.is_err());
    assert_eq!(live_session(&live), "anna");
    let folders = fs::read_dir(crate::storage::platform_snapshots_dir(&ctx, "gog").unwrap());
    assert_eq!(folders.map_or(0, Iterator::count), 0);
    assert_added(&service, &ctx, &live, "anna", &[]);
}

/// A switch from Anna to Carla cut after its first step. Anna has a previous
/// capture too.
#[cfg(windows)]
fn cut(tag: &str) -> (DescriptorService, Ctx, PathBuf) {
    let (service, ctx, live) = setup(tag);
    add(&service, &ctx, &live, CARLA, "carla");
    super::previous::overwrite(&service, &ctx, &live);
    super::interrupted::cut_switch(&service, &ctx, CARLA, 1);
    (service, ctx, live)
}

#[cfg(windows)]
#[test]
fn half_a_session_left_by_a_cut_is_neither_added_nor_erased() {
    let _config = config_guard();
    let (service, ctx, live) = cut("uncopied-doubt");
    // The launcher ran on two halves, and wrote one of them.
    fs::write(live.join("session.json"), b"someone").unwrap();
    service.settle_at_startup(&ctx).unwrap();
    let there =
        || ["session.json", "auth/nested/token.bin"].map(|file| fs::read(live.join(file)).unwrap());
    let before = there();
    let refused = || {
        let error = service
            .begin(&ctx)
            .expect_err("half a session was taken or erased");
        assert_eq!(unnamed_session(&error), Some("Test Launcher"), "{error}");
        let error = service
            .switch(&ctx, CARLA)
            .expect_err("half a session was replaced");
        assert_eq!(unnamed_session(&error), Some("Test Launcher"), "{error}");
        assert_eq!(there(), before);
        assert_eq!(listed(&service, &ctx), [CARLA, ANNA]);
    };
    refused();
    // Only what is stored changes.
    service.restore_previous(&ctx, ANNA).unwrap();
    refused();

    // Signed out, then in: whole again.
    sign_out(&live);
    assert_waits(&service, &ctx, &live, &[CARLA, ANNA]);
    seed_live_session(&live, b"dora");
    assert_added(&service, &ctx, &live, "dora", &[CARLA, ANNA]);
}

#[cfg(windows)]
#[test]
fn a_session_a_cut_switch_gives_back_is_listed_once() {
    let _config = config_guard();
    let (service, ctx, live) = setup("uncopied-undone");
    add(&service, &ctx, &live, CARLA, "carla");
    config_bridge::set_current_account(&ctx, "gog", "").unwrap();
    seed_live_session(&live, b"anna");
    super::interrupted::cut_switch(&service, &ctx, CARLA, 1);
    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(live_session(&live), "anna");
    let anna = service.current_account_id(&ctx).unwrap();
    assert_eq!(captures(&service, &ctx, &anna), ["anna", ""]);
    assert_waits(&service, &ctx, &live, &[CARLA, &anna]);
}

/// Anna and Carla are listed, Boris signed in by himself, and nobody is in
/// place.
fn unlisted(tag: &str) -> (DescriptorService, Ctx, PathBuf) {
    let (service, ctx, live) = setup(tag);
    add(&service, &ctx, &live, ANNA, "anna");
    add(&service, &ctx, &live, CARLA, "carla");
    config_bridge::set_current_account(&ctx, "gog", "").unwrap();
    seed_live_session(&live, b"boris");
    (service, ctx, live)
}

/// The account listed beside Anna and Carla.
fn third(service: &DescriptorService, ctx: &Ctx) -> String {
    let accounts = listed(service, ctx);
    assert_eq!(accounts[..2], [ANNA, CARLA]);
    assert_eq!(accounts.len(), 3, "a session with no copy was erased");
    accounts[2].clone()
}

#[test]
fn a_switch_lists_the_session_it_replaces() {
    let _config = config_guard();
    let (service, ctx, live) = unlisted("uncopied-switch");
    service.switch(&ctx, CARLA).unwrap();
    let boris = third(&service, &ctx);
    assert_eq!(live_session(&live), "carla");
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(CARLA));
    for (id, session) in [(ANNA, "anna"), (CARLA, "carla"), (&*boris, "boris")] {
        assert_eq!(captures(&service, &ctx, id), [session, ""]);
    }
    service.switch(&ctx, &boris).unwrap();
    assert_eq!(live_session(&live), "boris");
    assert_eq!(third(&service, &ctx), boris);
}

/// Nobody is recorded as in place, and the session is one an account has, or
/// there is none.
#[test]
fn a_switch_lists_nobody_when_there_is_nothing_to_lose() {
    let _config = config_guard();
    let (service, ctx, live) = unlisted("uncopied-switch-back");
    for target in [ANNA, CARLA] {
        for signed_in in [true, false] {
            config_bridge::set_current_account(&ctx, "gog", "").unwrap();
            seed_live_session(&live, b"anna");
            fs::write(live.join(SETTINGS), b"changed since").unwrap();
            if !signed_in {
                sign_out(&live);
            }
            service.switch(&ctx, target).unwrap();
            assert_eq!(service.current_account_id(&ctx).as_deref(), Some(target));
            assert_eq!(listed(&service, &ctx).len(), 2);
            assert_eq!(captures(&service, &ctx, ANNA), ["anna", ""]);
            assert_eq!(captures(&service, &ctx, CARLA), ["carla", ""]);
        }
    }
}

#[test]
fn a_switch_that_cannot_keep_the_session_replaces_nothing() {
    let _config = config_guard();
    let (service, ctx, live) = unlisted("uncopied-switch-stops");
    let snapshots = crate::storage::platform_snapshots_dir(&ctx, "gog").unwrap();
    let stops = |why: &str| {
        assert!(service.switch(&ctx, CARLA).is_err(), "{why}");
        assert_eq!(live_session(&live), "boris", "{why}");
        assert_eq!(listed(&service, &ctx), [ANNA, CARLA], "{why}");
    };
    let in_the_way = snapshots.join(IDENTITY_SCRATCH_DIR);
    fs::write(&in_the_way, b"").unwrap();
    stops("the session cannot be copied");
    fs::remove_file(&in_the_way).unwrap();

    let config = crate::storage::portable_config_path(&ctx).unwrap();
    let blocked = crate::storage::block_temp_file(&config);
    stops("the account cannot be listed");
    drop(blocked);
    assert_eq!(fs::read_dir(&snapshots).unwrap().count(), 2);

    service.switch(&ctx, CARLA).unwrap();
    assert_eq!(
        captures(&service, &ctx, &third(&service, &ctx)),
        ["boris", ""]
    );
}

/// The session is listed once, and it is the one in place.
#[cfg(windows)]
#[test]
fn a_switch_that_fails_after_it_listed_the_session_leaves_it_in_place() {
    let _config = config_guard();
    let (service, ctx, live) = unlisted("uncopied-switch-fails");
    let held = super::clearing::hold(&live.join("auth/nested/token.bin"));
    assert!(service.switch(&ctx, CARLA).is_err());
    drop(held);
    let boris = third(&service, &ctx);
    assert_eq!(live_session(&live), "boris");
    assert_eq!(service.current_account_id(&ctx).as_ref(), Some(&boris));

    seed_live_session(&live, b"later");
    service.switch(&ctx, CARLA).unwrap();
    assert_eq!(third(&service, &ctx), boris);
    assert_eq!(captures(&service, &ctx, &boris), ["later", "boris"]);
}

/// An add deletes only what the descriptor clears. A switch writes over all of
/// the session.
#[test]
fn a_session_an_add_leaves_alone_is_kept_from_a_switch() {
    let _config = config_guard();
    let (mut service, ctx, live) = unlisted("uncopied-not-cleared");
    for profile in service.descriptor.os.values_mut() {
        for file in &mut profile.state.files {
            file.clear_on_setup = false;
        }
        for dir in &mut profile.state.directories {
            dir.clear_on_setup = false;
        }
    }
    assert_eq!(press_add(&service, &ctx).0, "waiting_for_client");
    assert_eq!(live_session(&live), "boris");
    assert_eq!(listed(&service, &ctx), [ANNA, CARLA]);
    service.switch(&ctx, CARLA).unwrap();
    let boris = third(&service, &ctx);
    assert_eq!(captures(&service, &ctx, &boris), ["boris", ""]);
}
