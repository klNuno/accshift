//! A deletion and the "Undo" of its toast.

use super::pump;
use super::*;
use crate::ui::components::dialog::DialogEvent;
use accshift_app::actions::dialogs::{AppMenuCommand, DialogContext};
use accshift_app::folders::FolderStore;
use serde_json::json;
use std::time::Duration;

const SMURFS: &str = "demo-folder-smurfs";

/// The demo accounts, their forget and their switch served at once.
fn app(ctx: &Context) -> (AppModel, Arc<MockBackend>) {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/demo.json")).unwrap();
    fixture["spec"]["switchDelayMs"] = json!(0);
    fixture["commands"]["platform_forget_account"] = json!([{ "args": {}, "result": null }]);
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock.clone()), Clock::wall());
    app.wait_boot(ctx).unwrap();
    wait(&mut app, ctx, |app| {
        app.booted().unwrap().accounts.settled()
    });
    (app, mock)
}

fn draw(app: &mut AppModel, ctx: &Context) {
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.frame(ui));
    output.textures_delta.clear();
}

#[track_caller]
fn wait(app: &mut AppModel, ctx: &Context, condition: impl Fn(&AppModel) -> bool) {
    pump::until(app, ctx, draw, condition);
}

/// The toast with the "Undo" button.
#[track_caller]
fn undo_toast(app: &AppModel) -> u64 {
    let toasts = app.toasts().toasts();
    let [toast] = toasts else {
        panic!("{toasts:?}");
    };
    let action = toast.action.as_ref().expect("a button");
    assert_eq!(action.label.key_str(), Some("common.undo"));
    assert_eq!(toast.duration_ms, Some(10_000));
    toast.id
}

fn click_undo(app: &mut AppModel, ctx: &Context) {
    let id = undo_toast(app);
    app.apply_one(ctx, Action::Toast(ToastEvent::Action(id)));
}

/// The 10 seconds are over.
fn run_out(app: &mut AppModel, ctx: &Context) {
    app.toasts.tick(Instant::now() + Duration::from_secs(11));
    draw(app, ctx);
}

/// "Delete folder" in the folder's menu, then its confirm.
fn delete_folder(app: &mut AppModel, ctx: &Context, id: &str) {
    let b = app.booted.as_mut().unwrap();
    let folder = b.stores.folders().folder(id).unwrap().clone();
    let tab = b.nav.active_tab.clone();
    app.dialogs.activate(
        &AppMenuCommand::DeleteFolder(folder),
        &mut DialogContext {
            stores: &mut b.stores,
            active_tab: &tab,
            current_folder_id: None,
        },
    );
    wait(app, ctx, |app| app.confirm_mount.is_some());
    app.apply_confirm_dialog(ctx, app.confirm_mount.unwrap(), DialogEvent::Confirm);
}

fn folders(app: &AppModel) -> FolderStore {
    app.booted().unwrap().stores.folders().clone()
}

fn shows_folder(app: &AppModel, id: &str) -> bool {
    let items = &app.booted().unwrap().accounts.navigation;
    items.folder_items().iter().any(|item| item.id == id)
}

#[test]
fn a_deleted_folder_goes_at_once_and_its_toast_puts_it_back() {
    let ctx = Context::default();
    let (mut app, _) = app(&ctx);
    let before = folders(&app);
    assert!(shows_folder(&app, SMURFS));

    delete_folder(&mut app, &ctx, SMURFS);
    assert!(folders(&app).folder(SMURFS).is_none());
    assert!(!shows_folder(&app, SMURFS));
    let toast = app.toasts().get(undo_toast(&app)).unwrap();
    assert_eq!(toast.text.key_str(), Some("toast.folderDeleted"));
    assert_eq!(toast.text.param("name"), Some(&"Smurfs".into()));

    click_undo(&mut app, &ctx);
    assert_eq!(folders(&app), before);
    assert!(shows_folder(&app, SMURFS));
    assert!(app.toasts().toasts().is_empty());
}

#[test]
fn a_folder_stays_deleted_once_its_toast_is_gone() {
    let ctx = Context::default();
    let (mut app, _) = app(&ctx);
    delete_folder(&mut app, &ctx, SMURFS);
    let toast = undo_toast(&app);
    run_out(&mut app, &ctx);
    assert!(app.toasts().toasts().is_empty());
    app.apply_one(&ctx, Action::Toast(ToastEvent::Action(toast)));
    assert!(folders(&app).folder(SMURFS).is_none());
}
