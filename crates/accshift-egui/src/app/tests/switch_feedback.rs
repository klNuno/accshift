//! What a refused, delayed or failed switch tells the user.

use super::held::HeldCommands;
use super::palette::{fixture, frame, settle};
use super::*;
use crate::ui::components::toast::ToastEvent;
use serde_json::json;

const OTHER: &str = "76561198100000002";
const SWITCH: &str = "platform_switch_account";

fn toast_keys(app: &AppModel) -> Vec<String> {
    let toasts = app.toasts().toasts().iter();
    toasts
        .filter_map(|t| t.text.key_str().map(str::to_string))
        .collect()
}

fn busy_on(app: &AppModel, platform: &str) -> bool {
    app.toasts().toasts().iter().any(|t| {
        t.text.key_str() == Some("personas.switchBusy")
            && t.text.param("platform") == Some(&platform.into())
    })
}

/// Steam switches to its other account, then the Roblox tab shows.
fn roblox_during_a_steam_switch(ctx: &Context) -> (AppModel, HeldCommands) {
    let mut app = fixture(ctx);
    let mut held = HeldCommands::new(&app.mock.clone().unwrap());
    held.hold(SWITCH);
    app.apply_one(ctx, Action::AccountSwitch(OTHER.into()));
    app.apply_one(ctx, Action::TabChange("roblox".into()));
    pump::until(&mut app, ctx, frame, |app| {
        !app.booted().unwrap().accounts.loading.loads_in_flight()
    });
    (app, held)
}

#[test]
fn a_card_refused_by_another_switch_says_so() {
    let ctx = Context::default();
    let (mut app, _held) = roblox_during_a_steam_switch(&ctx);
    app.apply_one(&ctx, Action::AccountSwitch("12345".into()));
    assert!(busy_on(&app, "Steam"), "{:?}", toast_keys(&app));
    assert_eq!(app.mock.as_ref().unwrap().seen(SWITCH), 1);
}

#[test]
fn an_add_waits_for_the_switch_and_says_so() {
    let ctx = Context::default();
    let (mut app, _held) = roblox_during_a_steam_switch(&ctx);
    app.apply_one(&ctx, Action::AddAccount);
    assert!(busy_on(&app, "Steam"), "{:?}", toast_keys(&app));
    assert_eq!(app.mock.as_ref().unwrap().seen("platform_begin_setup"), 0);
}

#[test]
fn a_switch_starts_after_the_add_it_cancels() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    mock.set_setup(Some(vec![json!({
        "setupId": "steam-new",
        "state": "waiting_for_login",
        "accountId": "",
        "accountDisplayName": "",
        "errorMessage": ""
    })]));
    let mut held = HeldCommands::new(&mock);
    // The change of mind comes before the add even answered.
    held.hold("platform_begin_setup");
    held.hold("platform_cancel_setup");
    app.apply_one(&ctx, Action::AddAccount);
    app.apply_one(&ctx, Action::AccountSwitch(OTHER.into()));
    assert!(!app.booted().unwrap().accounts.loading.loader.switching());
    held.release("platform_begin_setup");
    pump::until(&mut app, &ctx, frame, |_| {
        mock.waiting("platform_cancel_setup") == 1
    });
    frame(&mut app, &ctx);
    assert_eq!(mock.seen(SWITCH), 0);
    held.release("platform_cancel_setup");
    pump::until(&mut app, &ctx, frame, |_| mock.seen(SWITCH) == 1);
    settle(&mut app, &ctx);
    let loader = &app.booted().unwrap().accounts.loading.loader;
    assert_eq!(loader.current_account_id(), Some(OTHER));
}

fn failed_switch(ctx: &Context, error: &str) -> AppModel {
    let mut app = fixture(ctx);
    let mock = app.mock.clone().unwrap();
    assert!(mock.fail(SWITCH, Some(error)));
    app.apply_one(ctx, Action::AccountSwitch(OTHER.into()));
    settle(&mut app, ctx);
    app
}

#[test]
fn a_failed_switch_opens_the_logs_and_keeps_its_retry() {
    let ctx = Context::default();
    let mut app = failed_switch(&ctx, "os error 5");
    let mock = app.mock.clone().unwrap();
    let toast = app.toasts().toasts()[0].clone();
    assert_eq!(toast.text.key_str(), Some("toast.switchTargetFailed"));
    assert!(toast.logs);
    assert_eq!(toast.action.unwrap().id, format!("switch:steam:{OTHER}"));
    app.apply_one(&ctx, Action::Toast(ToastEvent::OpenLogs));
    pump::until(&mut app, &ctx, frame, |app| app.logs_job.is_none());
    assert_eq!(mock.seen("open_logs_folder"), 1);
    assert_eq!(app.toasts().toasts().len(), 1);
}

#[test]
fn a_switch_without_its_client_leads_to_the_platform_settings() {
    let ctx = Context::default();
    let app = failed_switch(&ctx, "Could not locate Steam executable");
    let toast = &app.toasts().toasts()[0];
    assert_eq!(toast.text.key_str(), Some("toast.addAccountClientMissing"));
    assert_eq!(toast.action.as_ref().unwrap().id, "platforms");
    assert!(!toast.logs);
}
