//! Store writes that fail: tried again, told once, and never dropped while
//! the app runs.

use super::pump;
use super::*;
use accshift_app::text::Text;
use accshift_core::lock::LockError;
use accshift_core::storage::{client_store_path, STORE_ACCOUNT_CARD_NOTES};
use serde_json::json;
use std::time::Duration;

const SAVE: &str = "save_client_storage_store";
const LOG: &str = "log_app_event";
const DISK_FULL: &str = "There is not enough space on the disk.";

fn mock_app(ctx: &Context) -> (AppModel, Arc<MockBackend>) {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/empty.json")).unwrap();
    let boot = &mut fixture["commands"]["get_boot_payload"][0]["result"];
    boot["storageSnapshot"]["stores"]["client.settings"]["animations"] = json!("off");
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock.clone()), Clock::wall());
    app.wait_boot(ctx).unwrap();
    frame(&mut app, ctx);
    (app, mock)
}

fn frame(app: &mut AppModel, ctx: &Context) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(860.0, 440.0));
    let input = egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
    output.textures_delta.clear();
}

#[track_caller]
fn pump_until(app: &mut AppModel, ctx: &Context, condition: impl Fn(&AppModel) -> bool) {
    pump::until(app, ctx, frame, condition);
}

fn edit(app: &mut AppModel, text: &str) {
    let stores = &mut app.booted.as_mut().unwrap().stores;
    stores.set_account_card_note("a", text);
}

fn unsaved(app: &AppModel) -> bool {
    app.booted().unwrap().stores.storage().has_unsaved()
}

fn failures(app: &AppModel) -> u32 {
    let storage = app.booted().unwrap().stores.storage();
    storage.failing_save().map_or(0, |(failures, _)| failures)
}

/// Edits until the write failed `count` times in a row: an edit is written
/// after its debounce, sooner than the retry it replaces.
fn fail_up_to(app: &mut AppModel, ctx: &Context, count: u32) {
    while failures(app) < count {
        let next = failures(app) + 1;
        edit(app, &format!("edit {next}"));
        pump_until(app, ctx, |a| failures(a) >= next);
    }
}

/// The toasts that say changes are not saved.
fn unsaved_toasts(app: &AppModel) -> Vec<(u64, Text)> {
    let toasts = app.toasts().toasts().iter();
    toasts
        .filter(|toast| toast.text.key_str() == Some("toast.changesNotSaved"))
        .map(|toast| (toast.id, toast.text.clone()))
        .collect()
}

fn not_saved(error: &str) -> Text {
    Text::with("toast.changesNotSaved", [("error", error)])
}

#[test]
fn a_failed_write_is_tried_again_without_another_edit() {
    let ctx = Context::default();
    let (mut app, mock) = mock_app(&ctx);
    mock.fail_once(SAVE, json!({}), DISK_FULL);
    edit(&mut app, "typed once");
    let limit = Duration::from_secs(10);
    pump::within(&mut app, &ctx, limit, frame, |a| !unsaved(a));
    assert_eq!(mock.seen(SAVE), 2);
    assert!(
        unsaved_toasts(&app).is_empty(),
        "one failure raises nothing"
    );
}

#[test]
fn writes_that_keep_failing_raise_one_toast_until_they_land() {
    let ctx = Context::default();
    let (mut app, mock) = mock_app(&ctx);
    assert!(mock.fail(SAVE, Some(DISK_FULL)));
    let logged = mock.seen(LOG);
    fail_up_to(&mut app, &ctx, 3);
    assert!(unsaved_toasts(&app).is_empty(), "told too early");

    fail_up_to(&mut app, &ctx, 4);
    let shown = unsaved_toasts(&app);
    assert_eq!(shown.len(), 1, "nobody says the changes are not saved");
    assert_eq!(shown[0].1, not_saved(DISK_FULL));
    let entry = app.toasts().get(shown[0].0).unwrap();
    assert_eq!(entry.deadline(), None, "the toast goes away on its own");

    fail_up_to(&mut app, &ctx, 6);
    assert_eq!(unsaved_toasts(&app), shown, "one toast, never a pile");
    assert_eq!(mock.seen(LOG) - logged, 1, "one failure, one log line");

    assert!(mock.fail(SAVE, None));
    edit(&mut app, "typed last");
    pump_until(&mut app, &ctx, |a| !unsaved(a));
    assert!(
        unsaved_toasts(&app).is_empty(),
        "the toast outlived its cause"
    );
}

#[test]
fn a_dismissed_toast_comes_back_only_for_another_reason() {
    let ctx = Context::default();
    let (mut app, mock) = mock_app(&ctx);
    // A switch holds the lock: the toast says so in the app's language.
    assert!(mock.fail(SAVE, Some(&LockError::Contended.to_string())));
    fail_up_to(&mut app, &ctx, 4);
    let shown = unsaved_toasts(&app);
    let busy = "Another accshift operation is running. Waiting for it to finish.";
    assert_eq!(shown[0].1, not_saved(busy));

    app.toasts.remove(shown[0].0);
    fail_up_to(&mut app, &ctx, 5);
    assert!(unsaved_toasts(&app).is_empty(), "dismissed, it came back");

    assert!(mock.fail(SAVE, Some(DISK_FULL)));
    fail_up_to(&mut app, &ctx, 6);
    assert_eq!(unsaved_toasts(&app)[0].1, not_saved(DISK_FULL));
}

#[test]
fn a_write_the_pin_lock_refused_lands_at_the_unlock() {
    let ctx = Context::default();
    let (mut app, mock) = mock_app(&ctx);
    let hash = accshift_core::pin::hash_pin_code("1234").unwrap();
    mock.set_pin_settings(&json!({ "pinEnabled": true, "pinHash": hash }));
    assert!(mock.fail(SAVE, Some("pin_locked: unlock accshift first")));
    edit(&mut app, "typed while locked");
    let locked = |a: &AppModel| a.booted().unwrap().secure.is_pin_locked();
    pump_until(&mut app, &ctx, |a| {
        mock.seen(SAVE) == 1 && a.saves.is_empty()
    });
    for _ in 0..20 {
        frame(&mut app, &ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(unsaved(&app), "the refused write was dropped");
    assert_eq!(mock.seen(SAVE), 1, "refused, it was tried in a loop");
    assert!(locked(&app), "the window hides that accshift is locked");
    assert!(unsaved_toasts(&app).is_empty());

    assert!(mock.fail(SAVE, None));
    app.booted.as_mut().unwrap().secure.set_pin_attempt("1234");
    pump_until(&mut app, &ctx, |a| !unsaved(a));
    assert!(!locked(&app));
    assert_eq!(mock.seen(SAVE), 2);
}

#[test]
fn a_flush_that_cannot_wait_longer_names_the_stores_it_keeps() {
    let root = std::env::temp_dir().join(format!("accshift-egui-saves-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let scratch = Arc::new(Scratch { root });
    let ctx = Context::default();
    let backend = Arc::new(RealBackend::with_context(scratch.clone()));
    let mut app = AppModel::real(&ctx, backend, None, None);
    app.wait_boot(&ctx).unwrap();
    app.flush_app_state().unwrap();

    // Another process runs a switch.
    let (held, wait) = std::sync::mpsc::channel();
    let (done, end) = std::sync::mpsc::channel::<()>();
    let dir = scratch.clone();
    let switch = std::thread::spawn(move || {
        let _guard =
            accshift_core::lock::acquire_exclusive(&*dir, Duration::from_millis(500)).unwrap();
        held.send(()).unwrap();
        let _ = end.recv();
    });
    wait.recv().unwrap();
    edit(&mut app, "typed during a switch");
    let error = app.flush_stores(Duration::from_millis(50)).unwrap_err();
    let contended = LockError::Contended;
    assert_eq!(error, format!("client.account-card-notes: {contended}"));
    assert!(unsaved(&app), "the write that failed was dropped");

    drop(done);
    switch.join().unwrap();
    app.flush_app_state().unwrap();
    assert!(!unsaved(&app));
    let notes = client_store_path(scratch.as_ref(), STORE_ACCOUNT_CARD_NOTES).unwrap();
    assert!(std::fs::read_to_string(notes)
        .unwrap()
        .contains("typed during a switch"));
}
