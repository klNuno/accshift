//! What counts as a capture, and what a capture that fails leaves behind.
#![cfg(windows)]

use super::*;
use std::os::windows::fs::OpenOptionsExt;

/// Opens a file the way a launcher holds its session: nobody else reads it.
pub(super) fn hold(path: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[test]
fn a_capture_folder_without_a_session_is_not_restorable() {
    let _config = config_guard();
    let root = scratch("empty-capture");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    seed_live_session(&live, b"account-one");
    // The folder 2.0.3 left behind when a first capture failed.
    fs::create_dir_all(service.snapshot_root(&ctx, "bbbb2222").unwrap()).unwrap();

    let result = service.switch(&ctx, "bbbb2222");
    assert!(
        result
            .as_ref()
            .is_err_and(|error| error.starts_with("No auth snapshot found")),
        "switching to an empty capture returned {result:?}"
    );
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"account-one");
    assert!(!service.has_snapshot(&ctx, "bbbb2222"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_first_capture_that_fails_removes_what_it_created() {
    let _config = config_guard();
    let root = scratch("failed-first-capture");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    seed_live_session(&live, b"account-one");

    let held = hold(&live.join("auth").join("nested").join("token.bin"));
    assert!(service.save_snapshot(&ctx, "aaaa1111").is_err());
    drop(held);
    assert!(
        !service.snapshot_root(&ctx, "aaaa1111").unwrap().exists(),
        "the failed capture left a folder"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_capture_that_fails_halfway_keeps_the_whole_previous_one() {
    let _config = config_guard();
    let root = scratch("halfway-capture");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    seed_live_session(&live, b"first");
    service.save_snapshot(&ctx, "aaaa1111").unwrap();

    seed_live_session(&live, b"second");
    let held = hold(&live.join("auth").join("nested").join("token.bin"));
    assert!(service.save_snapshot(&ctx, "aaaa1111").is_err());
    drop(held);
    let stored = service
        .snapshot_root(&ctx, "aaaa1111")
        .unwrap()
        .join("session.json");
    assert_eq!(
        String::from_utf8(read_decrypted_bytes(&stored).unwrap()).unwrap(),
        "first",
        "the capture mixes two moments"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_empty_session_file_is_not_a_session() {
    let _config = config_guard();
    let root = scratch("empty-marker");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    seed_live_session(&live, b"");

    service.save_snapshot(&ctx, "aaaa1111").unwrap();
    assert!(!service.has_snapshot(&ctx, "aaaa1111"));
    let _ = fs::remove_dir_all(&root);
}
