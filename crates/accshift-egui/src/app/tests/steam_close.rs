//! What the app says and offers around closing Steam.

use super::pump;
use super::*;
use crate::ui::components::bulk_edit::BulkEvent;
use crate::ui::components::dialog::DialogEvent;
use accshift_app::backend::Backend;
use accshift_app::bulk_edit::TriState;
use accshift_app::menu::PlatformTask;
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
    start_bulk_edit(app, ctx);
    wait(app, ctx, |app| !app.booted().unwrap().bulk.is_busy());
}

/// [`apply_bulk_edit`], still in flight.
fn start_bulk_edit(app: &mut AppModel, ctx: &Context) {
    app.toggle_bulk_edit();
    app.booted.as_mut().unwrap().bulk.toggle_account(OTHER);
    app.apply_bulk(ctx, BulkEvent::Next);
    wait(app, ctx, |app| !app.booted().unwrap().bulk.is_busy());
    let bulk = &mut app.booted.as_mut().unwrap().bulk;
    bulk.bar_mut().unwrap().do_not_disturb = TriState::Enabled;
    app.apply_bulk(ctx, BulkEvent::Apply);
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

const GAME: &str = "Counter-Strike 2";

/// One way to leave `CURRENT` for `OTHER`, by name.
type Way = (&'static str, fn(&mut AppModel));

/// Every one of them, the running game unknown to it.
const SWITCHES: [Way; 6] = [
    ("card", |app| {
        assert!(app.switch_loaded_account(OTHER));
    }),
    ("palette", |app| {
        let account = loaded(app, OTHER);
        assert!(app.switch_account(&account));
    }),
    ("shortcut", |app| {
        app.deep_links.controller.on_shortcut(
            accshift_app::lifecycle::deep_link::DeepLinkSwitchRequest {
                platform_id: "steam".into(),
                account_ref: OTHER.into(),
            },
            std::time::Instant::now(),
        );
    }),
    ("menu mode", |app| {
        let username = loaded(app, OTHER).username;
        assert!(app.run_platform_task(
            PlatformTask::SteamSwitchMode {
                username,
                steam_id: OTHER.into(),
                mode: "invisible".into(),
            },
            false,
        ));
    }),
    ("menu game", |app| {
        let username = loaded(app, OTHER).username;
        assert!(app.run_platform_task(
            PlatformTask::SteamRunGame {
                username,
                steam_id: OTHER.into(),
                app_id: "440".into(),
                game_name: "Team Fortress 2".into(),
                remember: None,
            },
            false,
        ));
    }),
    ("persona", |app| {
        let persona = accshift_app::personas::Persona {
            id: "main".into(),
            name: "Main".into(),
            color: String::new(),
            image: None,
            assignments: vec![accshift_app::personas::PersonaAssignment {
                platform_id: "steam".into(),
                account_id: OTHER.into(),
            }],
        };
        let b = app.booted.as_mut().unwrap();
        assert!(b.personas.start_switch(
            &app.jobs,
            &b.accounts.registry,
            b.accounts.runtime_os,
            b.stores.settings(),
            persona,
            false,
        ));
    }),
];

fn loaded(app: &AppModel, id: &str) -> accshift_app::platforms::PlatformAccount {
    let loader = &app.booted().unwrap().accounts.loading.loader;
    loader.account(id).unwrap().clone()
}

/// Nothing runs any more: no switch, no menu task, no persona.
fn idle(app: &AppModel) -> bool {
    let b = app.booted().unwrap();
    b.accounts.settled()
        && !b.personas.switching()
        && app.menu_switch.is_none()
        && !app.deep_links.controller.is_busy()
}

fn signed_in(mock: &MockBackend) -> String {
    mock.platform_get_current_account("steam").unwrap()
}

/// A primary click in the default window.
fn click(app: &mut AppModel, ctx: &Context, pos: egui::Pos2) {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![],
        vec![egui::Event::PointerMoved(pos)],
        vec![button(true)],
        vec![button(false)],
    ] {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(860.0, 440.0),
            )),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.frame(ui));
        output.textures_delta.clear();
    }
}

#[track_caller]
fn answer(app: &mut AppModel, ctx: &Context, event: DialogEvent) {
    wait(app, ctx, |app| app.confirm_mount.is_some());
    app.apply_confirm_dialog(ctx, app.confirm_mount.unwrap(), event);
}

#[test]
fn a_running_game_is_named_before_any_switch_closes_it() {
    for (way, start) in SWITCHES {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        let before = signed_in(&mock);
        mock.run_steam_game(GAME);

        start(&mut app);
        wait(&mut app, &ctx, idle);
        assert_eq!(signed_in(&mock), before, "{way}: switched without asking");
        let dialog = app.dialogs.confirm_dialog();
        let message = &dialog
            .unwrap_or_else(|| panic!("{way}: no question"))
            .message;
        assert_eq!(message.key_str(), Some("dialog.closeGameMessage"), "{way}");
        assert_eq!(message.param("game"), Some(&GAME.into()), "{way}");
        assert!(app.toasts().toasts().is_empty(), "{way}");

        answer(&mut app, &ctx, DialogEvent::Confirm);
        wait(&mut app, &ctx, idle);
        // The mock's game launch leaves the signed-in account alone.
        let tries = mock.seen("platform_switch_account")
            + mock.seen("steam_switch_account_and_launch_game");
        assert_eq!(tries, 2, "{way}: not started again after a yes");
        if way != "menu game" {
            assert_ne!(signed_in(&mock), before, "{way}: not switched");
        }
        assert!(app.dialogs.confirm_dialog().is_none(), "{way}: asked twice");
    }
}

#[test]
fn a_no_leaves_the_game_and_the_account_alone() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    let before = signed_in(&mock);
    mock.run_steam_game(GAME);
    assert!(app.switch_loaded_account(OTHER));
    wait(&mut app, &ctx, idle);
    answer(&mut app, &ctx, DialogEvent::Cancel);
    wait(&mut app, &ctx, idle);
    assert_eq!(signed_in(&mock), before);
    assert_eq!(mock.seen("platform_switch_account"), 1);
    assert_eq!(current(&app), CURRENT);
}

#[test]
fn a_game_that_cannot_be_asked_about_is_reported_and_kept() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    let before = signed_in(&mock);
    mock.run_steam_game(GAME);
    assert!(app.switch_loaded_account(OTHER));
    // Another tab shows by the time Steam answers.
    app.apply_one(&ctx, Action::TabChange("riot".into()));
    wait(&mut app, &ctx, idle);
    assert_eq!(signed_in(&mock), before);
    assert!(app.dialogs.confirm_dialog().is_none());
    let [toast] = app.toasts().toasts() else {
        panic!("{:?}", app.toasts().toasts());
    };
    assert_eq!(toast.text.key_str(), Some("toast.switchSteamGame"));
    assert_eq!(toast.text.param("game"), Some(&GAME.into()));
}

#[test]
fn a_bulk_edit_asks_before_it_closes_the_game() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    mock.run_steam_game(GAME);
    apply_bulk_edit(&mut app, &ctx);
    let dialog = app.dialogs.confirm_dialog().expect("a question");
    assert_eq!(
        dialog.message.key_str(),
        Some("dialog.closeGameBulkMessage")
    );
    assert!(app.booted().unwrap().bulk.is_open(), "the edits were lost");

    // A real click: the question must sit above the settings dialog.
    wait(&mut app, &ctx, |app| app.confirm_mount.is_some());
    click(&mut app, &ctx, egui::pos2(552.0, 251.0));
    assert!(
        app.dialogs.confirm_dialog().is_none(),
        "the settings dialog took the click"
    );
    wait(&mut app, &ctx, |app| !app.toasts().toasts().is_empty());
    let [toast] = app.toasts().toasts() else {
        panic!("{:?}", app.toasts().toasts());
    };
    assert_eq!(toast.text.key_str(), Some("bulkEdit.toastSuccess"));
    assert_eq!(mock.seen("steam_bulk_edit"), 2);
}

// Regression: the question came back over another bar, and a yes applied that
// bar's selection.
#[test]
fn a_bulk_edit_whose_bar_was_closed_reports_the_game_and_never_asks() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    mock.run_steam_game(GAME);
    start_bulk_edit(&mut app, &ctx);
    app.apply_bulk(&ctx, BulkEvent::Close);
    app.toggle_bulk_edit();
    app.booted.as_mut().unwrap().bulk.toggle_account(CURRENT);
    wait(&mut app, &ctx, |app| !app.booted().unwrap().bulk.is_busy());

    assert!(app.dialogs.confirm_dialog().is_none(), "asked");
    let [toast] = app.toasts().toasts() else {
        panic!("{:?}", app.toasts().toasts());
    };
    assert_eq!(toast.text.key_str(), Some("toast.switchSteamGame"));
    assert_eq!(toast.text.param("game"), Some(&GAME.into()));
    assert!(app.booted().unwrap().bulk.is_open());
    assert_eq!(mock.seen("steam_bulk_edit"), 1);
}
