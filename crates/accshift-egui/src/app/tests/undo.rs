//! A deletion and the "Undo" of its toast.

use super::held::HeldCommands;
use super::pump;
use super::zoom::PIN_HASH_1234;
use super::*;
use crate::ui::components::bulk_edit::BulkEvent;
use crate::ui::components::dialog::DialogEvent;
use accshift_app::actions::dialogs::{AppMenuCommand, DialogContext};
use accshift_app::bulk_edit::TriState;
use accshift_app::folders::{FolderStore, ItemRef};
use accshift_app::lifecycle::deep_link::DeepLinkSwitchRequest;
use accshift_app::menu::PlatformTask;
use accshift_app::personas::{Persona, PersonaAssignment, PersonaInput};
use accshift_app::shortcuts::ShortcutTarget;
use accshift_app::stores::DefaultGame;
use accshift_core::platforms::steam::switch_params::CloseGame;
use serde_json::json;
use std::time::Duration;

const SMURFS: &str = "demo-folder-smurfs";
/// Signed in, then two others of the same grid.
const CURRENT: &str = "76561198000000001";
const OTHER: &str = "76561198000000002";
const THIRD: &str = "76561198000000003";

const FORGET: &str = "platform_forget_account";
const READ: &str = "platform_get_startup_snapshot";
const SWITCH: &str = "platform_switch_account";
const GAME: &str = "steam_running_game";

/// The demo accounts, their forget and their switch served at once.
fn app(ctx: &Context) -> (AppModel, Arc<MockBackend>) {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/demo.json")).unwrap();
    fixture["spec"]["switchDelayMs"] = json!(0);
    // The demo itself takes no hold and no failure.
    fixture["scenario"] = json!("undo");
    let commands = &mut fixture["commands"];
    for command in [FORGET, "steam_clear_browser_cache"] {
        commands[command] = json!([{ "args": {}, "result": null }]);
    }
    commands["steam_bulk_edit"] =
        json!([{ "args": {}, "result": { "succeeded": 1, "failed": [] } }]);
    commands["backup_select_export_path"] = json!([{ "args": {}, "result": "C:/out.json" }]);
    commands["backup_export"] = json!([{ "args": {}, "result": {
        "preview": {
            "path": "C:/out.json", "format": 1, "createdAt": 1, "appVersion": "2.0.0",
            "folders": 0, "notes": 1, "colors": 0, "personas": 0, "themes": 0,
            "descriptors": 0, "hasSettings": true
        },
        "preRestoreDir": ""
    }}]);
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock.clone()), Clock::wall());
    app.wait_boot(ctx).unwrap();
    wait(&mut app, ctx, |app| {
        app.booted().unwrap().accounts.settled()
    });
    (app, mock)
}

fn draw(app: &mut AppModel, ctx: &Context) {
    let size = egui::vec2(860.0, 440.0);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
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
    let mut buttons = toasts.iter().filter(|toast| toast.action.is_some());
    let (Some(toast), None) = (buttons.next(), buttons.next()) else {
        panic!("{toasts:?}");
    };
    let action = toast.action.as_ref().unwrap();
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

/// "Forget" confirmed for `id`, up to its card gone.
#[track_caller]
fn forget(app: &mut AppModel, ctx: &Context, id: &str) {
    let task = PlatformTask::Forget {
        platform_id: "steam".into(),
        account_id: id.into(),
        toast: Text::key("steam.forgotAccount"),
    };
    assert!(app.run_platform_task(task, CloseGame::NO));
    wait(app, ctx, |app| !shows(app, id));
}

/// The card of `id` is in the grid, whichever folder is open.
fn shows(app: &AppModel, id: &str) -> bool {
    let accounts = &app.booted().unwrap().accounts;
    let shown = accounts.navigation.account_items();
    let loaded = accounts.loading.loader.account(id).is_some();
    assert_eq!(shown.contains(&ItemRef::account(id)), loaded, "{id}");
    loaded
}

/// All that the app keeps about `id`.
fn kept(app: &AppModel, id: &str) -> impl PartialEq + std::fmt::Debug {
    let b = app.booted().unwrap();
    (
        b.stores.folders().clone(),
        b.stores.account_card_note(id).to_owned(),
        b.stores.account_card_color(id).to_owned(),
        b.stores.default_game(id).cloned(),
        b.stores.settings().global_shortcuts.clone(),
        b.accounts.loading.loader.current_account().to_owned(),
        b.accounts.navigation.current_items().to_vec(),
    )
}

/// Gives `id` a note, a colour, a default game and a shortcut.
fn dress(app: &mut AppModel, ctx: &Context, id: &str) {
    let stores = &mut app.booted.as_mut().unwrap().stores;
    stores.set_account_card_note(id, "main");
    stores.set_account_card_color(id, "#ff0000");
    let game = DefaultGame {
        app_id: "440".into(),
        name: "Team Fortress 2".into(),
    };
    stores.set_default_game(id, &game);
    let mut settings = stores.settings().to_value();
    settings["globalShortcuts"]["accounts"] =
        json!([{ "platformId": "steam", "accountId": id, "keys": "Ctrl+Alt+1" }]);
    let settings = serde_json::from_value(settings).unwrap();
    stores.save_settings(&settings);
    draw(app, ctx);
}

/// Something the user does, by name.
type Way = (&'static str, fn(&mut AppModel, &Context));

/// Frames for what must not happen to have its chance.
fn idle(app: &mut AppModel, ctx: &Context) {
    for _ in 0..20 {
        draw(app, ctx);
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn settled(app: &AppModel) -> bool {
    app.booted().unwrap().accounts.settled()
}

#[test]
fn an_undone_account_comes_back_whole_and_was_never_forgotten() {
    for id in [CURRENT, OTHER] {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        dress(&mut app, &ctx, id);
        let before = kept(&app, id);

        forget(&mut app, &ctx, id);
        let toast = app.toasts().get(undo_toast(&app)).unwrap();
        assert_eq!(toast.text.key_str(), Some("steam.forgotAccount"));
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), 0);

        click_undo(&mut app, &ctx);
        assert!(shows(&app, id));
        assert_eq!(kept(&app, id), before);
        assert!(app.toasts().toasts().is_empty());
        run_out(&mut app, &ctx);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), 0);
    }
}

#[test]
fn an_account_is_forgotten_once_with_its_toast() {
    let ends: [Way; 2] = [
        ("time", run_out),
        ("dismissal", |app, ctx| {
            let id = undo_toast(app);
            app.apply_one(ctx, Action::Toast(ToastEvent::Close(id)));
            app.toasts.tick(Instant::now() + Duration::from_secs(1));
        }),
    ];
    for (name, end) in ends {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        dress(&mut app, &ctx, OTHER);
        forget(&mut app, &ctx, OTHER);
        end(&mut app, &ctx);
        wait(&mut app, &ctx, |app| !app.undo.forgetting());
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), 1, "{name}");
        assert!(!shows(&app, OTHER), "{name}");
        // Said once, when the card went.
        assert!(app.toasts().toasts().is_empty(), "{name}");
        let stores = &app.booted().unwrap().stores;
        assert!(stores.default_game(OTHER).is_none(), "{name}");
        assert!(stores.settings().global_shortcuts.accounts.is_empty());
    }
}

#[test]
fn the_pointer_over_the_toast_holds_the_forget() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    forget(&mut app, &ctx, OTHER);
    let id = undo_toast(&app);
    app.apply_one(&ctx, Action::Toast(ToastEvent::Hover(id, true)));
    run_out(&mut app, &ctx);
    idle(&mut app, &ctx);
    assert_eq!(mock.seen(FORGET), 0);
    app.apply_one(&ctx, Action::Toast(ToastEvent::Hover(id, false)));
    run_out(&mut app, &ctx);
    wait(&mut app, &ctx, |_| mock.seen(FORGET) == 1);
}

#[test]
fn closing_the_window_forgets_before_it_ends() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    dress(&mut app, &ctx, OTHER);
    forget(&mut app, &ctx, OTHER);
    app.flush_on_close().unwrap();
    assert_eq!(mock.seen(FORGET), 1);
    assert!(!app.undo.forgetting());
    let b = app.booted.as_mut().unwrap();
    assert!(b.stores.default_game(OTHER).is_none());
    assert!(b.stores.take_all_saves().is_empty(), "left unsaved");
}

#[test]
fn the_lock_waits_for_the_forget() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    forget(&mut app, &ctx, OTHER);
    let mut held = HeldCommands::new(&mock);
    held.hold(FORGET);
    let locks = mock.seen("pin_lock");
    let b = app.booted.as_mut().unwrap();
    let mut settings = b.stores.settings().clone();
    settings.pin_enabled = true;
    settings.pin_hash = PIN_HASH_1234.into();
    settings.inactivity_blur_seconds = 1;
    mock.set_pin_settings(&settings.to_value());
    b.stores.save_settings(&settings);
    draw(&mut app, &ctx);
    let secure = &mut app.booted.as_mut().unwrap().secure;
    secure.handle_settings_closed(Instant::now());

    wait(&mut app, &ctx, |_| mock.waiting(FORGET) == 1);
    idle(&mut app, &ctx);
    assert!(app.booted().unwrap().secure.is_pin_locked());
    assert_eq!(mock.seen("pin_lock"), locks, "locked under the forget");
    held.release(FORGET);
    wait(&mut app, &ctx, |_| mock.seen("pin_lock") == locks + 1);
    assert_eq!(mock.seen(FORGET), 1);
    assert!(!shows(&app, OTHER));
}

#[test]
fn another_deletion_ends_the_first_offer() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    forget(&mut app, &ctx, OTHER);
    forget(&mut app, &ctx, THIRD);
    wait(&mut app, &ctx, |app| !app.undo.forgetting());
    assert_eq!(mock.seen(FORGET), 1);
    click_undo(&mut app, &ctx);
    assert!(shows(&app, THIRD) && !shows(&app, OTHER));

    forget(&mut app, &ctx, THIRD);
    delete_folder(&mut app, &ctx, SMURFS);
    wait(&mut app, &ctx, |app| !app.undo.forgetting());
    assert_eq!(mock.seen(FORGET), 2);
    click_undo(&mut app, &ctx);
    assert!(shows_folder(&app, SMURFS) && !shows(&app, THIRD));
}

/// `id` alone, saved as a persona.
fn persona(app: &mut AppModel, id: &str) -> Persona {
    let stores = &mut app.booted.as_mut().unwrap().stores;
    let mut settings = stores.settings().clone();
    settings.personas_enabled = true;
    stores.save_settings(&settings);
    stores.create_persona(PersonaInput {
        name: "Main".into(),
        color: String::new(),
        image: None,
        assignments: vec![PersonaAssignment {
            platform_id: "steam".into(),
            account_id: id.into(),
        }],
    })
}

fn link(app: &mut AppModel, id: &str) {
    let request = DeepLinkSwitchRequest {
        platform_id: "steam".into(),
        account_ref: id.into(),
    };
    let links = &mut app.deep_links.controller;
    links.on_shortcut(request, Instant::now());
}

/// A way to run something on the platform: its name, its command or the
/// question it asks, its start.
type Operation = (&'static str, &'static str, fn(&mut AppModel, &Context));

const OPERATIONS: [Operation; 7] = [
    ("card", SWITCH, |app, ctx| {
        app.switch_loaded_account(ctx, THIRD);
    }),
    ("palette", SWITCH, |app, _| {
        let loader = &app.booted().unwrap().accounts.loading.loader;
        let account = loader.account(THIRD).unwrap().clone();
        assert!(app.switch_account(&account));
    }),
    ("link", SWITCH, |app, _| link(app, THIRD)),
    ("persona", SWITCH, |app, _| {
        let persona = persona(app, THIRD);
        app.start_persona(persona);
    }),
    ("menu", "steam_clear_browser_cache", |app, _| {
        assert!(app.run_platform_task(PlatformTask::SteamClearBrowserCache, CloseGame::NO));
    }),
    ("add", "platform_begin_setup", |app, ctx| {
        app.apply_one(ctx, Action::AddAccount);
    }),
    ("backup", "backup_export", |app, _| app.export_backup()),
];

#[test]
fn an_operation_waits_for_the_forget_it_ends() {
    for (name, command, start) in OPERATIONS {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        dress(&mut app, &ctx, OTHER);
        forget(&mut app, &ctx, OTHER);
        let mut held = HeldCommands::new(&mock);
        held.hold(FORGET);
        start(&mut app, &ctx);
        wait(&mut app, &ctx, |_| mock.waiting(FORGET) == 1);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(command), 0, "{name}: ran under the forget");
        held.release(FORGET);
        wait(&mut app, &ctx, |_| mock.seen(command) == 1);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(command), 1, "{name}: ran twice");
        assert_eq!(mock.seen(FORGET), 1, "{name}");
        // The mock lists the account again: the stores tell.
        let stores = &app.booted().unwrap().stores;
        assert!(stores.default_game(OTHER).is_none(), "{name}");
    }
}

#[test]
fn a_bulk_edit_waits_for_the_forget_and_leaves_the_account_out() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    app.toggle_bulk_edit();
    let bulk = &mut app.booted.as_mut().unwrap().bulk;
    bulk.toggle_account(OTHER);
    bulk.toggle_account(THIRD);
    forget(&mut app, &ctx, OTHER);
    assert_eq!(app.booted().unwrap().bulk.selected_ids(), [THIRD]);

    app.apply_bulk(&ctx, BulkEvent::Next);
    wait(&mut app, &ctx, |app| !app.booted().unwrap().bulk.is_busy());
    let bulk = &mut app.booted.as_mut().unwrap().bulk;
    bulk.bar_mut().unwrap().do_not_disturb = TriState::Enabled;
    let mut held = HeldCommands::new(&mock);
    held.hold(FORGET);
    app.apply_bulk(&ctx, BulkEvent::Apply);
    wait(&mut app, &ctx, |_| mock.waiting(FORGET) == 1);
    idle(&mut app, &ctx);
    assert_eq!(mock.seen("steam_bulk_edit"), 0);
    held.release(FORGET);
    wait(&mut app, &ctx, |_| mock.seen("steam_bulk_edit") == 1);
    assert_eq!(mock.seen(FORGET), 1);
}

#[test]
fn an_operation_on_the_hidden_account_undoes_its_forget() {
    let ways: [Way; 2] = [
        ("link", |app, _| link(app, OTHER)),
        ("persona", |app, _| {
            let persona = persona(app, OTHER);
            app.start_persona(persona);
        }),
    ];
    for (name, start) in ways {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        dress(&mut app, &ctx, OTHER);
        let folders = folders(&app);
        forget(&mut app, &ctx, OTHER);
        start(&mut app, &ctx);
        wait(&mut app, &ctx, |_| mock.seen(SWITCH) == 1);
        wait(&mut app, &ctx, |app| {
            settled(app) && !app.booted().unwrap().personas.switching()
        });
        run_out(&mut app, &ctx);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), 0, "{name}");
        assert!(shows(&app, OTHER), "{name}");
        let b = app.booted().unwrap();
        assert_eq!(*b.stores.folders(), folders, "{name}");
        assert!(b.stores.default_game(OTHER).is_some(), "{name}");
    }
}

#[test]
fn a_failed_forget_shows_the_card_again_and_says_why() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    dress(&mut app, &ctx, OTHER);
    let before = kept(&app, OTHER);
    assert!(mock.fail(FORGET, Some("disk full")));
    forget(&mut app, &ctx, OTHER);
    run_out(&mut app, &ctx);
    wait(&mut app, &ctx, |app| !app.undo.forgetting());
    assert!(shows(&app, OTHER));
    assert_eq!(kept(&app, OTHER), before);
    let [toast] = app.toasts().toasts() else {
        panic!("{:?}", app.toasts().toasts());
    };
    assert!(toast.action.is_none(), "{toast:?}");
    assert_eq!(toast.text, Text::raw("disk full"));
    assert_eq!(mock.seen(FORGET), 1);
}

/// The grid of another tab, then this one read again.
fn leave_and_return(app: &mut AppModel, ctx: &Context) {
    for tab in ["riot", "steam"] {
        app.apply_one(ctx, Action::TabChange(tab.into()));
        wait(app, ctx, settled);
    }
}

#[test]
fn a_refresh_keeps_the_account_hidden() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    leave_and_return(&mut app, &ctx);
    dress(&mut app, &ctx, OTHER);
    let before = kept(&app, OTHER);
    forget(&mut app, &ctx, OTHER);
    let reads = mock.seen(READ);
    app.apply_one(&ctx, Action::Refresh);
    wait(&mut app, &ctx, |app| {
        settled(app) && mock.seen(READ) > reads
    });
    assert!(!shows(&app, OTHER));
    leave_and_return(&mut app, &ctx);
    assert!(!shows(&app, OTHER));
    click_undo(&mut app, &ctx);
    assert!(shows(&app, OTHER));
    assert_eq!(kept(&app, OTHER), before);
    assert_eq!(mock.seen(FORGET), 0);
}

// A read started before the forget still listed the account, and its card came
// back once the forget had ended.
#[test]
fn a_forget_replaces_the_read_under_way() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    forget(&mut app, &ctx, OTHER);
    let mut held = HeldCommands::new(&mock);
    held.hold(READ);
    app.apply_one(&ctx, Action::Refresh);
    wait(&mut app, &ctx, |_| mock.waiting(READ) == 1);
    run_out(&mut app, &ctx);
    wait(&mut app, &ctx, |app| !app.undo.forgetting());
    assert_eq!(mock.seen(FORGET), 1);
    // The answer of the older of the two is dropped.
    wait(&mut app, &ctx, |_| mock.waiting(READ) == 2);
}

#[test]
fn a_hidden_account_is_chosen_nowhere() {
    let ctx = Context::default();
    let (mut app, _) = app(&ctx);
    app.shortcuts = crate::app::shortcuts::Shortcuts::mock(&[]);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    wait(&mut app, &ctx, |app| {
        !app.shortcuts_view().picker.is_empty()
    });
    app.toggle_settings_panel();
    app.apply_one(&ctx, Action::OpenPersonas);
    wait(&mut app, &ctx, |app| {
        let panel = app.personas.panel.as_ref();
        panel.is_some_and(|p| !p.choices("steam").is_empty())
    });
    let loader = &app.booted().unwrap().accounts.loading.loader;
    let name = loader.account(OTHER).unwrap().display_name.clone();
    let everywhere = |app: &AppModel| {
        let panel = app.personas.panel.as_ref().unwrap();
        let bindable = ShortcutTarget::Account {
            platform_id: "steam".into(),
            account_id: OTHER.into(),
        };
        let picker = app.shortcuts_view().picker;
        [
            shows(app, OTHER),
            !super::palette::results(app, &name).is_empty(),
            panel.choices("steam").iter().any(|a| a.id == OTHER),
            picker.iter().any(|(_, target)| *target == bindable),
        ]
    };
    assert_eq!(everywhere(&app), [true; 4]);
    forget(&mut app, &ctx, OTHER);
    assert_eq!(everywhere(&app), [false; 4]);
    click_undo(&mut app, &ctx);
    draw(&mut app, &ctx);
    assert_eq!(everywhere(&app), [true; 4]);
}

// A game started during the 10 seconds: Steam refuses to close it.
#[test]
fn a_late_game_shows_the_card_again_and_asks() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    forget(&mut app, &ctx, OTHER);
    mock.run_steam_game("Hades");
    run_out(&mut app, &ctx);
    wait(&mut app, &ctx, |app| app.confirm_mount.is_some());
    assert!(shows(&app, OTHER));
    let dialog = app.dialogs.confirm_dialog().unwrap();
    assert_eq!(dialog.message.param("game"), Some(&"Hades".into()));

    app.apply_confirm_dialog(&ctx, app.confirm_mount.unwrap(), DialogEvent::Confirm);
    wait(&mut app, &ctx, |app| !shows(app, OTHER));
    run_out(&mut app, &ctx);
    wait(&mut app, &ctx, |app| !app.undo.forgetting());
    assert!(!shows(&app, OTHER));
    assert!(app.dialogs.confirm_dialog().is_none(), "asked twice");
}

/// Operations that hold the launchers, whatever their platform.
const HOLDERS: [Operation; 6] = [
    ("switch on another tab", SWITCH, |app, ctx| {
        app.apply_one(ctx, Action::TabChange("riot".into()));
        wait(app, ctx, settled);
        let loader = &app.booted().unwrap().accounts.loading.loader;
        let current = loader.current_account_id();
        let mut others = loader.loaded_accounts().iter();
        let other = others.find(|a| Some(a.id.as_str()) != current);
        let account = other.unwrap().clone();
        assert!(app.switch_account(&account));
        app.apply_one(ctx, Action::TabChange("steam".into()));
        wait(app, ctx, |app| {
            !app.booted().unwrap().accounts.loading.loader.loading()
        });
    }),
    ("persona", SWITCH, |app, _| {
        let persona = persona(app, THIRD);
        app.start_persona(persona);
    }),
    ("menu switch", SWITCH, |app, _| {
        let task = PlatformTask::SteamSwitchMode {
            username: "third".into(),
            steam_id: THIRD.into(),
            mode: "invisible".into(),
        };
        assert!(app.run_platform_task(task, CloseGame::NO));
    }),
    ("menu", "steam_clear_browser_cache", |app, _| {
        assert!(app.run_platform_task(PlatformTask::SteamClearBrowserCache, CloseGame::NO));
    }),
    ("add", "platform_begin_setup", |app, ctx| {
        let status = json!({
            "setupId": "steam-new",
            "state": "waiting_for_login",
            "accountId": "",
            "accountDisplayName": "",
            "errorMessage": ""
        });
        app.mock.as_ref().unwrap().set_setup(Some(vec![status]));
        app.apply_one(ctx, Action::AddAccount);
    }),
    ("bulk edit", "steam_bulk_edit", |app, ctx| {
        app.toggle_bulk_edit();
        app.booted.as_mut().unwrap().bulk.toggle_account(THIRD);
        app.apply_bulk(ctx, BulkEvent::Next);
        wait(app, ctx, |app| !app.booted().unwrap().bulk.is_busy());
        let bulk = &mut app.booted.as_mut().unwrap().bulk;
        bulk.bar_mut().unwrap().do_not_disturb = TriState::Enabled;
        app.apply_bulk(ctx, BulkEvent::Apply);
    }),
];

// Regression: the forget gives up after 2 s behind an operation that holds
// the launchers, and its card came back with an error.
#[test]
fn a_forget_waits_for_the_operation_under_way() {
    for (name, command, start) in HOLDERS {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        let mut held = HeldCommands::new(&mock);
        held.hold(command);
        start(&mut app, &ctx);
        wait(&mut app, &ctx, |_| mock.waiting(command) == 1);
        forget(&mut app, &ctx, OTHER);
        run_out(&mut app, &ctx);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), 0, "{name}: forgot under it");
        assert!(!shows(&app, OTHER), "{name}");
        held.release(command);
        wait(&mut app, &ctx, |app| !app.undo.forgetting());
        assert_eq!(mock.seen(FORGET), 1, "{name}");
    }
}

#[test]
fn a_switch_refused_as_busy_leaves_the_offer() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    let mut held = HeldCommands::new(&mock);
    held.hold(SWITCH);
    let persona = persona(&mut app, THIRD);
    app.start_persona(persona);
    wait(&mut app, &ctx, |_| mock.waiting(SWITCH) == 1);
    forget(&mut app, &ctx, OTHER);
    let start = app.switch_loaded_account(&ctx, CURRENT);
    assert!(matches!(start, SwitchStart::Refused));
    undo_toast(&app);
    assert!(app.waiting_switch.is_none());
}

#[test]
fn closing_forgets_once_the_operation_under_way_ended() {
    for (name, command, start) in HOLDERS {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        let mut held = HeldCommands::new(&mock);
        held.hold(command);
        start(&mut app, &ctx);
        wait(&mut app, &ctx, |_| mock.waiting(command) == 1);
        forget(&mut app, &ctx, OTHER);
        let early = std::thread::scope(|scope| {
            let release = scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                let early = mock.seen(FORGET);
                held.release(command);
                early
            });
            app.flush_on_close().unwrap();
            release.join().unwrap()
        });
        assert_eq!(early, 0, "{name}: forgot under it");
        assert_eq!(mock.seen(FORGET), 1, "{name}: never forgot");
        assert!(!app.undo.forgetting(), "{name}");
    }
}

// An operation that outlasts the close: the account stays, for the next start.
#[test]
fn closing_waits_no_longer_than_its_limit() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    let mut held = HeldCommands::new(&mock);
    held.hold(SWITCH);
    let persona = persona(&mut app, THIRD);
    app.start_persona(persona);
    wait(&mut app, &ctx, |_| mock.waiting(SWITCH) == 1);
    forget(&mut app, &ctx, OTHER);
    let before = folders(&app);
    let start = Instant::now();
    app.finish_forgets(Duration::from_millis(100));
    assert!(start.elapsed() >= Duration::from_millis(100));
    assert_eq!(mock.seen(FORGET), 0);
    assert_eq!(folders(&app), before);
}

#[test]
fn only_the_tray_ends_the_offer() {
    for to_tray in [false, true] {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        forget(&mut app, &ctx, OTHER);
        app.cover_to_hide(to_tray);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), usize::from(to_tray));
        if !to_tray {
            undo_toast(&app);
            // Its toast still runs out while the window is minimized.
            run_out(&mut app, &ctx);
        }
        wait(&mut app, &ctx, |app| !app.undo.forgetting());
        assert_eq!(mock.seen(FORGET), 1);
    }
}

/// The question about the running game, by its text, and the toasts.
fn game_told(app: &AppModel) -> (Option<String>, usize) {
    let question = app.dialogs.confirm_dialog();
    let key = question.and_then(|dialog| dialog.message.key_str());
    (key.map(str::to_owned), app.toasts().toasts().len())
}

// Regression: what waited silenced the refusal without asking itself.
#[test]
fn a_game_that_stops_the_forget_is_always_told_once() {
    let ways: [Operation; 3] = [
        // It touches no launcher.
        ("folder", "dialog.closeGameContinueMessage", |app, _| {
            let steam_id = THIRD.into();
            let task = PlatformTask::SteamOpenUserdata { steam_id };
            assert!(app.run_platform_task(task, CloseGame::NO));
        }),
        // These meet the game too.
        ("card", "dialog.closeGameMessage", |app, ctx| {
            app.switch_loaded_account(ctx, THIRD);
        }),
        ("persona", "dialog.closeGameMessage", |app, _| {
            let persona = persona(app, THIRD);
            app.start_persona(persona);
        }),
    ];
    for (name, question, start) in ways {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        forget(&mut app, &ctx, OTHER);
        mock.run_steam_game("Hades");
        start(&mut app, &ctx);
        wait(&mut app, &ctx, |app| {
            shows(app, OTHER) && app.dialogs.confirm_dialog().is_some()
        });
        wait(&mut app, &ctx, |app| {
            settled(app) && !app.booted().unwrap().personas.switching()
        });
        idle(&mut app, &ctx);
        assert_eq!(game_told(&app), (Some(question.into()), 0), "{name}");
    }
}

#[test]
fn the_newest_operation_alone_waits() {
    let ctx = Context::default();
    let (mut app, mock) = app(&ctx);
    forget(&mut app, &ctx, OTHER);
    let mut held = HeldCommands::new(&mock);
    held.hold(FORGET);
    link(&mut app, THIRD);
    wait(&mut app, &ctx, |app| app.link_waits_for_add());
    let cache = PlatformTask::SteamClearBrowserCache;
    assert!(app.run_platform_task(cache, CloseGame::NO));
    wait(&mut app, &ctx, |app| !app.deep_links.controller.is_busy());
    let toasts = app.toasts().toasts();
    let dropped = Some("toast.deepLinkDropped");
    assert!(toasts.iter().any(|t| t.text.key_str() == dropped));
    held.release(FORGET);
    wait(&mut app, &ctx, |_| {
        mock.seen("steam_clear_browser_cache") == 1
    });
    idle(&mut app, &ctx);
    assert_eq!(mock.seen(SWITCH), 0, "both ran");
}

/// "Forget" confirmed for OTHER, Steam not yet asked for a running game.
fn asking(app: &mut AppModel, ctx: &Context, mock: &Arc<MockBackend>) -> HeldCommands {
    let mut held = HeldCommands::new(mock);
    held.hold(GAME);
    let task = PlatformTask::Forget {
        platform_id: "steam".into(),
        account_id: OTHER.into(),
        toast: Text::key("steam.forgotAccount"),
    };
    assert!(app.run_platform_task(task, CloseGame::NO));
    wait(app, ctx, |_| mock.waiting(GAME) == 1);
    held
}

#[test]
fn an_operation_on_the_account_drops_a_forget_that_still_asks() {
    let ways: [Way; 3] = [
        ("card", |app, ctx| {
            app.switch_loaded_account(ctx, OTHER);
        }),
        ("menu", |app, _| {
            let steam_id = OTHER.into();
            let task = PlatformTask::SteamOpenUserdata { steam_id };
            assert!(app.run_platform_task(task, CloseGame::NO));
        }),
        ("persona", |app, _| {
            let persona = persona(app, OTHER);
            app.start_persona(persona);
        }),
    ];
    for (name, start) in ways {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        let mut held = asking(&mut app, &ctx, &mock);
        start(&mut app, &ctx);
        held.release(GAME);
        idle(&mut app, &ctx);
        run_out(&mut app, &ctx);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(FORGET), 0, "{name}");
        assert!(shows(&app, OTHER), "{name}");
    }
}

#[test]
fn another_operation_waits_for_a_forget_that_still_asks() {
    for (name, command, start) in OPERATIONS {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        dress(&mut app, &ctx, OTHER);
        let mut held = asking(&mut app, &ctx, &mock);
        held.hold(FORGET);
        start(&mut app, &ctx);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(command), 0, "{name}: ran under the question");
        held.release(GAME);
        wait(&mut app, &ctx, |_| mock.waiting(FORGET) == 1);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(command), 0, "{name}: ran under the forget");
        held.release(FORGET);
        wait(&mut app, &ctx, |_| mock.seen(command) == 1);
        assert_eq!(mock.seen(FORGET), 1, "{name}");
    }
}

// Regression: the key was told of a failure, then the switch ran.
#[test]
fn a_yes_about_a_game_waits_for_the_forget_of_another_platform() {
    for leaves in [false, true] {
        let ctx = Context::default();
        let (mut app, mock) = app(&ctx);
        app.apply_one(&ctx, Action::TabChange("riot".into()));
        wait(&mut app, &ctx, settled);
        let accounts = &app.booted().unwrap().accounts;
        let account_id = accounts.loading.loader.accounts()[0].id.clone();
        let task = PlatformTask::Forget {
            platform_id: "riot".into(),
            account_id,
            toast: Text::key("steam.forgotAccount"),
        };
        assert!(app.run_platform_task(task, CloseGame::NO));
        mock.run_steam_game("Hades");
        link(&mut app, THIRD);
        wait(&mut app, &ctx, |app| app.confirm_mount.is_some());
        let mut held = HeldCommands::new(&mock);
        held.hold(FORGET);
        run_out(&mut app, &ctx);
        wait(&mut app, &ctx, |_| mock.waiting(FORGET) == 1);
        app.apply_confirm_dialog(&ctx, app.confirm_mount.unwrap(), DialogEvent::Confirm);
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(SWITCH), 1, "ran under the forget");
        assert!(app.deep_links.controller.is_busy(), "answered too early");
        if leaves {
            app.apply_one(&ctx, Action::TabChange("riot".into()));
        }
        held.release(FORGET);
        wait(&mut app, &ctx, |app| !app.deep_links.controller.is_busy());
        idle(&mut app, &ctx);
        assert_eq!(mock.seen(SWITCH), if leaves { 1 } else { 2 });
        let switched = Some("toast.deepLinkSwitched");
        let toasts = app.toasts().toasts();
        let told = toasts.iter().any(|t| t.text.key_str() == switched);
        assert_eq!(told, !leaves, "{toasts:?}");
    }
}
