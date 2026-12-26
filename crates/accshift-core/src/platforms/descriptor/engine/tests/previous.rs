//! The launcher names nobody: a capture may replace the session of the account
//! it is filed under with someone else's, so the one it replaces is kept.

use super::super::snapshot::{session_items, DECRYPTED};
use super::*;
use crate::secrets::backend::entry_count;
use crate::test_fs::TempDir;

pub(super) const ANNA: &str = "aaaa1111";
pub(super) const CARLA: &str = "cccc3333";

pub(super) fn setup(tag: &str) -> (DescriptorService, TempCtx<TempDir>, PathBuf) {
    let root = scratch(tag);
    let live = root.join("live");
    let service = DescriptorService::new(
        Descriptor::parse("test", &like_jagex(&live).to_string()).unwrap(),
        DescriptorOrigin::Embedded,
    );
    (service, TempCtx { root }, live)
}

/// The fixture as Jagex declares it: a settings file marks a capture too, and
/// it stays where it is when the player signs out.
pub(super) fn like_jagex(live: &Path) -> Value {
    let mut json: Value = serde_json::from_str(&fixture(live)).unwrap();
    let folder = live.display().to_string().replace('\\', "/");
    for profile in json["os"].as_object_mut().unwrap().values_mut() {
        let files = profile["state"]["files"].as_array_mut().unwrap();
        files.push(serde_json::json!({
            "live": format!("{folder}/{SETTINGS}"),
            "snapshot": SETTINGS,
            "snapshotMarker": true
        }));
        profile["close"]["beforeCapture"] = true.into();
    }
    json
}

pub(super) const SETTINGS: &str = "settings.json";

/// What signing out in the launcher leaves.
pub(super) fn sign_out(live: &Path) {
    fs::remove_file(live.join("session.json")).unwrap();
    fs::remove_dir_all(live.join("auth")).unwrap();
    fs::write(live.join(SETTINGS), b"signed out").unwrap();
}

/// Adds an account the way the setup does: its session is live and captured.
pub(super) fn add(
    service: &DescriptorService,
    ctx: &TempCtx<TempDir>,
    live: &Path,
    id: &str,
    session: &str,
) {
    seed_live_session(live, session.as_bytes());
    service.save_snapshot(ctx, id).unwrap();
    config_bridge::touch_account(ctx, "gog", id, 1).unwrap();
    config_bridge::set_current_account(ctx, "gog", id).unwrap();
}

/// Anna is in place, then someone signs in as Boris in the launcher itself and
/// the next operation files his session under her name.
fn overwritten(tag: &str) -> (DescriptorService, TempCtx<TempDir>, PathBuf) {
    let (service, ctx, live) = setup(tag);
    overwrite(&service, &ctx, &live);
    (service, ctx, live)
}

pub(super) fn overwrite(service: &DescriptorService, ctx: &TempCtx<TempDir>, live: &Path) {
    add(service, ctx, live, ANNA, "anna");
    seed_live_session(live, b"boris");
    service.capture_current_account(ctx).unwrap();
}

/// The session a folder holds, empty for none. Both of its files must agree.
fn session_in(dir: &Path, read: impl Fn(&Path) -> Result<Vec<u8>, String>) -> String {
    let file = read(&dir.join("session.json")).unwrap_or_default();
    let token = read(&dir.join("auth").join("nested").join("token.bin")).unwrap_or_default();
    assert_eq!(file, token, "{} mixes two sessions", dir.display());
    String::from_utf8(file).unwrap()
}

pub(super) fn live_session(live: &Path) -> String {
    session_in(live, |path| fs::read(path).map_err(|e| e.to_string()))
}

/// The account's latest capture and the one before it.
pub(super) fn captures(
    service: &DescriptorService,
    ctx: &TempCtx<TempDir>,
    id: &str,
) -> [String; 2] {
    let latest = service.snapshot_root(ctx, id).unwrap();
    [latest.clone(), latest.join(PREVIOUS_CAPTURE_DIR)]
        .map(|dir| session_in(&dir, read_decrypted_bytes))
}

fn offers_previous(service: &DescriptorService, ctx: &TempCtx<TempDir>, id: &str) -> bool {
    let accounts = service.read_accounts(ctx).unwrap();
    accounts
        .iter()
        .find(|account| account.account_id == id)
        .unwrap()
        .previous_session
}

/// Names in the platform's snapshots folder.
fn folders(service: &DescriptorService, ctx: &TempCtx<TempDir>) -> Vec<String> {
    let root = service.snapshot_root(ctx, ANNA).unwrap();
    let mut names: Vec<String> = fs::read_dir(root.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_session_signed_in_inside_the_launcher_does_not_erase_the_one_it_replaces() {
    let _config = config_guard();
    let (service, ctx, _) = overwritten("previous-kept");
    assert_eq!(
        captures(&service, &ctx, ANNA),
        ["boris", "anna"],
        "the session put in place by the last switch is gone"
    );
    assert!(offers_previous(&service, &ctx, ANNA));
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn restoring_the_account_signed_in_restarts_on_its_previous_session() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-live");
    // The launcher ran since: what it holds now is what must come back.
    seed_live_session(&live, b"boris, later");

    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(live_session(&live), "anna");
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", "boris, later"]);
    assert_eq!(count(&service.probes.launches), 1);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(ANNA));

    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(live_session(&live), "boris, later");
    assert_eq!(captures(&service, &ctx, ANNA), ["boris, later", "anna"]);
    assert_eq!(folders(&service, &ctx), [ANNA]);
    let _ = fs::remove_dir_all(&ctx.root);
}

// Regression: the name read in a session stayed on the row once it held the one
// of somebody else, and picking it opened that one.
#[test]
fn a_name_read_in_a_session_leaves_with_it() {
    let _config = config_guard();
    let (mut service, ctx, live) = setup("previous-name");
    for profile in service.descriptor.os.values_mut() {
        let mut files = profile.state.files.iter();
        let settings = files.find(|item| item.snapshot == SETTINGS).unwrap();
        profile.identity.name = vec![NameSource::JsonFile {
            path: settings.live.clone(),
            key: "mail".into(),
            claim: String::new(),
        }];
    }
    let sign_in = |who: &str| {
        seed_live_session(&live, who.as_bytes());
        let mail = format!(r#"{{ "mail": "{who}@example.com" }}"#);
        fs::write(live.join(SETTINGS), mail).unwrap();
    };
    let label = || service.read_accounts(&ctx).unwrap()[0].label.clone();
    sign_in("anna");
    config_bridge::touch_account(&ctx, "gog", ANNA, 1).unwrap();
    config_bridge::set_current_account(&ctx, "gog", ANNA).unwrap();
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(label(), "anna@example.com");

    sign_in("boris");
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(label(), "boris@example.com");
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(label(), "anna@example.com");
    config_bridge::set_current_account(&ctx, "gog", CARLA).unwrap();
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(label(), "boris@example.com", "only stored");

    // A session that names nobody may be of anybody.
    config_bridge::set_current_account(&ctx, "gog", ANNA).unwrap();
    for settings in ["{}", "not json"] {
        sign_in("boris");
        service.capture_current_account(&ctx).unwrap();
        assert_eq!(label(), "boris@example.com");
        seed_live_session(&live, b"carla");
        fs::write(live.join(SETTINGS), settings).unwrap();
        service.capture_current_account(&ctx).unwrap();
        assert_eq!(label(), "", "{settings}");
    }
    sign_in("carla");
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(label(), "carla@example.com");

    // Typed by the user: it says what they want, whoever is there.
    config_bridge::set_label(&ctx, "gog", ANNA, "Work").unwrap();
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(label(), "Work");
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn restoring_another_account_only_swaps_what_is_stored() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-stored");
    add(&service, &ctx, &live, CARLA, "carla");

    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", "boris"]);
    assert_eq!(live_session(&live), "carla");
    assert_eq!(captures(&service, &ctx, CARLA), ["carla", ""]);
    assert_eq!(count(&service.probes.launches), 0);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(CARLA));

    service.switch(&ctx, ANNA).unwrap();
    assert_eq!(live_session(&live), "anna");
    service.restore_previous(&ctx, CARLA).unwrap_err();
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn a_capture_that_changes_nothing_keeps_the_previous_one() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-identical");
    service.capture_current_account(&ctx).unwrap();
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);

    seed_live_session(&live, b"carla");
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["carla", "boris"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

// Regression: the settings file alone counted as a session, so signing out and
// then in to another account pushed the kept session out.
#[test]
fn a_capture_without_a_session_never_takes_the_place_of_the_previous_one() {
    let _config = config_guard();
    let (service, ctx, live) = setup("previous-empty");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join(SETTINGS), b"signed in").unwrap();
    add(&service, &ctx, &live, ANNA, "anna");

    sign_out(&live);
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["", "anna"]);
    seed_live_session(&live, b"boris");
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);

    // Two sessions are kept and only one can stay: not the one just left.
    sign_out(&live);
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["", "anna"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

// Regression: one item left behind by a sign-out counted as a whole session,
// and the kept one went after it.
#[test]
fn what_a_sign_out_leaves_never_takes_the_place_of_the_previous_one() {
    let _config = config_guard();
    let (service, ctx, live) = setup("previous-partial");
    let kept = |ctx: &TempCtx<TempDir>| {
        let latest = service.snapshot_root(ctx, ANNA).unwrap();
        let file = latest.join(PREVIOUS_CAPTURE_DIR).join("session.json");
        read_decrypted_bytes(&file).map(|data| String::from_utf8(data).unwrap())
    };
    add(&service, &ctx, &live, ANNA, "anna");
    let sign_out_halfway = || fs::remove_file(live.join("session.json")).unwrap();

    sign_out_halfway();
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert_eq!(kept(&ctx).as_deref(), Ok("anna"));

    seed_live_session(&live, b"boris");
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);

    sign_out_halfway();
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert_eq!(kept(&ctx).as_deref(), Ok("anna"));
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn a_capture_without_a_session_is_not_a_previous_session() {
    let _config = config_guard();
    let (service, ctx, live) = setup("previous-not-one");
    add(&service, &ctx, &live, ANNA, "anna");
    sign_out(&live);
    service.save_snapshot(&ctx, ANNA).unwrap();
    assert!(offers_previous(&service, &ctx, ANNA));

    // What takes its place is the signed-out capture: nothing to go back to.
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(live_session(&live), "anna");
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", ""]);
    assert!(!offers_previous(&service, &ctx, ANNA));
    service.restore_previous(&ctx, ANNA).unwrap_err();
    assert_eq!(live_session(&live), "anna");
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn only_what_a_sign_out_removes_proves_a_jagex_session() {
    let (loaded, _) = crate::platforms::descriptor::load_embedded();
    let jagex = loaded.iter().find(|d| d.id == "jagex").unwrap();
    let state = &jagex.os.values().next().unwrap().state;
    let names: Vec<_> = session_items(state)
        .iter()
        .map(|item| item.snapshot())
        .collect();
    assert_eq!(names, ["credman_blob.bin", "auth"]);
}

// Regression: any file that differed counted as another session.
#[test]
fn a_launcher_that_only_saves_its_settings_keeps_the_previous_session() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-settings");
    fs::write(live.join(SETTINGS), b"window moved").unwrap();
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);
    let latest = service.snapshot_root(&ctx, ANNA).unwrap().join(SETTINGS);
    assert_eq!(read_decrypted_bytes(&latest).unwrap(), b"window moved");
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn a_switch_tried_again_once_the_launcher_is_closed_keeps_the_first_session() {
    let _config = config_guard();
    let (service, ctx, live) = setup("previous-retry");
    add(&service, &ctx, &live, CARLA, "carla");
    add(&service, &ctx, &live, ANNA, "anna");
    seed_live_session(&live, b"boris");
    *service.probes.stuck.lock().unwrap() = vec!["elevated".to_string()];
    service.switch(&ctx, CARLA).unwrap_err();

    // Closed by hand, the launcher writes its session once more.
    seed_live_session(&live, b"boris, later");
    service.probes.stuck.lock().unwrap().clear();
    service.switch(&ctx, CARLA).unwrap();
    assert_eq!(live_session(&live), "carla");
    assert_eq!(captures(&service, &ctx, ANNA), ["boris, later", "anna"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

// Regression: the launcher was looked for once the sessions were swapped. The
// user read that the restore had failed, tried again, and swapped them back.
#[test]
fn a_launcher_that_cannot_be_found_stops_the_restore_before_it_writes() {
    let _config = config_guard();
    let (service, ctx, live) = with_a_launcher("previous-no-launcher");
    seed_live_session(&live, b"boris, later");
    let error = service.restore_previous(&ctx, ANNA).unwrap_err();
    assert_eq!(live_session(&live), "boris, later");
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);
    assert_eq!(error, "Could not locate Test Launcher executable");

    // What is only stored needs no launcher.
    add(&service, &ctx, &live, CARLA, "carla");
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", "boris"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn a_launcher_that_does_not_start_is_told_from_a_failed_restore() {
    let _config = config_guard();
    let (service, ctx, live) = with_a_launcher("previous-not-started");
    break_the_launcher(&ctx);

    let error = service.restore_previous(&ctx, ANNA).unwrap_err();
    // No value in these messages: they may name an account.
    assert!(restored_without_launcher(&error));
    assert_eq!(live_session(&live), "anna");
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", "boris"]);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(ANNA));
    let _ = fs::remove_dir_all(&ctx.root);
}

// Regression: the user refuses the prompt that starts a game as administrator.
// The switch read as a failed one, with the account that left still marked.
#[test]
fn a_launcher_that_does_not_start_is_told_from_a_failed_switch() {
    let _config = config_guard();
    let (service, ctx, live) = with_a_launcher("switch-not-started");
    add(&service, &ctx, &live, CARLA, "carla");
    break_the_launcher(&ctx);

    let error = service.switch(&ctx, ANNA).unwrap_err();
    let why = switched_without_launcher(&error).unwrap();
    assert!(why.starts_with("Could not launch "));
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(ANNA));
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn an_add_goes_on_when_the_launcher_does_not_start() {
    let _config = config_guard();
    let (service, ctx, live) = with_a_launcher("add-not-started");
    break_the_launcher(&ctx);

    let setup = service.begin(&ctx).unwrap();
    assert_eq!(setup.state, "waiting_for_client");
    assert!(!live.join("session.json").exists());

    // There is nothing the user could open when it is not installed.
    config_bridge::set_path_override(&ctx, "gog", "").unwrap();
    assert_eq!(
        service.begin(&ctx).unwrap_err(),
        "Could not locate Test Launcher executable"
    );
    let _ = fs::remove_dir_all(&ctx.root);
}

/// Empty: Windows opens a window about any other text, and waits for an answer.
fn break_the_launcher(ctx: &TempCtx<TempDir>) {
    let program = ctx.root.join("Demo.exe");
    fs::write(&program, b"").unwrap();
    config_bridge::set_path_override(ctx, "gog", &program.display().to_string()).unwrap();
}

/// [`overwritten`] on a launcher that accshift has to start.
fn with_a_launcher(tag: &str) -> (DescriptorService, TempCtx<TempDir>, PathBuf) {
    let root = scratch(tag);
    let live = root.join("live");
    let service = launching_service(&live, serde_json::json!({}));
    let ctx = TempCtx { root };
    overwrite(&service, &ctx, &live);
    (service, ctx, live)
}

#[test]
fn a_restore_that_cannot_date_the_account_is_not_a_failed_one() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-date");
    let config = crate::storage::portable_config_path(&ctx).unwrap();
    // Two items, the swap, the account recorded, then the end.
    *service.probes.at_restore_step.lock().unwrap() = Some(Box::new(move |step| {
        if step == 5 {
            let _ = fs::remove_file(config.with_extension("bak"));
            fs::write(&config, b"{").unwrap();
        }
    }));
    service.restore_previous(&ctx, ANNA).unwrap();
    config_bridge::touch_account(&ctx, "gog", ANNA, 2).unwrap_err();
    assert_eq!(live_session(&live), "anna");
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", "boris"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn both_captures_own_their_secrets_and_forgetting_frees_them_all() {
    let _config = config_guard();
    let before = entry_count();
    let (service, ctx, live) = overwritten("previous-secrets");
    assert_eq!(entry_count(), before + 4, "two files in each capture");

    // Neither another capture nor a restore leaves one behind.
    seed_live_session(&live, b"carla");
    service.capture_current_account(&ctx).unwrap();
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(entry_count(), before + 4);
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "carla"]);

    // One more copy, as a restore cut halfway leaves it.
    let folder = service.snapshot_root(&ctx, ANNA).unwrap();
    let copy = folder.with_file_name(format!("{ANNA}.accshift-restore-old"));
    snapshot_crypto::duplicate_snapshot(&folder, &copy).unwrap();
    service.forget(&ctx, ANNA).unwrap();
    assert_eq!(entry_count(), before);
    assert_eq!(folders(&service, &ctx), Vec::<String>::new());
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn a_restore_of_the_previous_session_cut_halfway_loses_neither() {
    let _config = config_guard();
    // Decrypted, the session file, the session folder, the swap, all of them
    // written, the account recorded, then the end.
    for step in [DECRYPTED, 0, 1, 2, 3, 4, 5] {
        let (service, ctx, live) = overwritten("previous-cut");
        let before = entry_count();
        cut_at(&service, &ctx, step);

        service.settle_at_startup(&ctx).unwrap();
        let [now, other] = if step == 5 {
            ["anna", "boris"]
        } else {
            ["boris", "anna"]
        };
        assert_eq!(live_session(&live), now, "step {step}");
        assert_eq!(captures(&service, &ctx, ANNA), [now, other], "step {step}");
        assert_eq!(service.current_account_id(&ctx).as_deref(), Some(ANNA));
        assert_eq!(folders(&service, &ctx), [ANNA], "step {step}");
        assert_eq!(entry_count(), before, "step {step}");
        let _ = fs::remove_dir_all(&ctx.root);
    }
}

#[test]
fn a_restore_cut_halfway_can_be_asked_again() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-again");
    cut_at(&service, &ctx, 1);
    service.restore_previous(&ctx, ANNA).unwrap();
    assert_eq!(live_session(&live), "anna");
    assert_eq!(captures(&service, &ctx, ANNA), ["anna", "boris"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

/// Someone signs in to the launcher after the cut: the live session is theirs,
/// but the two captures are still the account's.
#[test]
fn a_launcher_used_after_the_cut_costs_neither_capture() {
    let _config = config_guard();
    for (step, between_renames) in [(1, false), (2, false), (2, true), (3, false)] {
        let (service, ctx, live) = overwritten("previous-used");
        let before = entry_count();
        cut_at(&service, &ctx, step);
        let folder = service.snapshot_root(&ctx, ANNA).unwrap();
        if between_renames {
            let aside = folder.with_file_name(format!("{ANNA}.accshift-restore-old"));
            fs::rename(&folder, aside).unwrap();
        }
        seed_live_session(&live, b"carla");

        service.settle_at_startup(&ctx).unwrap();
        assert_eq!(live_session(&live), "carla", "step {step}");
        assert_eq!(
            captures(&service, &ctx, ANNA),
            ["boris", "anna"],
            "step {step}"
        );
        assert_eq!(service.current_account_id(&ctx), None, "step {step}");
        assert_eq!(folders(&service, &ctx), [ANNA], "step {step}");
        assert_eq!(entry_count(), before, "step {step}");
        let _ = fs::remove_dir_all(&ctx.root);
    }
}

#[test]
fn a_swap_of_stored_sessions_cut_halfway_loses_neither() {
    let _config = config_guard();
    for step in [DECRYPTED, 0, 1, 2, 3] {
        let (service, ctx, live) = overwritten("previous-cut-stored");
        add(&service, &ctx, &live, CARLA, "carla");
        cut_at(&service, &ctx, step);
        // The launcher was never closed: it goes on, as the same account.
        assert_eq!(service.current_account_id(&ctx).as_deref(), Some(CARLA));
        seed_live_session(&live, b"carla, later");

        service.settle_at_startup(&ctx).unwrap();
        let expected = if step == 3 {
            ["anna", "boris"]
        } else {
            ["boris", "anna"]
        };
        assert_eq!(live_session(&live), "carla, later", "step {step}");
        assert_eq!(captures(&service, &ctx, ANNA), expected, "step {step}");
        assert_eq!(service.current_account_id(&ctx).as_deref(), Some(CARLA));
        assert_eq!(folders(&service, &ctx), [ANNA, CARLA], "step {step}");
        let _ = fs::remove_dir_all(&ctx.root);
    }
}

// Regression: the account showed no session until the launcher was closed, and
// the error of a switch sent the user to add it again.
#[test]
fn a_swap_cut_halfway_is_undone_while_the_launcher_runs() {
    let _config = config_guard();
    let (service, ctx, live) = overwritten("previous-cut-running");
    add(&service, &ctx, &live, CARLA, "carla");
    cut_at(&service, &ctx, 0);
    // Between its two renames.
    let folder = service.snapshot_root(&ctx, ANNA).unwrap();
    let aside = folder.with_file_name(format!("{ANNA}.accshift-restore-old"));
    fs::rename(&folder, aside).unwrap();
    let names = &service.profile().unwrap().close.processes;
    *service.probes.open.lock().unwrap() = names.first().cloned();

    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);
    assert_eq!(live_session(&live), "carla");
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(CARLA));
    assert_eq!(folders(&service, &ctx), [ANNA, CARLA]);
    let _ = fs::remove_dir_all(&ctx.root);
}

fn cut_at(service: &DescriptorService, ctx: &TempCtx<TempDir>, step: usize) {
    *service.probes.power_cut_at.lock().unwrap() = Some(step);
    let dead = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        service.restore_previous(ctx, ANNA)
    }));
    assert!(dead.is_err(), "the power was not cut at step {step}");
    service.probes.power_cut_at.clear_poison();
    *service.probes.power_cut_at.lock().unwrap() = None;
}

#[test]
fn an_account_captured_by_an_earlier_version_has_no_previous_session() {
    let _config = config_guard();
    let (service, ctx, live) = setup("previous-2-0-3");
    // The folder as 2.0.3 writes it: the declared items and nothing else.
    let folder = service.snapshot_root(&ctx, ANNA).unwrap();
    for item in ["session.json", "auth/nested/token.bin"] {
        snapshot_crypto::write_encrypted_bytes(&folder.join(item), b"anna").unwrap();
    }
    config_bridge::touch_account(&ctx, "gog", ANNA, 1).unwrap();
    config_bridge::set_current_account(&ctx, "gog", ANNA).unwrap();
    assert!(!offers_previous(&service, &ctx, ANNA));
    let error = service.restore_previous(&ctx, ANNA).unwrap_err();
    assert!(error.starts_with("No previous session"));
    assert_eq!(count(&service.probes.launches), 0);

    seed_live_session(&live, b"anna");
    service.switch(&ctx, ANNA).unwrap();
    assert_eq!(live_session(&live), "anna");
    assert!(!offers_previous(&service, &ctx, ANNA));
    seed_live_session(&live, b"boris");
    service.capture_current_account(&ctx).unwrap();
    assert_eq!(captures(&service, &ctx, ANNA), ["boris", "anna"]);
    let _ = fs::remove_dir_all(&ctx.root);
}

#[test]
fn a_launcher_that_names_its_account_keeps_a_single_capture() {
    let _config = config_guard();
    let root = scratch("previous-named");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = log_service(&live);
    seed_live_session(&live, b"anna");
    service.save_snapshot(&ctx, ANNA).unwrap();
    seed_live_session(&live, b"anna, later");
    service.save_snapshot(&ctx, ANNA).unwrap();
    let folder = service.snapshot_root(&ctx, ANNA).unwrap();
    assert!(!folder.join(PREVIOUS_CAPTURE_DIR).exists());
    assert!(!service.has_previous_in(folder.parent(), ANNA));
    let _ = fs::remove_dir_all(&root);
}
