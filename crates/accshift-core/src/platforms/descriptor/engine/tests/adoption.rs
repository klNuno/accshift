//! A live session nobody tracks: kept before anything replaces it, unless the
//! user asked for it to be forgotten.
#![cfg(windows)]

use super::*;

const OTHER: &str = "876543210987654321";
const TARGET: &str = "111111111111111111";

/// `SNOWFLAKE` in place and tracked, `TARGET` captured, then a sign-in to
/// `OTHER` from inside the launcher.
fn drifted(root: &Path) -> (DescriptorService, AppCtx, PathBuf) {
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx {
        root: root.to_path_buf(),
    });
    let service = hook_service(&live);
    for id in [TARGET, SNOWFLAKE] {
        seed_store(&live, id, None);
        service.save_snapshot(&*ctx, id).unwrap();
        config_bridge::touch_account(&*ctx, "discord", id, 1).unwrap();
    }
    config_bridge::set_current_account(&*ctx, "discord", SNOWFLAKE).unwrap();
    seed_store(&live, OTHER, Some("other-user"));
    (service, ctx, live)
}

fn listed(service: &DescriptorService, ctx: &AppCtx) -> Vec<(String, String)> {
    service
        .read_accounts(&**ctx)
        .unwrap()
        .into_iter()
        .map(|account| (account.account_id, account.label))
        .collect()
}

#[test]
fn a_switch_keeps_the_session_of_an_account_nobody_tracks() {
    let _config = config_guard();
    let root = scratch("adopt-on-switch");
    let (service, ctx, live) = drifted(&root);

    service.switch(&*ctx, TARGET).unwrap();
    assert!(
        service.has_snapshot(&*ctx, OTHER),
        "the untracked session was replaced with no copy kept"
    );
    assert!(listed(&service, &ctx).contains(&(OTHER.to_string(), "other-user".to_string())));
    assert_eq!(service.read_identity(&*ctx).as_deref(), Some(TARGET));

    service.switch(&*ctx, OTHER).unwrap();
    assert_eq!(service.read_identity(&*ctx).as_deref(), Some(OTHER));
    assert!(live.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_switch_stops_when_the_untracked_account_cannot_be_listed() {
    let _config = config_guard();
    let root = scratch("adopt-not-listed");
    let (service, ctx, live) = drifted(&root);

    let config = crate::storage::portable_config_path(&*ctx).unwrap();
    let blocked = crate::storage::block_temp_file(&config);
    let captured = service.capture_current_account(&*ctx);
    drop(blocked);
    assert!(
        captured.is_err(),
        "nothing on screen would lead to the captured session"
    );
    assert_eq!(service.read_identity(&*ctx).as_deref(), Some(OTHER));
    assert!(live.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_switch_keeps_an_untracked_session_when_no_account_is_recorded() {
    let _config = config_guard();
    let root = scratch("adopt-no-marker");
    let (service, ctx, _) = drifted(&root);
    config_bridge::set_current_account(&*ctx, "discord", "").unwrap();

    service.switch(&*ctx, TARGET).unwrap();
    assert!(service.has_snapshot(&*ctx, OTHER));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn adding_an_account_adopts_an_untracked_session_beside_a_recorded_one() {
    let _config = config_guard();
    let root = scratch("adopt-beside");
    let (service, ctx, _) = drifted(&root);

    let status = service.begin_setup(ctx.clone(), Value::Null).unwrap();
    assert_eq!(
        (status.state.as_str(), status.account_id.as_str()),
        ("ready", OTHER)
    );
    assert_eq!(
        config_bridge::current_account(&*ctx, "discord").as_deref(),
        Some(OTHER)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_forgotten_account_is_never_adopted_and_can_sign_back_in() {
    let _config = config_guard();
    let root = scratch("adopt-forgotten");
    let (service, ctx, live) = drifted(&root);
    config_bridge::touch_account(&*ctx, "discord", OTHER, 2).unwrap();
    service.forget(&*ctx, OTHER).unwrap();

    service.capture_current_account(&*ctx).unwrap();
    assert!(!service.snapshot_root(&*ctx, OTHER).unwrap().exists());
    assert_eq!(listed(&service, &ctx).len(), 2);

    let status = service.begin_setup(ctx.clone(), Value::Null).unwrap();
    assert_eq!(status.state, "waiting_for_client");
    assert!(!live.join("Local Storage").join("leveldb").exists());

    // Signing back in to it is how the user takes it back.
    seed_store(&live, OTHER, None);
    let status = service.setup_status(&*ctx, &status.setup_id).unwrap();
    assert_eq!(
        (status.state.as_str(), status.account_id.as_str()),
        ("ready", OTHER)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_account_stored_under_an_id_we_minted_is_not_added_a_second_time() {
    // Accounts added before the engine could read an id keep an opaque one.
    const MINTED: &str = "0123456789abcdef0123456789abcdef";
    let _config = config_guard();
    let root = scratch("adopt-minted");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = hook_service(&live);
    seed_store(&live, SNOWFLAKE, None);
    service.save_snapshot(&*ctx, MINTED).unwrap();
    config_bridge::touch_account(&*ctx, "discord", MINTED, 1).unwrap();
    config_bridge::set_current_account(&*ctx, "discord", MINTED).unwrap();

    seed_store(&live, SNOWFLAKE, Some("sample-user"));
    service.capture_current_account(&*ctx).unwrap();
    let kept = listed(&service, &ctx);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].0, MINTED);
    let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
    assert_eq!(started.state, "waiting_for_client");

    // Signing back in to it adds nobody either.
    seed_store(&live, SNOWFLAKE, Some("sample-user"));
    let status = service.setup_status(&*ctx, &started.setup_id).unwrap();
    let kept = listed(&service, &ctx);
    assert_eq!(
        (status.state.as_str(), kept.len()),
        ("waiting_for_client", 1)
    );

    // The decrypted copy the comparison reads never stays on disk.
    let left = fs::read_dir(crate::storage::platform_snapshots_dir(&*ctx, "discord").unwrap())
        .unwrap()
        .count();
    assert_eq!(left, 1);
    let _ = fs::remove_dir_all(&root);
}

// Regression: only the account signed in at the start was known by its real
// id, so signing in to another one listed it twice.
#[test]
fn signing_in_to_another_account_stored_under_a_minted_id_adds_nobody() {
    const MINTED: &str = "0123456789abcdef0123456789abcdef";
    let _config = config_guard();
    let root = scratch("add-minted");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = hook_service(&live);
    for (stored, session) in [(MINTED, OTHER), (SNOWFLAKE, SNOWFLAKE)] {
        seed_store(&live, session, None);
        service.save_snapshot(&*ctx, stored).unwrap();
        config_bridge::touch_account(&*ctx, "discord", stored, 1).unwrap();
    }
    config_bridge::set_current_account(&*ctx, "discord", SNOWFLAKE).unwrap();

    let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
    seed_store(&live, OTHER, None);
    let status = service.setup_status(&*ctx, &started.setup_id).unwrap();
    assert_eq!(
        (status.state.as_str(), listed(&service, &ctx).len()),
        ("waiting_for_client", 2)
    );
    let _ = fs::remove_dir_all(&root);
}

// Regression: the capture was the only link between the opaque id and the
// real one, so forgetting it brought the account back at the next switch.
#[test]
fn an_account_forgotten_under_an_id_we_minted_stays_forgotten() {
    const MINTED: &str = "0123456789abcdef0123456789abcdef";
    let _config = config_guard();
    let root = scratch("forget-minted");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = hook_service(&live);
    for (id, stored) in [(TARGET, TARGET), (SNOWFLAKE, MINTED)] {
        seed_store(&live, id, None);
        service.save_snapshot(&*ctx, stored).unwrap();
        config_bridge::touch_account(&*ctx, "discord", stored, 1).unwrap();
    }
    config_bridge::set_current_account(&*ctx, "discord", MINTED).unwrap();

    service.forget(&*ctx, MINTED).unwrap();
    service.switch(&*ctx, TARGET).unwrap();
    let kept = listed(&service, &ctx);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(!service.has_snapshot(&*ctx, SNOWFLAKE));
    let _ = fs::remove_dir_all(&root);
}

/// These launchers leave as much when nobody is signed in: a store with no id,
/// or an id in a log. An add goes on, and lists nobody.
#[test]
fn an_add_goes_on_where_an_id_or_a_store_proves_no_session() {
    let _config = config_guard();
    let root = scratch("adopt-no-proof");
    let ctx = TempCtx { root: root.clone() };
    let live = root.join("chat");
    let store = live.join("Local Storage").join("leveldb");
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("000003.log"), b"theme dark").unwrap();
    let chat = hook_service(&live);
    assert_eq!(chat.begin(&ctx).unwrap().state, "waiting_for_client");
    assert!(chat.read_accounts(&ctx).unwrap().is_empty());
    assert!(!store.exists());

    let live = root.join("log");
    write_log(&live, UUID_ONE, Duration::ZERO);
    let logged = log_service(&live);
    assert_eq!(logged.begin(&ctx).unwrap().state, "waiting_for_client");
    assert!(!logged.snapshot_root(&ctx, UUID_ONE).unwrap().exists());
}
