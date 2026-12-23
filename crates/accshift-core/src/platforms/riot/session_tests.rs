use super::*;
use crate::secrets::backend;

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

fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "accshift-riot-session-test-{}-{}-{:?}",
        tag,
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

fn profile(id: &str, state: &str, puuid: &str) -> RiotProfileConfig {
    RiotProfileConfig {
        id: id.into(),
        label: format!("label-{id}"),
        account_name: format!("name-{id}"),
        account_tag_line: "EUW".into(),
        account_puuid: puuid.into(),
        snapshot_state: state.into(),
        notes: String::new(),
        last_captured_at: None,
        last_used_at: None,
    }
}

fn live(puuid: &str) -> RiotDetectedIdentity {
    RiotDetectedIdentity {
        account_name: format!("live-{puuid}"),
        account_tag_line: "NA1".into(),
        account_puuid: puuid.into(),
    }
}

// -- B1: identity check before the outgoing backup --------------------

#[test]
fn reconnect_requires_the_saved_puuid_even_for_the_current_profile() {
    let saved = profile("current", "ready", "owner");
    let other = RiotDetectedIdentity {
        account_name: saved.account_name.clone(),
        account_tag_line: saved.account_tag_line.clone(),
        account_puuid: "someone-else".into(),
    };
    for identity in [None, Some(&other), Some(&live(""))] {
        assert!(verified_reconnect(&saved, identity).is_err());
    }
    assert!(verified_reconnect(&profile("blank", "ready", ""), Some(&other)).is_err());
    assert!(verified_reconnect(&saved, Some(&live("OWNER"))).is_ok());
}

#[test]
fn the_live_identity_is_compared_by_puuid() {
    let owned = profile("p", "ready", "puuid-a");
    assert_eq!(
        check_live_identity(&owned, Some(&live("puuid-a"))),
        IdentityCheck::Match
    );
    assert_eq!(
        check_live_identity(&owned, Some(&live("PUUID-A"))),
        IdentityCheck::Match
    );
    assert_eq!(
        check_live_identity(&owned, Some(&live("puuid-b"))),
        IdentityCheck::Mismatch
    );
    assert_eq!(check_live_identity(&owned, None), IdentityCheck::Unknown);
    // An alias read without the userinfo puuid proves nothing.
    assert_eq!(
        check_live_identity(&owned, Some(&live(""))),
        IdentityCheck::Unknown
    );
    let unclaimed = profile("p", "awaiting_capture", "");
    assert_eq!(
        check_live_identity(&unclaimed, Some(&live("puuid-b"))),
        IdentityCheck::Unclaimed
    );
}

#[test]
fn another_account_signed_in_is_never_backed_up_into_the_profile() {
    // Trigger A: the user signed into Y inside the client while accshift
    // still has X as current.
    let x = profile("x", "ready", "puuid-x");
    assert_eq!(
        plan_outgoing_backup(Some(&x), SWITCH_BACKUP_STATES, true, Some(&live("puuid-y"))),
        OutgoingBackup::IdentityMismatch
    );
}

#[test]
fn the_profile_own_session_is_backed_up_and_its_identity_refreshed() {
    let x = profile("x", "ready", "puuid-x");
    assert_eq!(
        plan_outgoing_backup(Some(&x), SWITCH_BACKUP_STATES, true, Some(&live("puuid-x"))),
        OutgoingBackup::Backup {
            adopt_identity: true
        }
    );
}

#[test]
fn an_unverifiable_session_is_backed_up_without_renaming_the_profile() {
    // The client is closed, so the local API cannot say who is signed in.
    // Skipping the backup here would drop the tokens the client rotated
    // since the last switch; renaming would trust an unknown account.
    let x = profile("x", "ready", "puuid-x");
    assert_eq!(
        plan_outgoing_backup(Some(&x), SWITCH_BACKUP_STATES, true, None),
        OutgoingBackup::Backup {
            adopt_identity: false
        }
    );
}

#[test]
fn a_profile_without_a_puuid_adopts_the_live_account() {
    let t = profile("t", "awaiting_capture", "");
    assert_eq!(
        plan_outgoing_backup(Some(&t), SWITCH_BACKUP_STATES, true, Some(&live("puuid-t"))),
        OutgoingBackup::Backup {
            adopt_identity: true
        }
    );
}

#[test]
fn nothing_is_backed_up_without_tokens_or_from_other_states() {
    let x = profile("x", "ready", "puuid-x");
    assert_eq!(
        plan_outgoing_backup(
            Some(&x),
            SWITCH_BACKUP_STATES,
            false,
            Some(&live("puuid-x"))
        ),
        OutgoingBackup::Skip
    );
    let capturing = profile("c", "capturing", "puuid-x");
    assert_eq!(
        plan_outgoing_backup(
            Some(&capturing),
            SWITCH_BACKUP_STATES,
            true,
            Some(&live("puuid-x"))
        ),
        OutgoingBackup::Skip
    );
    assert_eq!(
        plan_outgoing_backup(None, SWITCH_BACKUP_STATES, true, Some(&live("puuid-x"))),
        OutgoingBackup::Skip
    );
}

#[test]
fn a_detected_identity_never_renames_a_profile_of_another_account() {
    let mut x = profile("x", "ready", "puuid-x");
    x.label = "name-x#EUW".into();
    let before = x.clone();

    let changed = apply_detected_identity(&mut x, &live("puuid-y"));

    assert!(!changed);
    assert_eq!(x.account_puuid, before.account_puuid);
    assert_eq!(x.account_name, before.account_name);
    assert_eq!(x.label, before.label);
}

#[test]
fn a_manual_capture_does_not_copy_an_unknown_session_into_another_profile() {
    let current = profile("current", "ready", "puuid-current");
    let other = profile("other", "ready", "puuid-other");
    let unnamed = profile("unnamed", "awaiting_capture", "");
    let profiles = [current.clone(), other.clone(), unnamed.clone()];
    let refused = Some(CaptureRefusal::UnknownIdentity);

    assert_eq!(
        refuse_manual_capture(&profiles, "current", &other, true, None),
        refused,
        "a closed client must not stamp the live files onto a profile that is not current"
    );
    assert_eq!(
        refuse_manual_capture(&profiles, "current", &current, true, None),
        refused,
        "another account signed in by hand may have left the live files"
    );
    assert_eq!(
        refuse_manual_capture(&profiles, "unnamed", &unnamed, true, None),
        None,
        "a current profile with no recorded account has nothing to compare"
    );
    assert_eq!(
        refuse_manual_capture(&profiles, "", &unnamed, true, None),
        refused,
        "with no current profile there is no session a closed client can safely refresh"
    );
}

#[test]
fn a_manual_capture_does_not_adopt_an_account_another_profile_already_owns() {
    let owner = profile("owner", "ready", "puuid-live");
    let blank = profile("blank", "awaiting_capture", "");
    let profiles = [owner, blank.clone()];
    let live_account = live("puuid-live");

    assert_eq!(
        refuse_manual_capture(&profiles, "owner", &blank, true, Some(&live_account)),
        Some(CaptureRefusal::LiveAccountAlreadyOwned)
    );

    let fresh = live("puuid-new");
    assert_eq!(
        refuse_manual_capture(&profiles, "owner", &blank, true, Some(&fresh)),
        None,
        "an unclaimed profile may adopt a live account nobody else stores"
    );
    assert_eq!(
        refuse_manual_capture(&profiles, "owner", &blank, true, Some(&live("PUUID-LIVE"))),
        Some(CaptureRefusal::LiveAccountAlreadyOwned),
        "puuid ownership is case-insensitive, like the identity check"
    );
}

#[test]
fn a_detected_identity_still_follows_a_riot_id_rename_of_the_same_account() {
    let mut x = profile("x", "ready", "puuid-x");
    x.label = "name-x#EUW".into();
    let renamed = RiotDetectedIdentity {
        account_name: "new-name".into(),
        account_tag_line: "EUW".into(),
        account_puuid: "puuid-x".into(),
    };

    assert!(apply_detected_identity(&mut x, &renamed));
    assert_eq!(x.account_name, "new-name");
    assert_eq!(x.label, "new-name#EUW");
}

#[test]
fn a_setup_adopts_the_account_signed_in_during_the_setup() {
    // The user signed into A in the setup window, then switched to B
    // before the capture: the new profile is B's.
    let mut pending = profile("s", "setup_pending", "puuid-a");
    assert!(adopt_detected_identity(&mut pending, &live("puuid-b")));
    assert_eq!(pending.account_puuid, "puuid-b");
}

// -- B1 trigger B: target without a snapshot ---------------------------

#[test]
fn switching_to_a_profile_without_a_snapshot_opens_the_login_screen() {
    assert!(clear_live_for_target_without_snapshot(false, "p", "t"));
    // No current profile (a cancelled setup, a forgotten profile): the
    // live session belongs to no profile, it must not become the target's.
    assert!(clear_live_for_target_without_snapshot(false, "", "t"));
    // A restored snapshot already replaced the live session.
    assert!(!clear_live_for_target_without_snapshot(true, "p", "t"));
    // Re-selecting the current profile keeps a login waiting for capture.
    assert!(!clear_live_for_target_without_snapshot(false, "t", "t"));
}

// -- B1 trigger C: removing the current profile ------------------------

fn config_with(profiles: Vec<RiotProfileConfig>, current: &str) -> config::AppConfig {
    let mut cfg = config::AppConfig::default();
    cfg.riot.profiles = profiles;
    cfg.riot.current_profile_id = current.into();
    cfg
}

#[test]
fn removing_the_current_profile_leaves_no_profile_current() {
    // The session still live is the removed profile's (or a cancelled
    // setup's new account). Pointing current at another profile made the
    // next switch back it up into that profile.
    let mut cfg = config_with(vec![profile("first", "ready", "puuid-f")], "pending");
    release_current_profile(&mut cfg, &["pending".to_string()]);
    assert_eq!(cfg.riot.current_profile_id, "");
}

#[test]
fn removing_another_profile_keeps_the_current_one() {
    let mut cfg = config_with(
        vec![
            profile("first", "ready", "puuid-f"),
            profile("second", "ready", "puuid-s"),
        ],
        "second",
    );
    release_current_profile(&mut cfg, &["gone".to_string()]);
    assert_eq!(cfg.riot.current_profile_id, "second");
}

#[test]
fn a_setup_saves_the_session_of_the_account_signed_in() {
    let profiles = vec![
        profile("a", "ready", "puuid-a"),
        profile("b", "ready", "puuid-b"),
        profile("pending", "setup_pending", "puuid-a"),
    ];
    let outgoing = |current: &str, live: Option<RiotDetectedIdentity>| {
        let cfg = config_with(profiles.clone(), current);
        outgoing_profile_id(&cfg, SETUP_BACKUP_STATES, live.as_ref(), None)
    };
    // An earlier setup failed or was cancelled, or A was signed in by hand.
    for current in ["pending", "", "b"] {
        assert_eq!(outgoing(current, Some(live("PUUID-A"))), "a", "{current:?}");
    }
    // Nobody can say, or no profile knows the account: the current one.
    assert_eq!(outgoing("b", None), "b");
    assert_eq!(outgoing("b", Some(live("puuid-new"))), "b");
    assert_eq!(outgoing("", None), "");
}

// -- B4: setup backs up what it is about to clear ----------------------

#[test]
fn setup_backs_up_an_awaiting_capture_session_before_clearing_it() {
    let t = profile("t", "awaiting_capture", "");
    assert_eq!(
        plan_outgoing_backup(Some(&t), SETUP_BACKUP_STATES, true, Some(&live("puuid-t"))),
        OutgoingBackup::Backup {
            adopt_identity: true
        }
    );
    let ready = profile("r", "ready", "puuid-r");
    assert_eq!(
        plan_outgoing_backup(Some(&ready), SETUP_BACKUP_STATES, true, None),
        OutgoingBackup::Backup {
            adopt_identity: false
        }
    );
    // A setup restarted over its own pending profile has nothing saved.
    let pending = profile("s", "setup_pending", "");
    assert_eq!(
        plan_outgoing_backup(Some(&pending), SETUP_BACKUP_STATES, true, None),
        OutgoingBackup::Skip
    );
}

// -- B4: staged snapshot write -----------------------------------------

struct SnapshotFixture {
    root: PathBuf,
    live: PathBuf,
    snapshot: PathBuf,
}

impl SnapshotFixture {
    fn new(tag: &str) -> Self {
        let root = scratch(tag);
        let live = root.join("live");
        let snapshot = root.join("snapshots").join("riot-profile-a");
        fs::create_dir_all(&live).unwrap();
        fs::create_dir_all(&snapshot).unwrap();
        Self {
            root,
            live,
            snapshot,
        }
    }

    fn ctx(&self) -> TempCtx {
        TempCtx {
            root: self.root.clone(),
        }
    }

    /// Every item lives under `live/<snapshot name>`.
    fn live_path(&self) -> impl Fn(&RiotSnapshotItem) -> Result<Option<PathBuf>, String> + '_ {
        move |item| Ok(Some(self.live.join(item.snapshot_name)))
    }

    fn write_old_snapshot(&self) {
        fs::write(
            self.snapshot.join("RiotGamesPrivateSettings.yaml"),
            b"old-good-session",
        )
        .unwrap();
        fs::create_dir_all(self.snapshot.join("Sessions")).unwrap();
        fs::write(self.snapshot.join("Sessions").join("s.json"), b"old").unwrap();
    }

    fn siblings(&self) -> Vec<String> {
        fs::read_dir(self.snapshot.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect()
    }
}

impl Drop for SnapshotFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_failed_backup_keeps_the_previous_snapshot() {
    let fx = SnapshotFixture::new("backup-fails");
    fx.write_old_snapshot();
    // The settings file copies, then Sessions (a file where a directory
    // is expected) fails: the old snapshot used to be gone by then.
    fs::write(
        fx.live.join("RiotGamesPrivateSettings.yaml"),
        b"new-session",
    )
    .unwrap();
    fs::write(fx.live.join("Sessions"), b"not a directory").unwrap();
    let before = backend::entry_count();

    let result = write_snapshot_atomically(&fx.ctx(), &fx.snapshot, &fx.live_path());

    assert!(result.is_err());
    assert_eq!(
        fs::read(fx.snapshot.join("RiotGamesPrivateSettings.yaml")).unwrap(),
        b"old-good-session"
    );
    assert_eq!(
        fs::read(fx.snapshot.join("Sessions").join("s.json")).unwrap(),
        b"old"
    );
    assert_eq!(fx.siblings(), vec!["riot-profile-a".to_string()]);
    assert_eq!(backend::entry_count(), before, "the staged copy leaked");
}

#[test]
fn a_backup_missing_the_required_file_keeps_the_previous_snapshot() {
    let fx = SnapshotFixture::new("backup-missing");
    fx.write_old_snapshot();
    fs::create_dir_all(fx.live.join("Sessions")).unwrap();
    fs::write(fx.live.join("Sessions").join("s.json"), b"new").unwrap();

    let result = write_snapshot_atomically(&fx.ctx(), &fx.snapshot, &fx.live_path());

    assert!(result.is_err());
    assert_eq!(
        fs::read(fx.snapshot.join("RiotGamesPrivateSettings.yaml")).unwrap(),
        b"old-good-session"
    );
    assert_eq!(fx.siblings(), vec!["riot-profile-a".to_string()]);
}

#[test]
fn a_successful_backup_replaces_the_snapshot_and_frees_the_old_one() {
    let fx = SnapshotFixture::new("backup-ok");
    // An encrypted old snapshot, so freeing its entries is observable.
    fs::write(
        fx.live.join("RiotGamesPrivateSettings.yaml"),
        b"old-session",
    )
    .unwrap();
    write_snapshot_atomically(&fx.ctx(), &fx.snapshot, &fx.live_path()).unwrap();
    let after_first = backend::entry_count();

    fs::write(
        fx.live.join("RiotGamesPrivateSettings.yaml"),
        b"new-session",
    )
    .unwrap();
    fs::create_dir_all(fx.live.join("Sessions")).unwrap();
    fs::write(fx.live.join("Sessions").join("s.json"), b"new").unwrap();
    write_snapshot_atomically(&fx.ctx(), &fx.snapshot, &fx.live_path()).unwrap();

    let restored = fx.root.join("restored.yaml");
    decrypted_copy_file(
        &fx.snapshot.join("RiotGamesPrivateSettings.yaml"),
        &restored,
    )
    .unwrap();
    assert_eq!(fs::read(&restored).unwrap(), b"new-session");
    assert!(fx.snapshot.join("Sessions").join("s.json").exists());
    assert_eq!(fx.siblings(), vec!["riot-profile-a".to_string()]);
    // Old file freed, two new files stored.
    assert_eq!(backend::entry_count(), after_first - 1 + 2);
}

#[test]
fn an_interrupted_swap_is_recovered_before_the_next_backup() {
    // A crash between the two renames left the good copy aside and the
    // snapshot dir empty (profile_snapshot_dir recreates it).
    let fx = SnapshotFixture::new("backup-recover");
    let previous = snapshot_sibling(&fx.snapshot, "previous");
    fs::create_dir_all(&previous).unwrap();
    fs::write(previous.join("RiotGamesPrivateSettings.yaml"), b"good").unwrap();

    recover_interrupted_snapshot_swap(&fx.ctx(), &fx.snapshot);

    assert_eq!(
        fs::read(fx.snapshot.join("RiotGamesPrivateSettings.yaml")).unwrap(),
        b"good"
    );
    assert!(!previous.exists());
}

// -- B5: setup launch under the lock, gated poll ------------------------

#[test]
fn the_setup_poll_waits_for_its_own_clean_launch() {
    assert_eq!(
        setup_capture_gate("setup_pending", Some(&SetupLaunch::Running)),
        SetupGate::Wait
    );
    assert_eq!(
        setup_capture_gate("setup_pending", Some(&SetupLaunch::Launched)),
        SetupGate::Observe
    );
    assert_eq!(
        setup_capture_gate("setup_pending", Some(&SetupLaunch::Failed("boom".into()))),
        SetupGate::Failed("boom".into())
    );
    // No launch recorded by this process: the client running is not one
    // the setup cleared, so its session is someone else's.
    assert_eq!(setup_capture_gate("setup_pending", None), SetupGate::Wait);
    // A profile outside setup keeps its manual capture flow.
    assert_eq!(
        setup_capture_gate("awaiting_capture", None),
        SetupGate::Observe
    );
}

fn save_pending_setup(ctx: &TempCtx, profile_id: &str) {
    let cfg = config_with(vec![profile(profile_id, "setup_pending", "")], profile_id);
    config::save_config(ctx, &cfg).unwrap();
}

#[test]
fn the_setup_launch_does_not_touch_the_client_without_the_lock() {
    let root = scratch("launch-contended");
    let ctx = TempCtx { root: root.clone() };
    let profile_id = format!("riot-profile-{}", Uuid::new_v4());
    save_pending_setup(&ctx, &profile_id);
    set_setup_launch(&profile_id, SetupLaunch::Running);

    let held = crate::lock::acquire_exclusive(&ctx, Duration::from_millis(500)).unwrap();
    let ran = std::thread::scope(|s| {
        s.spawn(|| {
            let mut ran = false;
            run_riot_setup_launch(
                &ctx,
                &profile_id,
                "",
                Duration::from_millis(150),
                || {
                    ran = true;
                    Ok(())
                },
                None,
            );
            ran
        })
        .join()
        .unwrap()
    });
    drop(held);

    assert!(!ran, "the client was quit and cleared without the lock");
    assert!(
        matches!(setup_launch(&profile_id), Some(SetupLaunch::Failed(_))),
        "the lock failure was dropped"
    );
    forget_setup_launch(&profile_id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_setup_launch_records_success_and_failure() {
    let root = scratch("launch-outcome");
    let ctx = TempCtx { root: root.clone() };
    let ok_id = format!("riot-profile-{}", Uuid::new_v4());
    save_pending_setup(&ctx, &ok_id);
    set_setup_launch(&ok_id, SetupLaunch::Running);
    run_riot_setup_launch(
        &ctx,
        &ok_id,
        "",
        Duration::from_millis(500),
        || Ok(()),
        None,
    );
    assert_eq!(setup_launch(&ok_id), Some(SetupLaunch::Launched));
    forget_setup_launch(&ok_id);

    let failed_id = format!("riot-profile-{}", Uuid::new_v4());
    save_pending_setup(&ctx, &failed_id);
    set_setup_launch(&failed_id, SetupLaunch::Running);
    run_riot_setup_launch(
        &ctx,
        &failed_id,
        "",
        Duration::from_millis(500),
        || Err(CloseError::AfterClose("Could not remove file".into())),
        None,
    );
    assert_eq!(
        setup_launch(&failed_id),
        Some(SetupLaunch::Failed("Could not remove file".into()))
    );
    forget_setup_launch(&failed_id);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_setup_cancelled_before_its_launch_ran_is_left_alone() {
    let root = scratch("launch-cancelled");
    let ctx = TempCtx { root: root.clone() };
    let profile_id = format!("riot-profile-{}", Uuid::new_v4());
    // Cancel already removed the profile and the launch entry.
    config::save_config(&ctx, &config_with(Vec::new(), "")).unwrap();

    let mut ran = false;
    run_riot_setup_launch(
        &ctx,
        &profile_id,
        "",
        Duration::from_millis(500),
        || {
            ran = true;
            Ok(())
        },
        None,
    );

    assert!(!ran);
    assert_eq!(setup_launch(&profile_id), None);
    let _ = fs::remove_dir_all(&root);
}

// -- A client that outlives the quit fails the operation ------------------

#[test]
fn a_client_that_survives_the_quit_is_an_error() {
    assert_eq!(client_closed_or_error(&[]), Ok(()));
    let error = client_closed_or_error(&["RiotClientServices.exe", "Riot Client.exe"])
        .expect_err("a surviving client must fail the quit");
    assert!(
        error.contains("RiotClientServices.exe, Riot Client.exe"),
        "{error}"
    );
}

#[test]
fn the_in_game_guard_names_the_real_game_processes() {
    // "LeagueofLegends.exe" never matched: the guard let a switch kill the
    // client in the middle of a match.
    assert!(RIOT_GAME_PROCESS_NAMES.contains(&"League of Legends.exe"));
    assert!(!RIOT_GAME_PROCESS_NAMES.contains(&"LeagueofLegends.exe"));
    assert!(RIOT_CLIENT_PROCESS_NAMES.contains(&"Riot Client.exe"));
}

// -- B11: failures after the quit relaunch the client -------------------

#[test]
fn a_failure_after_the_quit_still_relaunches_the_client() {
    let mut launched = 0;
    let result = relaunch_after_quit(Err("backup failed".into()), || {
        launched += 1;
        Ok(())
    });
    assert_eq!(result, Err("backup failed".to_string()));
    assert_eq!(launched, 1);

    let mut launched = 0;
    let result = relaunch_after_quit(Err("backup failed".into()), || {
        launched += 1;
        Err("launch failed".into())
    });
    assert_eq!(result, Err("backup failed".to_string()));
    assert_eq!(launched, 1);

    assert_eq!(
        relaunch_after_quit(Ok(()), || Err("launch failed".into())),
        Err("launch failed".to_string())
    );
    assert_eq!(relaunch_after_quit(Ok(()), || Ok(())), Ok(()));
}

#[test]
fn a_failed_setup_capture_reopens_the_client_and_leaves_the_setup_cancellable() {
    let root = scratch("capture-failed");
    let ctx = TempCtx { root: root.clone() };
    let profile_id = format!("riot-profile-{}", Uuid::new_v4());
    let mut cfg = config_with(vec![profile(&profile_id, "capturing", "")], &profile_id);
    config::save_config(&ctx, &cfg).unwrap();

    let mut launched = 0;
    let error = undo_failed_setup_capture(
        &ctx,
        &mut cfg,
        &profile_id,
        "setup_pending",
        CloseError::AfterClose("backup failed".into()),
        || {
            launched += 1;
            Err("launch failed".into())
        },
    );

    assert_eq!(error, "backup failed");
    assert_eq!(launched, 1);
    // Saved, so the cancel that follows the failed poll removes the profile.
    let saved = config::load_config(&ctx);
    assert_eq!(
        find_profile(&saved, &profile_id).map(|p| p.snapshot_state.as_str()),
        Some("setup_pending")
    );
    let _ = fs::remove_dir_all(&root);
}

// -- Performance: the setup poll logs on change only -------------------

#[test]
fn the_setup_poll_logs_only_when_its_view_changes() {
    let waiting = SetupPollObservation {
        profile_id: "p".into(),
        lockfile: true,
        logged_in: false,
        persist: None,
        settings_ready: false,
        psl_login: false,
        identity: false,
        can_capture: false,
    };
    let mut last = None;
    assert!(observation_changed(&mut last, &waiting));
    assert!(!observation_changed(&mut last, &waiting));
    assert!(!observation_changed(&mut last, &waiting));

    let logged_in = SetupPollObservation {
        logged_in: true,
        ..waiting.clone()
    };
    assert!(observation_changed(&mut last, &logged_in));
    // A new setup logs its first poll even when the view is the same.
    let other_setup = SetupPollObservation {
        profile_id: "q".into(),
        ..logged_in.clone()
    };
    assert!(observation_changed(&mut last, &other_setup));
}

// -- Re-selecting the current profile keeps its live session -------------

/// Points the live Riot files of this thread at `root` until dropped.
struct LiveRoot;

impl LiveRoot {
    fn at(root: &Path) -> Self {
        TEST_LIVE_ROOT.with(|live| *live.borrow_mut() = Some(root.to_path_buf()));
        Self
    }
}

impl Drop for LiveRoot {
    fn drop(&mut self) {
        TEST_LIVE_ROOT.with(|live| *live.borrow_mut() = None);
    }
}

struct SwitchFixture {
    root: PathBuf,
    ctx: TempCtx,
    install: PathBuf,
    settings: PathBuf,
    _live: LiveRoot,
}

impl SwitchFixture {
    /// Profile `id` has a snapshot holding `token-t0`; the live session,
    /// flushed by a client that is now closed, holds `token-t1`.
    fn new(tag: &str, id: &str) -> Self {
        let root = scratch(tag);
        let live = LiveRoot::at(&root.join("live"));
        let install = root.join("install");
        let settings = live_path_for(&RIOT_SNAPSHOT_ITEMS[0], Some(&install))
            .unwrap()
            .unwrap();
        assert!(settings.starts_with(&root), "{settings:?}");
        let fx = Self {
            ctx: TempCtx { root: root.clone() },
            root,
            install,
            settings,
            _live: live,
        };
        fx.write_live("token-t0");
        backup_live_snapshot(&fx.ctx, id, Some(&fx.install)).unwrap();
        fx.write_live("token-t1");
        fx
    }

    fn write_live(&self, token: &str) {
        fs::create_dir_all(self.settings.parent().unwrap()).unwrap();
        fs::write(
            &self.settings,
            format!("private: {token}\nsessions: {{}}\n"),
        )
        .unwrap();
    }

    fn live(&self) -> String {
        fs::read_to_string(&self.settings).unwrap()
    }

    fn snapshot(&self, id: &str) -> String {
        let out = self.root.join("snapshot-check.yaml");
        decrypted_copy_file(
            &profile_snapshot_path(&self.ctx, id)
                .unwrap()
                .join("RiotGamesPrivateSettings.yaml"),
            &out,
        )
        .unwrap();
        fs::read_to_string(&out).unwrap()
    }
}

impl Drop for SwitchFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn reselecting_the_current_profile_never_restores_its_older_snapshot() {
    // A game launched on the current profile A with the client closed. The
    // live tokens (T1) may be A's, rotated after its snapshot (T0), or those
    // of an account B signed in inside the client: nothing can tell them
    // apart, so neither side is overwritten and the game does not start.
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("reselect-closed", id);
    let mut cfg = config_with(vec![profile(id, "ready", "puuid-a")], id);
    let before = find_profile(&cfg, id).unwrap().clone();

    let work = switch_after_quit(&fx.ctx, &mut cfg, id, Some(&fx.install), None).unwrap();

    assert_eq!(work, SwitchWork::KeptUnconfirmed);
    assert!(
        fx.live().contains("token-t1"),
        "T0 replaced T1: {}",
        fx.live()
    );
    assert!(
        fx.snapshot(id).contains("token-t0"),
        "an unconfirmed session overwrote the profile's snapshot"
    );
    let saved = find_profile(&cfg, id).unwrap();
    assert_eq!(saved.snapshot_state, before.snapshot_state);
    assert_eq!(saved.account_puuid, "puuid-a");
    assert_eq!(saved.last_captured_at, before.last_captured_at);
    assert_eq!(cfg.riot.current_profile_id, id);
}

#[test]
fn a_switch_saves_the_live_session_to_the_account_that_owns_it() {
    // A setup that failed was cancelled: no profile is current, the client
    // is still signed in to A.
    let (a, b, c) = ("riot-profile-a", "riot-profile-b", "riot-profile-c");
    let profiles = || {
        vec![
            profile(a, "ready", "puuid-a"),
            profile(b, "ready", "puuid-b"),
            profile(c, "awaiting_capture", "puuid-c"),
        ]
    };
    let fx = SwitchFixture::new("outgoing-none-current", a);
    let mut cfg = config_with(profiles(), "");
    let signed_in = live("puuid-a");
    switch_after_quit(&fx.ctx, &mut cfg, c, Some(&fx.install), Some(&signed_in)).unwrap();
    assert!(
        fx.snapshot(a).contains("token-t1"),
        "the renewed session was dropped: {}",
        fx.snapshot(a)
    );
    assert_eq!(cfg.riot.current_profile_id, c);
    drop(fx);

    // B is current, but the player signed in to A inside the client. The
    // switch back to B saves A's session before it restores B's.
    let fx = SwitchFixture::new("outgoing-other-account", a);
    fx.write_live("token-b0");
    backup_live_snapshot(&fx.ctx, b, Some(&fx.install)).unwrap();
    fx.write_live("token-t1");
    let mut cfg = config_with(profiles(), b);
    let work = switch_after_quit(&fx.ctx, &mut cfg, b, Some(&fx.install), Some(&signed_in));
    assert_eq!(work, Ok(SwitchWork::Switched));
    assert!(
        fx.snapshot(a).contains("token-t1"),
        "the renewed session was dropped: {}",
        fx.snapshot(a)
    );
    assert!(fx.live().contains("token-b0"), "{}", fx.live());
    assert_eq!(cfg.riot.current_profile_id, b);
}

#[test]
fn switching_to_the_account_already_signed_in_keeps_its_live_session() {
    // B is current, but the player signed in to A inside the client, then
    // picks A: its older snapshot must not replace the live tokens.
    let (a, b) = ("riot-profile-a", "riot-profile-b");
    let fx = SwitchFixture::new("target-signed-in", a);
    let mut cfg = config_with(
        vec![
            profile(a, "ready", "puuid-a"),
            profile(b, "ready", "puuid-b"),
        ],
        b,
    );
    let signed_in = live("puuid-a");
    let work = switch_after_quit(&fx.ctx, &mut cfg, a, Some(&fx.install), Some(&signed_in));
    assert_eq!(work, Ok(SwitchWork::Switched));
    assert!(
        fx.live().contains("token-t1"),
        "T0 replaced T1: {}",
        fx.live()
    );
    assert!(fx.snapshot(a).contains("token-t1"), "{}", fx.snapshot(a));
    assert_eq!(cfg.riot.current_profile_id, a);
}

/// Runs `finish_switch` for the current profile `id` with the client closed
/// (no identity before the quit). `answers` are what the reopened client
/// reports, one per poll, the last one repeated. Returns the result and the
/// process events, each launch tagged with the live session it started on.
fn reselect_closed(
    fx: &SwitchFixture,
    id: &str,
    product: &str,
    answers: Vec<Option<RiotDetectedIdentity>>,
) -> (Result<(), String>, Vec<String>) {
    reselect_closed_as(
        fx,
        profile(id, "ready", "puuid-a"),
        product,
        answers,
        Ok(()),
    )
}

/// `reselect_closed` for a given current profile.
fn reselect_closed_as(
    fx: &SwitchFixture,
    current: RiotProfileConfig,
    product: &str,
    answers: Vec<Option<RiotDetectedIdentity>>,
    quit_result: Result<(), CloseError>,
) -> (Result<(), String>, Vec<String>) {
    let id = current.id.clone();
    let mut cfg = config_with(vec![current], &id);
    let events = std::cell::RefCell::new(Vec::new());
    let polls = std::cell::Cell::new(0usize);
    let launch = |product: &str| {
        let token = if fx.live().contains("token-t0") {
            "t0"
        } else {
            "t1"
        };
        events
            .borrow_mut()
            .push(format!("launch {product} on {token}"));
        Ok(())
    };
    let quit = || {
        events.borrow_mut().push("quit".to_string());
        quit_result.clone()
    };
    let identity = || {
        let index = polls.get().min(answers.len() - 1);
        polls.set(polls.get() + 1);
        answers[index].clone()
    };
    let io = SwitchIo {
        launch: &launch,
        quit: &quit,
        identity: &identity,
        wait: Duration::from_millis(200),
        poll: Duration::from_millis(5),
    };
    let result = finish_switch(
        &fx.ctx,
        &mut cfg,
        &id,
        Some(&fx.install),
        None,
        product,
        &io,
    );
    (result, events.into_inner())
}

#[test]
fn switch_result_manual_login_keeps_the_capture_owner_but_no_active_account() {
    let id = "riot-profile-blank";
    let fx = SwitchFixture::new("manual-login", "riot-profile-other");
    let mut cfg = config_with(vec![profile(id, "awaiting_capture", "")], "");
    let launches = std::cell::RefCell::new(Vec::new());
    let io = SwitchIo {
        launch: &|product| {
            launches.borrow_mut().push(product.to_owned());
            Ok(())
        },
        quit: &|| unreachable!(),
        identity: &|| None,
        wait: Duration::ZERO,
        poll: Duration::ZERO,
    };
    let result = finish_switch(
        &fx.ctx,
        &mut cfg,
        id,
        Some(&fx.install),
        None,
        "valorant",
        &io,
    );
    assert_eq!(cfg.riot.current_profile_id, id);
    assert_eq!(visible_current_profile_id(&cfg), "");
    assert_eq!(*launches.borrow(), [RIOT_CLIENT_PRODUCT]);
    assert!(result.unwrap_err().contains("sign in"));
}

#[test]
fn switch_result_no_selection_never_marks_the_first_profile_active() {
    let mut cfg = config_with(vec![profile("first", "ready", "puuid-a")], "");
    assert_eq!(visible_current_profile_id(&cfg), "");
    cfg.riot.current_profile_id = "first".into();
    assert_eq!(visible_current_profile_id(&cfg), "first");
}

#[test]
fn a_confirmed_current_account_gets_its_game_in_the_same_request() {
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("resolve-match", id);

    let (result, events) =
        reselect_closed(&fx, id, "valorant", vec![None, None, Some(live("puuid-a"))]);

    assert_eq!(result, Ok(()));
    assert_eq!(
        events,
        vec!["launch riot-client on t1", "launch valorant on t1"]
    );
    assert!(fx.live().contains("token-t1"));
    assert!(fx.snapshot(id).contains("token-t0"));
}

#[test]
fn another_confirmed_account_is_quit_and_the_profile_restored_before_the_game() {
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("resolve-mismatch", id);

    let (result, events) = reselect_closed(&fx, id, "valorant", vec![Some(live("puuid-b"))]);

    assert_eq!(result, Ok(()));
    assert_eq!(
        events,
        vec!["launch riot-client on t1", "quit", "launch valorant on t0"]
    );
    assert!(
        fx.snapshot(id).contains("token-t0"),
        "the other account's session was saved into the profile"
    );
}

#[test]
fn a_refused_second_quit_relaunches_only_after_a_partial_close() {
    let id = "riot-profile-current";
    let message = league_phase_guard_error(Some("ChampSelect"), "closing Riot Client").unwrap_err();
    for (label, error, expected) in [
        (
            "refused",
            CloseError::Refused(message.clone()),
            vec!["launch riot-client on t1", "quit"],
        ),
        (
            "partly-closed",
            CloseError::AfterClose(message.clone()),
            vec![
                "launch riot-client on t1",
                "quit",
                "launch riot-client on t1",
            ],
        ),
    ] {
        let fx = SwitchFixture::new(label, id);
        let (result, events) = reselect_closed_as(
            &fx,
            profile(id, "ready", "puuid-a"),
            "valorant",
            vec![Some(live("puuid-b"))],
            Err(error),
        );

        assert_eq!(result, Err(message.clone()));
        assert_eq!(events, expected, "{label}");
        assert!(fx.live().contains("token-t1"));
        assert!(fx.snapshot(id).contains("token-t0"));
    }
}

#[test]
fn an_account_never_confirmed_changes_nothing_and_is_an_error() {
    let id = "riot-profile-current";
    for product in ["valorant", RIOT_CLIENT_PRODUCT] {
        let fx = SwitchFixture::new(&format!("resolve-unknown-{product}"), id);

        let (result, events) = reselect_closed(&fx, id, product, vec![None]);

        let error = result.expect_err("an unconfirmed account reported success");
        assert!(error.starts_with(RIOT_ACCOUNT_UNCONFIRMED), "{error}");
        assert_eq!(events, vec!["launch riot-client on t1"], "{product}");
        assert!(fx.live().contains("token-t1"));
        assert!(fx.snapshot(id).contains("token-t0"));
    }
}

#[test]
fn reselecting_the_current_profile_with_its_account_signed_in_keeps_the_session() {
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("reselect-match", id);
    let mut cfg = config_with(vec![profile(id, "ready", "puuid-a")], id);

    let work = switch_after_quit(
        &fx.ctx,
        &mut cfg,
        id,
        Some(&fx.install),
        Some(&live("puuid-a")),
    )
    .unwrap();

    assert_eq!(work, SwitchWork::Switched);
    assert!(fx.live().contains("token-t1"));
    assert!(fx.snapshot(id).contains("token-t1"));
    assert_eq!(find_profile(&cfg, id).unwrap().snapshot_state, "ready");
}

#[test]
fn reselecting_the_current_profile_over_another_account_restores_the_profile() {
    // The live session is proven to be another account's: keeping it would
    // open the game on that account, so the profile's snapshot comes back
    // and the other account's session is not saved into it.
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("reselect-mismatch", id);
    let mut cfg = config_with(vec![profile(id, "ready", "puuid-a")], id);

    let work = switch_after_quit(
        &fx.ctx,
        &mut cfg,
        id,
        Some(&fx.install),
        Some(&live("puuid-b")),
    )
    .unwrap();

    assert_eq!(work, SwitchWork::Switched);
    assert!(fx.live().contains("token-t0"), "{}", fx.live());
    assert!(fx.snapshot(id).contains("token-t0"));
}

// -- A ready profile without a recorded account ---------------------------

#[test]
fn a_ready_profile_without_an_account_never_adopts_the_signed_in_one() {
    // Possible since 1.0.5: a capture could mark a profile ready without a
    // puuid. B is signed in; its tokens must not replace A's snapshot.
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("unrecorded-known", id);
    let mut cfg = config_with(vec![profile(id, "ready", "")], id);

    let error = switch_after_quit(
        &fx.ctx,
        &mut cfg,
        id,
        Some(&fx.install),
        Some(&live("puuid-b")),
    )
    .expect_err("the signed-in account was adopted");

    assert!(error.starts_with(RIOT_PROFILE_WITHOUT_ACCOUNT), "{error}");
    assert!(fx.live().contains("token-t1"));
    assert!(fx.snapshot(id).contains("token-t0"));
    assert_eq!(find_profile(&cfg, id).unwrap().account_puuid, "");
}

#[test]
fn a_ready_profile_without_an_account_is_refused_once_the_client_answers() {
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("unrecorded-closed", id);

    let (result, events) = reselect_closed_as(
        &fx,
        profile(id, "ready", ""),
        "valorant",
        vec![None, Some(live("puuid-b"))],
        Ok(()),
    );

    let error = result.expect_err("the game started on the signed-in account");
    assert!(error.starts_with(RIOT_PROFILE_WITHOUT_ACCOUNT), "{error}");
    assert_eq!(events, vec!["launch riot-client on t1"]);
    assert!(fx.live().contains("token-t1"));
    assert!(fx.snapshot(id).contains("token-t0"));
}

#[test]
fn a_profile_still_being_added_adopts_the_signed_in_account() {
    // No saved session yet: the account signed in is the one being added.
    let id = "riot-profile-current";
    let fx = SwitchFixture::new("unrecorded-adding", id);
    fs::remove_dir_all(profile_snapshot_path(&fx.ctx, id).unwrap()).unwrap();
    let mut cfg = config_with(vec![profile(id, "awaiting_capture", "")], id);

    let work = switch_after_quit(
        &fx.ctx,
        &mut cfg,
        id,
        Some(&fx.install),
        Some(&live("puuid-b")),
    )
    .unwrap();

    assert_eq!(work, SwitchWork::Switched);
    assert!(fx.live().contains("token-t1"));
    assert!(fx.snapshot(id).contains("token-t1"));
    let saved = find_profile(&cfg, id).unwrap();
    assert_eq!(saved.account_puuid, "puuid-b");
    assert_eq!(saved.snapshot_state, "ready");
}

// -- A manual capture needs the profile's account, signed in ---------------

/// A manual capture into the current profile `riot-profile-current`
/// (`puuid-a`), marked "reconnect" and saved with `token-t0`.
struct CaptureFixture {
    fx: SwitchFixture,
    watch: crate::platforms::session_marks::WatchTicket,
}

impl CaptureFixture {
    const ID: &'static str = "riot-profile-current";

    fn new(tag: &str) -> Self {
        use crate::platforms::session_marks::{mark_after_switch, supersede_watch, SessionState};
        let fx = SwitchFixture::new(tag, Self::ID);
        let cfg = config_with(vec![profile(Self::ID, "ready", "puuid-a")], Self::ID);
        config::save_config(&fx.ctx, &cfg).unwrap();
        mark_after_switch(&fx.ctx, "riot", Self::ID, SessionState::Expired).unwrap();
        let watch = supersede_watch(&fx.ctx, "riot");
        Self { fx, watch }
    }

    fn capture(&self, live: Option<&RiotDetectedIdentity>) -> Result<(), String> {
        capture_signed_in_session(&self.fx.ctx, Self::ID, Some(&self.fx.install), live)
    }

    fn marked(&self) -> bool {
        config::load_config(&self.fx.ctx)
            .session_marks
            .get("riot")
            .is_some_and(|marks| marks.contains_key(Self::ID))
    }

    /// The copy, the mark, the profile and the running watch are untouched.
    fn assert_unchanged(&self) {
        assert!(
            self.fx.snapshot(Self::ID).contains("token-t0"),
            "the refused capture replaced the saved session"
        );
        assert!(self.marked(), "the refused capture lifted the mark");
        let cfg = config::load_config(&self.fx.ctx);
        assert_eq!(find_profile(&cfg, Self::ID).unwrap().last_captured_at, None);
        assert!(
            self.watch.is_current(&self.fx.ctx),
            "the refused capture ended the session watch"
        );
    }
}

#[test]
fn a_manual_capture_of_a_signed_out_client_keeps_the_saved_session() {
    let capture = CaptureFixture::new("capture-signed-out");
    // What a client on its login screen leaves on disk.
    fs::write(
        &capture.fx.settings,
        "rso-authenticator:\n    tdid:\n        value: device\n",
    )
    .unwrap();

    for identity in [None, Some(live("puuid-a"))] {
        let error = capture
            .capture(identity.as_ref())
            .expect_err("a session without tokens was captured");
        assert_eq!(error, crate::platforms::RIOT_CAPTURE_SIGN_IN_FIRST);
        capture.assert_unchanged();
    }
}

#[test]
fn a_manual_capture_of_another_account_keeps_the_saved_session() {
    let capture = CaptureFixture::new("capture-other");
    let error = capture
        .capture(Some(&live("puuid-b")))
        .expect_err("another account's session was captured");
    assert!(error.contains("a different account"), "{error}");
    capture.assert_unchanged();
}

#[test]
fn a_manual_capture_needs_a_readable_account_for_a_profile_that_has_one() {
    // The client is closed after another account signed in by hand: the files
    // on disk have tokens, and nothing says whose.
    let capture = CaptureFixture::new("capture-unread");
    let error = capture
        .capture(None)
        .expect_err("a session nobody could attribute was captured");
    assert_eq!(error, crate::platforms::RIOT_CAPTURE_SIGN_IN_FIRST);
    capture.assert_unchanged();

    assert_eq!(capture.capture(Some(&live("PUUID-A"))), Ok(()));
    assert!(capture.fx.snapshot(CaptureFixture::ID).contains("token-t1"));
    assert!(!capture.marked());
}

// -- Opening the client to sign in to an expired profile ----------------

const EXPIRED: &str = "riot-profile-expired";
const SIGNED_IN: &str = "riot-profile-signed-in";

/// The expired profile and the signed-in one, whose live session (`token-t1`)
/// is newer than its saved copy (`token-t0`).
fn reconnect_fixture(tag: &str, current: &str) -> SwitchFixture {
    let fx = SwitchFixture::new(tag, SIGNED_IN);
    let cfg = config_with(
        vec![
            profile(EXPIRED, "ready", "puuid-expired"),
            profile(SIGNED_IN, "ready", "puuid-signed-in"),
        ],
        current,
    );
    config::save_config(&fx.ctx, &cfg).unwrap();
    fx
}

/// Runs `open_login_for_profile` for the expired profile. Returns its result
/// and what it did to the client.
fn open_login(
    fx: &SwitchFixture,
    signed_in: Option<RiotDetectedIdentity>,
    guard: Result<(), String>,
    quit: Result<(), CloseError>,
) -> (Result<(), String>, Vec<String>) {
    let events = std::cell::RefCell::new(Vec::new());
    let note = |event: String| events.borrow_mut().push(event);
    let result = open_login_for_profile(
        &fx.ctx,
        EXPIRED,
        Some(&fx.install),
        signed_in.as_ref(),
        &|| {
            note("guard".into());
            guard.clone()
        },
        &SwitchIo {
            launch: &|product| {
                note(format!("launch {product}"));
                Ok(())
            },
            quit: &|| {
                note("quit".into());
                quit.clone()
            },
            identity: &|| None,
            wait: Duration::ZERO,
            poll: Duration::ZERO,
        },
    );
    (result, events.into_inner())
}

#[test]
fn opening_the_login_of_another_profile_saves_the_signed_in_account_first() {
    // The client is closed, or it names the account signed in.
    for (tag, signed_in, current) in [
        ("login-closed", None, SIGNED_IN),
        ("login-named", Some(live("puuid-signed-in")), SIGNED_IN),
        ("login-by-hand", Some(live("puuid-signed-in")), EXPIRED),
    ] {
        let fx = reconnect_fixture(tag, current);
        let (result, events) = open_login(&fx, signed_in, Ok(()), Ok(()));

        assert_eq!(result, Ok(()), "{tag}");
        assert!(
            fx.snapshot(SIGNED_IN).contains("token-t1"),
            "{tag}: the signed-in account kept an old copy: {}",
            fx.snapshot(SIGNED_IN)
        );
        assert_eq!(events, ["guard", "quit", "launch riot-client"], "{tag}");
        assert_eq!(
            riot_settings_file_ready(Some(&fx.install)),
            Ok(false),
            "{tag}: the client would open on the previous account"
        );
        let cfg = config::load_config(&fx.ctx);
        assert_eq!(cfg.riot.current_profile_id, EXPIRED, "{tag}");
        let state = |id: &str| find_profile(&cfg, id).unwrap().snapshot_state.clone();
        assert_eq!(
            (state(EXPIRED), state(SIGNED_IN)),
            ("ready".into(), "ready".into())
        );
        assert!(find_profile(&cfg, SIGNED_IN)
            .unwrap()
            .last_captured_at
            .is_some());
        assert_eq!(find_profile(&cfg, EXPIRED).unwrap().last_captured_at, None);
    }
}

#[test]
fn a_login_that_could_not_open_leaves_the_signed_in_account_in_place() {
    let refusal = league_phase_guard_error(Some("ChampSelect"), "closing Riot Client").unwrap_err();
    for (tag, guard, quit, break_backup, expected) in [
        (
            "login-in-game",
            Err(refusal.clone()),
            Ok(()),
            false,
            vec!["guard"],
        ),
        (
            "login-refused",
            Ok(()),
            Err(CloseError::Refused(refusal.clone())),
            false,
            vec!["guard", "quit"],
        ),
        (
            "login-not-closed",
            Ok(()),
            Err(CloseError::AfterClose("still running".into())),
            false,
            vec!["guard", "quit", "launch riot-client"],
        ),
        (
            "login-not-saved",
            Ok(()),
            Ok(()),
            true,
            vec!["guard", "quit", "launch riot-client"],
        ),
    ] {
        let fx = reconnect_fixture(tag, SIGNED_IN);
        if break_backup {
            // A file where the backup expects a directory.
            let sessions = RIOT_SNAPSHOT_ITEMS
                .iter()
                .find(|item| item.snapshot_name == "Sessions")
                .and_then(|item| live_path_for(item, Some(&fx.install)).unwrap())
                .unwrap();
            fs::create_dir_all(sessions.parent().unwrap()).unwrap();
            fs::write(sessions, b"not a directory").unwrap();
        }
        let (result, events) = open_login(&fx, Some(live("puuid-signed-in")), guard, quit);

        assert!(result.is_err(), "{tag}");
        assert_eq!(events, expected, "{tag}");
        assert!(fx.live().contains("token-t1"), "{tag}: {}", fx.live());
        assert!(fx.snapshot(SIGNED_IN).contains("token-t0"), "{tag}");
        assert_eq!(
            config::load_config(&fx.ctx).riot.current_profile_id,
            SIGNED_IN,
            "{tag}"
        );
    }
}

#[test]
fn opening_the_login_of_the_current_profile_with_nobody_named_only_starts_the_client() {
    let fx = reconnect_fixture("login-current", EXPIRED);
    let (result, events) = open_login(&fx, None, Err("in a game".into()), Ok(()));
    assert_eq!(result, Ok(()));
    assert_eq!(events, ["launch riot-client"]);
    assert!(fx.live().contains("token-t1"));
    assert_eq!(
        config::load_config(&fx.ctx).riot.current_profile_id,
        EXPIRED
    );
}

#[test]
fn opening_the_login_of_the_account_already_signed_in_makes_it_current() {
    // Signed in by hand while another profile is current; or a second profile
    // of the same account is the current one.
    for (tag, puuid) in [
        ("login-already", "puuid-expired"),
        ("login-twin", "puuid-signed-in"),
    ] {
        let fx = reconnect_fixture(tag, SIGNED_IN);
        config::update_config(&fx.ctx, |cfg| {
            find_profile_mut(cfg, EXPIRED).unwrap().account_puuid = puuid.into();
        })
        .unwrap();
        let (result, events) = open_login(&fx, Some(live(puuid)), Err("in a game".into()), Ok(()));

        assert_eq!(result, Ok(()), "{tag}");
        assert_eq!(events, ["launch riot-client"], "{tag}");
        assert!(fx.live().contains("token-t1"), "{tag}: {}", fx.live());
        let cfg = config::load_config(&fx.ctx);
        assert_eq!(cfg.riot.current_profile_id, EXPIRED, "{tag}");
        assert!(
            fx.snapshot(EXPIRED).contains("token-t1"),
            "{tag}: the live session was not saved to its profile"
        );
        assert!(fx.snapshot(SIGNED_IN).contains("token-t0"), "{tag}");
    }
}

#[test]
fn switching_to_a_second_profile_of_the_signed_in_account_keeps_its_live_session() {
    // The expired profile's account was added again: both have its PUUID.
    let (old, twin, other) = ("riot-profile-old", "riot-profile-twin", "riot-profile-x");
    let fx = SwitchFixture::new("target-twin", twin);
    let mut cfg = config_with(
        vec![
            profile(old, "ready", "puuid-a"),
            profile(twin, "ready", "puuid-a"),
            profile(other, "ready", "puuid-x"),
        ],
        other,
    );
    let signed_in = live("puuid-a");
    let work = switch_after_quit(&fx.ctx, &mut cfg, twin, Some(&fx.install), Some(&signed_in));
    assert_eq!(work, Ok(SwitchWork::Switched));
    assert!(
        fx.live().contains("token-t1"),
        "T0 replaced T1: {}",
        fx.live()
    );
    assert!(fx.snapshot(twin).contains("token-t1"));
    assert_eq!(cfg.riot.current_profile_id, twin);
}

// -- A closed client: its settings file names the account signed in -------

const OTHER: &str = "riot-profile-other";
/// Synthetic PUUIDs, shaped like Riot's.
const EXPIRED_PUUID: &str = "00000000-0000-5000-8000-0000000000a0";
const SIGNED_IN_PUUID: &str = "00000000-0000-5000-8000-0000000000b0";
const OTHER_PUUID: &str = "00000000-0000-5000-8000-0000000000c0";
const UNKNOWN_PUUID: &str = "00000000-0000-5000-8000-0000000000d0";
/// A creation time whose restore window ended long ago.
const LONG_AGO: u64 = 1_500_000_000_000;

/// An unsigned ID token with `claims` as its payload.
fn id_token(claims: &str) -> String {
    use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
    let part = |json: &str| BASE64_URL_SAFE_NO_PAD.encode(json);
    format!(
        "{}.{}.c3ludGhldGlj",
        part(r#"{"alg":"none"}"#),
        part(claims)
    )
}

/// A settings file of the current client: the session `token`, created at
/// `created` (Unix ms), and its `id_token`. Synthetic values.
fn psl_file(created: u64, token: &str, id_token: &str) -> String {
    format!(
        "\
psl:
  authorization:
    riot-client:
      claims: []
      id_token: {id_token}
      last_token_creation_time: {created}
      max_duration_between_restores: 39169575
      refresh_token: {token}
riot-login:
  persist: null
"
    )
}

/// Three saved profiles: the current one, `EXPIRED` (`token-a0`, created at
/// `saved_at`, marked as expired or not), `SIGNED_IN` (`token-t0`) and `OTHER`
/// (`token-c0`). The client is closed; the session it left, `token-t1`, is the
/// one of `owner`.
fn closed_client(
    tag: &str,
    owner: &str,
    marked: bool,
    saved_at: u64,
) -> (SwitchFixture, config::AppConfig) {
    use crate::platforms::session_marks::{set_mark_in, SessionMark};
    let fx = reconnect_fixture(tag, EXPIRED);
    let now = crate::platforms::now_unix_ms();
    let session = |created: u64, token: &str, puuid: &str| {
        let claims = format!(r#"{{"sub":"{puuid}"}}"#);
        fs::write(&fx.settings, psl_file(created, token, &id_token(&claims))).unwrap();
    };
    session(saved_at, "token-a0", EXPIRED_PUUID);
    backup_live_snapshot(&fx.ctx, EXPIRED, Some(&fx.install)).unwrap();
    session(now, "token-c0", OTHER_PUUID);
    backup_live_snapshot(&fx.ctx, OTHER, Some(&fx.install)).unwrap();
    session(now, "token-t1", owner);

    let mut cfg = config_with(
        vec![
            profile(EXPIRED, "ready", EXPIRED_PUUID),
            profile(SIGNED_IN, "ready", SIGNED_IN_PUUID),
            profile(OTHER, "ready", OTHER_PUUID),
        ],
        EXPIRED,
    );
    if marked {
        set_mark_in(&mut cfg, "riot", EXPIRED, SessionMark::default());
    }
    config::save_config(&fx.ctx, &cfg).unwrap();
    (fx, cfg)
}

/// A switch to `target`, then a new account setup, each run on its own
/// `closed_client`. `check` gets the state each one leaves.
fn leave_closed_client(
    tag: &str,
    target: &str,
    client: impl Fn(&str) -> (SwitchFixture, config::AppConfig),
    check: impl Fn(&str, &SwitchFixture, &config::AppConfig),
) {
    let (fx, mut cfg) = client(&format!("{tag}-switch"));
    let owner = outgoing_identity(None, Some(&fx.install));
    let work = switch_after_quit(&fx.ctx, &mut cfg, target, Some(&fx.install), owner.as_ref());
    assert_eq!(work, Ok(SwitchWork::Switched), "{tag}");
    assert_eq!(cfg.riot.current_profile_id, target, "{tag}");
    check("switch", &fx, &cfg);
    drop(fx);

    let (fx, mut cfg) = client(&format!("{tag}-setup"));
    let owner = outgoing_identity(None, Some(&fx.install));
    let outgoing = outgoing_profile_id(&cfg, SETUP_BACKUP_STATES, owner.as_ref(), None);
    backup_before_setup(&fx.ctx, &mut cfg, &outgoing, Some(&fx.install), owner).unwrap();
    check("setup", &fx, &cfg);
}

fn is_marked(cfg: &config::AppConfig) -> bool {
    let marks = cfg.session_marks.get("riot");
    marks.is_some_and(|marks| marks.contains_key(EXPIRED))
}

#[test]
fn a_closed_client_saves_the_new_login_of_an_expired_profile() {
    // The sign-in ended after the watch marked the profile; or its saved copy
    // is past its window while the client kept renewing the live session.
    let now = crate::platforms::now_unix_ms();
    for (tag, marked, saved_at) in [("late-login", true, now), ("renewed", false, LONG_AGO)] {
        leave_closed_client(
            tag,
            SIGNED_IN,
            |tag| closed_client(tag, EXPIRED_PUUID, marked, saved_at),
            |step, fx, cfg| {
                assert!(
                    fx.snapshot(EXPIRED).contains("token-t1"),
                    "{tag}, {step}: the good session was not saved"
                );
                assert!(!is_marked(cfg), "{tag}, {step}: still marked as expired");
                assert!(fx.snapshot(SIGNED_IN).contains("token-t0"), "{tag}, {step}");
                let saved = find_profile(cfg, EXPIRED).unwrap();
                assert_eq!(
                    current_account_alias(saved),
                    "name-riot-profile-expired#EUW",
                    "{tag}, {step}: a token without a name erased the profile's"
                );
            },
        );
    }
}

#[test]
fn a_closed_client_saves_another_account_to_its_own_profile() {
    // A reconnect of the expired profile was given up, then another account
    // was signed in by hand and the client closed.
    let now = crate::platforms::now_unix_ms();
    let client = |tag: &str| closed_client(tag, SIGNED_IN_PUUID, true, now);
    let check = |step: &str, fx: &SwitchFixture, cfg: &config::AppConfig| {
        assert!(
            fx.snapshot(SIGNED_IN).contains("token-t1"),
            "{step}: the session was not saved to its account"
        );
        assert!(
            fx.snapshot(EXPIRED).contains("token-a0"),
            "{step}: another account's session replaced the copy"
        );
        assert!(is_marked(cfg), "{step}: the mark was lifted");
    };
    leave_closed_client("given-up", OTHER, client, check);

    // The same, then the reconnect again.
    let (fx, _) = client("given-up-reconnect");
    let owner = outgoing_identity(None, Some(&fx.install));
    let (result, events) = open_login(&fx, owner, Ok(()), Ok(()));
    assert_eq!(result, Ok(()));
    assert_eq!(events, ["guard", "quit", "launch riot-client"]);
    check("reconnect", &fx, &config::load_config(&fx.ctx));
    assert_eq!(riot_settings_file_ready(Some(&fx.install)), Ok(false));
}

#[test]
fn a_closed_client_on_an_unknown_account_overwrites_no_copy() {
    let now = crate::platforms::now_unix_ms();
    leave_closed_client(
        "unknown-account",
        SIGNED_IN,
        |tag| closed_client(tag, UNKNOWN_PUUID, false, now),
        |step, fx, cfg| {
            for (id, token) in [
                (EXPIRED, "token-a0"),
                (SIGNED_IN, "token-t0"),
                (OTHER, "token-c0"),
            ] {
                assert!(
                    fx.snapshot(id).contains(token),
                    "{step}: the unknown account replaced the copy of {id}"
                );
            }
            assert_eq!(cfg.riot.profiles.len(), 3, "{step}");
        },
    );
}

#[test]
fn a_session_no_file_can_name_is_saved_to_the_current_profile() {
    // An older client writes no ID token.
    let now = crate::platforms::now_unix_ms();
    leave_closed_client(
        "older-client",
        SIGNED_IN,
        |tag| {
            let (fx, cfg) = closed_client(tag, EXPIRED_PUUID, true, now);
            fx.write_live("token-t1");
            assert!(outgoing_identity(None, Some(&fx.install)).is_none());
            (fx, cfg)
        },
        |step, fx, cfg| {
            assert!(fx.snapshot(EXPIRED).contains("token-t1"), "{step}");
            assert!(!is_marked(cfg), "{step}");
        },
    );
}

#[test]
fn the_settings_file_only_names_a_session_the_client_does_not() {
    let now = crate::platforms::now_unix_ms();
    let (fx, _) = closed_client("name-order", SIGNED_IN_PUUID, false, now);
    let puuid = |client: Option<RiotDetectedIdentity>| {
        outgoing_identity(client, Some(&fx.install)).map(|identity| identity.account_puuid)
    };
    assert_eq!(puuid(None).as_deref(), Some(SIGNED_IN_PUUID));
    assert_eq!(
        puuid(Some(live(OTHER_PUUID))).as_deref(),
        Some(OTHER_PUUID),
        "the running client knows best"
    );
    // The client gave a name but no PUUID: it proves nothing.
    assert_eq!(puuid(Some(live(""))).as_deref(), Some(SIGNED_IN_PUUID));

    fs::remove_file(&fx.settings).unwrap();
    assert_eq!(puuid(None), None);
    assert_eq!(puuid(Some(live(""))).as_deref(), Some(""));
}

#[test]
fn the_account_of_a_settings_file_is_read_from_its_id_token() {
    let named = format!(
        r#"{{"sub":"{EXPIRED_PUUID}","acct":{{"game_name":"Synthetic","tag_line":"TEST"}}}}"#
    );
    let read = |token: &str| {
        settings_file_identity(&psl_file(LONG_AGO, "token-t1", token)).map(|identity| {
            (
                identity.account_puuid,
                identity.account_name,
                identity.account_tag_line,
            )
        })
    };
    let expected = Some((EXPIRED_PUUID.into(), "Synthetic".into(), "TEST".into()));
    assert_eq!(read(&id_token(&named)), expected);
    assert_eq!(read(&format!("\"{}\"", id_token(&named))), expected);
    let bare = format!(r#"{{"sub":"{EXPIRED_PUUID}"}}"#);
    let nameless = Some((EXPIRED_PUUID.into(), String::new(), String::new()));
    assert_eq!(read(&id_token(&bare)), nameless);

    for broken in [
        "''",
        "synthetic-id-token",
        "one.two",
        "one.%%%.three",
        &id_token("not json"),
        &id_token("{}"),
        &id_token(r#"{"sub":7}"#),
        &id_token(r#"{"sub":"not-a-puuid"}"#),
    ] {
        assert_eq!(read(broken), None, "{broken}");
    }

    let file = psl_file(LONG_AGO, "token-t1", &id_token(&named));
    let without: String = file
        .lines()
        .filter(|line| !line.contains("id_token"))
        .map(|line| format!("{line}\n"))
        .collect();
    let elsewhere = file.replace("    riot-client:", "    league:");
    for contents in [without.as_str(), elsewhere.as_str(), ""] {
        assert!(settings_file_identity(contents).is_none(), "{contents}");
    }
}
