//! The account the grid marks as current follows every operation that can
//! change it, whichever part of the app started it.

use super::held::HeldCommands;
use super::palette::{fixture, frame, settle};
use super::*;
use crate::app::personas::PersonasEvent;
use accshift_app::actions::AppEffect;
use accshift_app::menu::PlatformTask;

const OTHER: &str = "76561198100000002";

fn current(app: &AppModel) -> Option<String> {
    let loader = &app.booted().unwrap().accounts.loading.loader;
    loader.current_account_id().map(str::to_string)
}

fn account(app: &AppModel, id: &str) -> PlatformAccount {
    let loader = &app.booted().unwrap().accounts.loading.loader;
    loader.account(id).unwrap().clone()
}

#[test]
fn a_persona_switch_moves_the_mark_on_the_visible_tab() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    assert_ne!(current(&app).as_deref(), Some(OTHER));
    app.apply_personas(&ctx, PersonasEvent::Switch("duo".into()));
    let ticket = app.dialogs.pending_confirm().unwrap();
    app.settle_persona_confirm(ticket, true);
    assert!(app.booted().unwrap().personas.switching());
    pump::until(&mut app, &ctx, frame, |app| {
        !app.booted().unwrap().personas.switching()
    });
    settle(&mut app, &ctx);
    assert_eq!(current(&app).as_deref(), Some(OTHER));
}

#[test]
fn a_failed_persona_switch_reads_the_account_again() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    let reads = mock.seen("platform_get_startup_snapshot");
    assert!(mock.fail("platform_switch_account", Some("client stopped")));
    app.apply_personas(&ctx, PersonasEvent::Switch("duo".into()));
    let ticket = app.dialogs.pending_confirm().unwrap();
    app.settle_persona_confirm(ticket, true);
    pump::until(&mut app, &ctx, frame, |app| {
        !app.booted().unwrap().personas.switching()
    });
    settle(&mut app, &ctx);
    assert_eq!(mock.seen("platform_get_startup_snapshot"), reads + 1);
}

#[test]
fn a_steam_menu_switch_moves_the_mark() {
    let username = |app: &AppModel| account(app, OTHER).username;
    type Task = fn(String) -> PlatformTask;
    let tasks: [Task; 3] = [
        |username| PlatformTask::SteamOpenClient {
            username,
            steam_id: OTHER.into(),
            force_restart: true,
        },
        |username| PlatformTask::SteamSwitchMode {
            username,
            steam_id: OTHER.into(),
            mode: "invisible".into(),
        },
        |username| PlatformTask::SteamRunGame {
            username,
            steam_id: OTHER.into(),
            app_id: "730".into(),
            game_name: "Counter-Strike 2".into(),
            remember: None,
        },
    ];
    for task in tasks {
        let ctx = Context::default();
        let mut app = fixture(&ctx);
        let mock = app.mock.clone().unwrap();
        let reads = mock.seen("platform_get_startup_snapshot");
        let task = task(username(&app));
        app.apply_effects(&ctx, vec![AppEffect::RunPlatformTask(task)]);
        assert!(app.menu_switch.is_some());
        pump::until(&mut app, &ctx, frame, |app| app.menu_switch.is_none());
        settle(&mut app, &ctx);
        assert_eq!(mock.seen("platform_get_startup_snapshot"), reads + 1);
        // The mock starts no game: only the plain switches move its account.
        if mock.seen("platform_switch_account") > 0 {
            assert_eq!(current(&app).as_deref(), Some(OTHER));
        }
    }
}

#[test]
fn a_switch_that_ends_on_its_reopened_tab_moves_the_mark() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    let mut held = HeldCommands::new(&mock);
    held.hold("platform_switch_account");
    let target = account(&app, OTHER);
    assert!(app.switch_account(&target));
    app.apply_one(&ctx, Action::TabChange("roblox".into()));
    app.apply_one(&ctx, Action::TabChange("steam".into()));
    pump::until(&mut app, &ctx, frame, |app| {
        !app.booted().unwrap().accounts.loading.loads_in_flight()
    });
    assert_ne!(current(&app).as_deref(), Some(OTHER));
    held.release("platform_switch_account");
    settle(&mut app, &ctx);
    assert_eq!(current(&app).as_deref(), Some(OTHER));
}
