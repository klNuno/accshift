//! What adding an account and switching remove from the live state.

use super::*;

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

    // Read by another program that lets nobody delete it: the capture works,
    // the deletion does not.
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(live.join("auth").join("nested").join("token.bin"))
            .unwrap()
    };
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
