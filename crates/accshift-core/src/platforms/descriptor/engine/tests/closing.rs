//! A launcher that refuses to close stops the operation before it writes.
#![cfg(windows)]

use super::*;
use crate::error::PlatformErrorKind;

fn refuse(service: &DescriptorService, name: &str) {
    *service.probes.stuck.lock().unwrap() = vec![name.to_string()];
}

/// `aaaa1111` signed in, `bbbb2222` captured.
fn two_accounts(root: &Path, json: &str) -> (DescriptorService, AppCtx, PathBuf) {
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx {
        root: root.to_path_buf(),
    });
    let service = DescriptorService::new(
        Descriptor::parse("test", json).unwrap(),
        DescriptorOrigin::Embedded,
    );
    for (id, marker) in [
        ("bbbb2222", &b"account-two"[..]),
        ("aaaa1111", b"account-one"),
    ] {
        seed_live_session(&live, marker);
        service.save_snapshot(&*ctx, id).unwrap();
        config_bridge::touch_account(&*ctx, "gog", id, 1).unwrap();
    }
    config_bridge::set_current_account(&*ctx, "gog", "aaaa1111").unwrap();
    (service, ctx, live)
}

fn unchanged(ctx: &AppCtx, live: &Path) {
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"account-one");
    assert!(live.join("auth").join("nested").join("token.bin").exists());
    assert_eq!(
        config_bridge::current_account(&**ctx, "gog").as_deref(),
        Some("aaaa1111")
    );
}

#[test]
fn a_launcher_that_stays_open_stops_the_switch_before_it_writes() {
    let _config = config_guard();
    let root = scratch("stuck-switch");
    let live = root.join("live");
    for before_capture in [false, true] {
        let json = if before_capture {
            fixture(&live).replace(
                r#""processes": ["nothing-here.exe"]"#,
                r#""processes": ["nothing-here.exe"], "beforeCapture": true"#,
            )
        } else {
            fixture(&live)
        };
        let (service, ctx, live) = two_accounts(&root, &json);
        refuse(&service, "nothing-here.exe");

        let error = service
            .switch_account(ctx.clone(), "bbbb2222", Value::Null)
            .expect_err("the switch went on under a running launcher");
        assert_eq!(error.kind, PlatformErrorKind::ClientRunning);
        assert_eq!(
            error.message,
            "Test Launcher is still running and could not be closed (nothing-here.exe). Close it, then try again."
        );
        unchanged(&ctx, &live);
        // It never closed, so starting it again would only raise its window.
        assert_eq!(launches(&service), 0);
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_launcher_that_stays_open_stops_an_added_account_before_it_clears() {
    let _config = config_guard();
    let root = scratch("stuck-setup");
    let live = root.join("live");
    let (service, ctx, live) = two_accounts(&root, &fixture(&live));
    refuse(&service, "nothing-here.exe");

    let result = service.begin_setup(ctx.clone(), Value::Null);
    assert!(result.is_err(), "{result:?}");
    unchanged(&ctx, &live);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_helper_that_stays_open_leaves_the_launcher_started_again() {
    let _config = config_guard();
    let root = scratch("stuck-helper");
    let live = root.join("live");
    let (service, ctx, live) = two_accounts(&root, &fixture(&live));
    refuse(&service, "helper.exe");

    // It was not open: nothing to start again.
    assert!(service.switch(&*ctx, "bbbb2222").is_err());
    assert_eq!(launches(&service), 0);
    *service.probes.open.lock().unwrap() = Some("nothing-here.exe".to_string());
    assert!(service.switch(&*ctx, "bbbb2222").is_err());
    unchanged(&ctx, &live);
    assert_eq!(launches(&service), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_session_file_that_cannot_be_replaced_leaves_everything_as_it_was() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;

    let _config = config_guard();
    let root = scratch("held-session");
    let live = root.join("live");
    let (service, ctx, live) = two_accounts(&root, &fixture(&live));
    // The capture still reads it.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(live.join("auth").join("nested").join("token.bin"))
        .unwrap();
    assert!(service.switch(&*ctx, "bbbb2222").is_err());
    drop(held);
    unchanged(&ctx, &live);
    let _ = fs::remove_dir_all(&root);
}

// Regression: the setup ended on that error, so closing the launcher as asked
// led nowhere and the next "add" wiped the session just signed in to.
#[test]
fn an_added_account_waits_for_the_launcher_to_close() {
    let _config = config_guard();
    let root = scratch("stuck-capture");
    let live = root.join("live");
    let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
    let service = setup_service(&live, "");
    let status = service.begin(&*ctx).unwrap();
    let launched = launches(&service);
    seed_live_session(&live, b"account-one");
    fs::write(live.join("flag"), b"x").unwrap();
    refuse(&service, "nothing-here.exe");

    let polled = service.get_setup_status(ctx.clone(), &status.setup_id);
    let polled = polled.expect("the setup ended while the launcher was open");
    assert_eq!(polled.state, "waiting_for_login");
    assert_eq!(
        crate::platforms::descriptor::launcher_still_running(&polled.error_message),
        Some(("Test Launcher", "nothing-here.exe"))
    );

    // What said the user signed in may not hold for as long as they take.
    fs::remove_file(live.join("flag")).unwrap();
    let polled = service.setup_status(&*ctx, &status.setup_id).unwrap();
    assert!(!polled.error_message.is_empty());
    assert_eq!(launches(&service), launched);

    service.probes.stuck.lock().unwrap().clear();
    let polled = service.setup_status(&*ctx, &status.setup_id).unwrap();
    assert_eq!(
        (polled.state.as_str(), polled.error_message.as_str()),
        ("ready", "")
    );
    assert!(service.has_snapshot(&*ctx, &polled.account_id));
    let _ = fs::remove_dir_all(&root);
}
