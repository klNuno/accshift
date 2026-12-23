//! What the app says and offers around closing Steam.

use super::pump;
use super::*;
use crate::ui::components::bulk_edit::BulkEvent;
use accshift_app::bulk_edit::TriState;
use serde_json::json;

const CURRENT: &str = "76561198000000001";
const OTHER: &str = "76561198000000002";

/// The demo accounts with Steam running, its switches at once.
fn app(ctx: &Context) -> (AppModel, Arc<MockBackend>) {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/demo.json")).unwrap();
    fixture["spec"]["switchDelayMs"] = json!(0);
    fixture["commands"]["steam_bulk_edit"] =
        json!([{ "args": {}, "result": { "succeeded": 1, "failed": [] } }]);
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock.clone()), Clock::wall());
    app.wait_boot(ctx).unwrap();
    wait(&mut app, ctx, |app| {
        app.booted().unwrap().accounts.settled()
    });
    (app, mock)
}

#[track_caller]
fn wait(app: &mut AppModel, ctx: &Context, condition: impl Fn(&AppModel) -> bool) {
    pump::until(
        app,
        ctx,
        |app, ctx| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.frame(ui));
            output.textures_delta.clear();
        },
        condition,
    );
}

fn current(app: &AppModel) -> &str {
    let accounts = &app.booted().unwrap().accounts;
    accounts.loading.loader.current_account()
}

/// The bulk edit settings of `OTHER`, applied.
fn apply_bulk_edit(app: &mut AppModel, ctx: &Context) {
    app.toggle_bulk_edit();
    app.booted.as_mut().unwrap().bulk.toggle_account(OTHER);
    app.apply_bulk(ctx, BulkEvent::Next);
    wait(app, ctx, |app| !app.booted().unwrap().bulk.is_busy());
    let bulk = &mut app.booted.as_mut().unwrap().bulk;
    bulk.bar_mut().unwrap().do_not_disturb = TriState::Enabled;
    app.apply_bulk(ctx, BulkEvent::Apply);
    wait(app, ctx, |app| !app.booted().unwrap().bulk.is_busy());
}

#[test]
fn a_bulk_edit_that_closed_steam_offers_to_open_it_on_the_same_account() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    apply_bulk_edit(&mut app, &ctx);

    let [toast] = app.toasts().toasts() else {
        panic!("{:?}", app.toasts().toasts());
    };
    assert_eq!(toast.text.key_str(), Some("bulkEdit.toastSuccess"));
    let action = toast.action.as_ref().expect("a button");
    assert_eq!(action.label.key_str(), Some("session.openSteam"));

    let id = toast.id;
    app.apply_one(&ctx, Action::Toast(ToastEvent::Action(id)));
    wait(&mut app, &ctx, |_| {
        mock.seen("platform_switch_account") == 1
    });
    wait(&mut app, &ctx, |app| {
        app.booted().unwrap().accounts.settled()
    });
    assert_eq!(current(&app), CURRENT);
}
