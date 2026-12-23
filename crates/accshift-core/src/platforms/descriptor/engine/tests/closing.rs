//! A launcher that refuses to close stops the operation before it writes.
#![cfg(windows)]

use super::captures::hold;
use super::*;
use crate::error::PlatformErrorKind;
use crate::os::StuckProcess;

fn refuse(service: &DescriptorService, name: &str, is_service: bool) {
    *service.probes.stuck.lock().unwrap() = vec![StuckProcess {
        name: name.to_string(),
        service: is_service,
    }];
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
        refuse(&service, "nothing-here.exe", false);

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
    refuse(&service, "nothing-here.exe", false);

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
    refuse(&service, "helper.exe", false);

    assert!(service.switch(&*ctx, "bbbb2222").is_err());
    unchanged(&ctx, &live);
    assert_eq!(launches(&service), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_service_nobody_can_close_blocks_only_while_it_holds_the_session() {
    let _config = config_guard();
    let root = scratch("stuck-service");
    let live = root.join("live");
    let (service, ctx, live) = two_accounts(&root, &fixture(&live));
    refuse(&service, "sessiond.exe", true);

    // Shared for reading, so the capture still goes through.
    let token = live.join("auth").join("nested").join("token.bin");
    let held = fs::File::open(&token).unwrap();
    let error = service.switch(&*ctx, "bbbb2222").unwrap_err();
    assert!(error.contains("sessiond.exe"), "{error}");
    unchanged(&ctx, &live);
    drop(held);

    service.switch(&*ctx, "bbbb2222").unwrap();
    assert_eq!(fs::read(live.join("session.json")).unwrap(), b"account-two");
    drop(hold(&token));
    let _ = fs::remove_dir_all(&root);
}
