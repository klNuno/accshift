//! What the app says and offers around closing Steam.

use super::pump;
use super::*;
use crate::ui::components::bulk_edit::BulkEvent;
use crate::ui::components::dialog::DialogEvent;
use accshift_app::backend::Backend;
use accshift_app::bulk_edit::TriState;
use accshift_app::menu::PlatformTask;
use accshift_core::platforms::steam::switch_params::CloseGame;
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
    for command in ["platform_forget_account", "steam_clear_browser_cache"] {
        fixture["commands"][command] = json!([{ "args": {}, "result": null }]);
    }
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
        let start = app.switch_loaded_account(&Context::default(), OTHER);
        assert_eq!(start, SwitchStart::Started);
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
            CloseGame::NO,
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
            CloseGame::NO,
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

/// Nothing runs any more: no switch, no menu task, no persona. A link waits
/// for the answer about its game.
fn idle(app: &AppModel) -> bool {
    let b = app.booted().unwrap();
    b.accounts.settled()
        && !b.personas.switching()
        && app.menu_switch.is_none()
        && (!app.deep_links.controller.is_busy() || app.running_game.is_some())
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

// Regression: the yes about the first game ended whichever ran by then.
#[test]
fn a_yes_about_one_game_asks_again_over_another() {
    for (way, start) in SWITCHES {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        let before = signed_in(&mock);
        mock.run_steam_game(GAME);
        start(&mut app);
        wait(&mut app, &ctx, idle);
        mock.run_steam_game("Hades");
        answer(&mut app, &ctx, DialogEvent::Confirm);
        wait(&mut app, &ctx, idle);
        assert_eq!(signed_in(&mock), before, "{way}: closed the other game");
        let dialog = app.dialogs.confirm_dialog();
        let message = &dialog
            .unwrap_or_else(|| panic!("{way}: no question"))
            .message;
        assert_eq!(message.param("game"), Some(&"Hades".into()), "{way}");
    }
}

#[test]
fn a_no_leaves_the_game_and_the_account_alone() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    let before = signed_in(&mock);
    mock.run_steam_game(GAME);
    let start = app.switch_loaded_account(&ctx, OTHER);
    assert_eq!(start, SwitchStart::Started);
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
    let start = app.switch_loaded_account(&ctx, OTHER);
    assert_eq!(start, SwitchStart::Started);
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

/// What else closes Steam: its command, then its start.
const CLOSES: [Way; 3] = [
    ("platform_forget_account", |app| {
        let task = PlatformTask::Forget {
            platform_id: "steam".into(),
            account_id: OTHER.into(),
            toast: accshift_app::text::Text::key("steam.forgotAccount"),
        };
        assert!(app.run_platform_task(task, CloseGame::NO));
    }),
    ("steam_clear_browser_cache", |app| {
        assert!(app.run_platform_task(PlatformTask::SteamClearBrowserCache, CloseGame::NO));
    }),
    ("platform_begin_setup", |app| {
        app.apply_one(&Context::default(), Action::AddAccount);
    }),
];

/// What `CLOSES` leaves behind: the forgotten account, its default game, the
/// toasts and the open setup.
fn done(app: &AppModel) -> (bool, bool, usize, bool) {
    let b = app.booted().unwrap();
    (
        b.accounts.loading.loader.account(OTHER).is_none(),
        b.stores.default_game(OTHER).is_none(),
        app.toasts().toasts().len(),
        b.accounts.add_flow.is_active(),
    )
}

/// The app with the game running and `OTHER` with a default game, once
/// `start` was held back.
fn held_back(ctx: &Context, (way, start): Way) -> (AppModel, Arc<MockBackend>) {
    let (mut app, mock) = app(ctx);
    mock.set_setup(Some(vec![json!({
        "setupId": "mock", "state": "waiting_for_login", "accountId": "",
        "accountDisplayName": "", "errorMessage": "",
    })]));
    let game = accshift_app::stores::DefaultGame {
        app_id: "440".into(),
        name: "Team Fortress 2".into(),
    };
    let stores = &mut app.booted.as_mut().unwrap().stores;
    stores.set_default_game(OTHER, &game);
    mock.run_steam_game(GAME);

    start(&mut app);
    wait(&mut app, ctx, |app| {
        app.dialogs.confirm_dialog().is_some() || done(app) != (false, false, 0, false)
    });
    let dialog = app.dialogs.confirm_dialog();
    let message = &dialog
        .unwrap_or_else(|| panic!("{way}: no question"))
        .message;
    assert_eq!(
        message.key_str(),
        Some("dialog.closeGameContinueMessage"),
        "{way}"
    );
    assert_eq!(message.param("game"), Some(&GAME.into()), "{way}");
    assert_eq!(done(&app), (false, false, 0, false), "{way}");
    (app, mock)
}

// Regression: only the switches and the bulk edit asked.
#[test]
fn whatever_else_closes_steam_asks_first() {
    for way in CLOSES {
        let ctx = Context::default();
        let (mut app, mock) = held_back(&ctx, way);
        answer(&mut app, &ctx, DialogEvent::Confirm);
        let expected = match way.0 {
            "platform_forget_account" => (true, false, 1, false),
            "steam_clear_browser_cache" => (false, false, 1, false),
            _ => (false, false, 0, true),
        };
        wait(&mut app, &ctx, |app| done(app) != (false, false, 0, false));
        assert_eq!(done(&app), expected, "{}", way.0);
        // A forget asks before the card goes, and runs after its toast.
        let forget = way.0 == "platform_forget_account";
        assert_eq!(mock.seen(way.0), if forget { 0 } else { 2 }, "{}", way.0);
        assert!(app.dialogs.confirm_dialog().is_none(), "{}", way.0);
        if forget {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(11);
            app.toasts.tick(end);
            wait(&mut app, &ctx, |app| done(app) == (true, true, 0, false));
            assert_eq!(mock.seen(way.0), 1);
        }
    }
}

#[test]
fn a_no_leaves_steam_and_what_it_held_back_alone() {
    for way in CLOSES {
        let ctx = Context::default();
        let (mut app, mock) = held_back(&ctx, way);
        answer(&mut app, &ctx, DialogEvent::Cancel);
        wait(&mut app, &ctx, idle);
        assert_eq!(done(&app), (false, false, 0, false), "{}", way.0);
        let asked_first = way.0 == "platform_forget_account";
        let tries = if asked_first { 0 } else { 1 };
        assert_eq!(mock.seen(way.0), tries, "{}", way.0);
    }
}
