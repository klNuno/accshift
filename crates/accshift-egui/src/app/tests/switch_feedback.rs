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

/// An add whose cancel is held at the launcher: a switch has to wait for it.
fn add_being_cancelled(ctx: &Context, mut app: AppModel) -> (AppModel, HeldCommands) {
    let mock = app.mock.clone().unwrap();
    mock.set_setup(Some(vec![json!({
        "setupId": "steam-new",
        "state": "waiting_for_login",
        "accountId": "",
        "accountDisplayName": "",
        "errorMessage": ""
    })]));
    let mut held = HeldCommands::new(&mock);
    app.apply_one(ctx, Action::AddAccount);
    pump::until(&mut app, ctx, frame, |app| {
        app.booted().unwrap().accounts.add_flow.is_active()
            && !app.booted().unwrap().accounts.add_settling()
    });
    held.hold("platform_cancel_setup");
    app.apply_one(ctx, Action::CancelSetup);
    pump::until(&mut app, ctx, frame, |_| {
        mock.waiting("platform_cancel_setup") == 1
    });
    assert!(app.booted().unwrap().accounts.add_settling());
    (app, held)
}

/// The global shortcut of `account` on `platform`.
fn shortcut(app: &mut AppModel, platform: &str, account: &str) {
    app.deep_links.controller.on_shortcut(
        accshift_app::lifecycle::deep_link::DeepLinkSwitchRequest {
            platform_id: platform.into(),
            account_ref: account.into(),
        },
        Instant::now(),
    );
}

fn frames(app: &mut AppModel, ctx: &Context) {
    for _ in 0..4 {
        frame(app, ctx);
    }
}

#[test]
fn a_shortcut_that_waits_for_an_add_answers_with_its_real_result() {
    // Regression: the switch that waited counted as refused, so the walk
    // ended before the switch ran.
    let ctx = Context::default();
    let app = fixture(&ctx);
    let (mut app, mut held) = add_being_cancelled(&ctx, app);
    let mock = app.mock.clone().unwrap();
    shortcut(&mut app, "steam", OTHER);
    frames(&mut app, &ctx);
    assert_eq!(mock.seen(SWITCH), 0);
    assert!(
        app.deep_links.controller.is_busy(),
        "WAITING_LINK: ended before its switch ran"
    );
    held.release("platform_cancel_setup");
    pump::until(&mut app, &ctx, frame, |app| {
        !app.deep_links.controller.is_busy()
    });
    assert_eq!(mock.seen(SWITCH), 1);
    assert!(
        toast_keys(&app).contains(&"toast.deepLinkSwitched".to_string()),
        "{:?}",
        toast_keys(&app)
    );
}

/// A Stream Deck press for `account`, its confirm dialog accepted.
fn deck_press(app: &mut AppModel, ctx: &Context, account: &str) {
    let b = app.booted.as_mut().unwrap();
    let mut settings = b.stores.settings().clone();
    settings.deep_links_enabled = true;
    b.stores.save_settings(&settings);
    let token = "ab".repeat(32);
    let url = format!("accshift://switch/steam/{account}?deck={token}");
    app.open_urls(ctx, &[url]);
    pump::until(app, ctx, frame, |app| app.confirm_mount.is_some());
    let mount = app.confirm_mount.unwrap();
    app.apply_confirm_dialog(ctx, mount, DialogEvent::Confirm);
    frames(app, ctx);
}

#[test]
fn a_link_waits_for_an_add_and_answers_with_its_real_result() {
    // Regression: an external link started its switch while the add still
    // held the launcher.
    let ctx = Context::default();
    let app = fixture(&ctx);
    let (mut app, mut held) = add_being_cancelled(&ctx, app);
    let mock = app.mock.clone().unwrap();
    deck_press(&mut app, &ctx, OTHER);
    assert_eq!(mock.seen(SWITCH), 0, "LINK_OVER_ADD: the link did not wait");
    assert!(app.deep_links.controller.is_busy());
    assert!(app.deep_links.replies.is_empty());
    held.release("platform_cancel_setup");
    pump::until(&mut app, &ctx, frame, |app| {
        !app.deep_links.controller.is_busy()
    });
    assert_eq!(mock.seen(SWITCH), 1);
    assert!(
        toast_keys(&app).contains(&"toast.deckSteamUnverified".to_string()),
        "{:?}",
        toast_keys(&app)
    );
}

#[test]
fn a_key_whose_launcher_did_not_start_is_told_only_that() {
    use accshift_app::lifecycle::deep_link::DeckResult;
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    let error = "The account is switched, but its launcher did not start: refused";
    assert!(mock.fail(SWITCH, Some(error)));
    deck_press(&mut app, &ctx, OTHER);
    pump::until(&mut app, &ctx, frame, |app| {
        !app.deep_links.controller.is_busy()
    });
    assert_eq!(toast_keys(&app), ["toast.switchedNotStarted"]);
    assert_eq!(app.deep_links.replies, [DeckResult::NotStarted]);
}

#[test]
fn a_dropped_waiting_link_answers_that_it_did_not_switch() {
    use accshift_app::lifecycle::deep_link::DeckResult;
    for (lock, answer) in [(false, DeckResult::Failed), (true, DeckResult::Refused)] {
        let ctx = Context::default();
        let app = fixture(&ctx);
        let (mut app, mut held) = add_being_cancelled(&ctx, app);
        deck_press(&mut app, &ctx, OTHER);
        assert!(app.deep_links.controller.is_busy());
        if lock {
            let b = app.booted.as_mut().unwrap();
            b.secure.handle_backend_locked();
        } else {
            app.apply_one(&ctx, Action::TabChange("roblox".into()));
        }
        frames(&mut app, &ctx);
        assert_eq!(app.deep_links.replies, [answer]);
        assert!(!app.deep_links.controller.is_busy());
        held.release("platform_cancel_setup");
        frames(&mut app, &ctx);
        assert_eq!(app.mock.as_ref().unwrap().seen(SWITCH), 0);
    }
}

#[test]
fn a_shortcut_that_waited_for_nothing_says_so() {
    // Regression: only a deck was told, and the shortcut looked dead.
    let dropped = "toast.deepLinkDropped".to_string();
    for lock in [false, true] {
        let ctx = Context::default();
        let app = fixture(&ctx);
        let (mut app, mut held) = add_being_cancelled(&ctx, app);
        shortcut(&mut app, "steam", OTHER);
        pump::until(&mut app, &ctx, frame, |app| app.link_waits_for_add());
        assert!(!toast_keys(&app).contains(&dropped));
        if lock {
            let b = app.booted.as_mut().unwrap();
            b.secure.handle_backend_locked();
        } else {
            app.apply_one(&ctx, Action::TabChange("roblox".into()));
        }
        frames(&mut app, &ctx);
        // The lock screen answers by itself, and names nobody.
        assert_eq!(toast_keys(&app).contains(&dropped), !lock);
        assert!(!app.deep_links.controller.is_busy());
        held.release("platform_cancel_setup");
        frames(&mut app, &ctx);
        assert_eq!(app.mock.as_ref().unwrap().seen(SWITCH), 0);
    }
}

#[test]
fn a_card_clicked_over_a_waiting_link_answers_the_link() {
    use accshift_app::lifecycle::deep_link::DeckResult;
    let ctx = Context::default();
    let app = fixture(&ctx);
    let (mut app, mut held) = add_being_cancelled(&ctx, app);
    let mock = app.mock.clone().unwrap();
    deck_press(&mut app, &ctx, OTHER);
    let accounts = app.booted().unwrap().accounts.loading.loader.accounts();
    let clicked = accounts.iter().find(|a| a.id != OTHER).unwrap().id.clone();
    app.apply_one(&ctx, Action::AccountSwitch(clicked.clone()));
    frames(&mut app, &ctx);
    assert_eq!(app.deep_links.replies, [DeckResult::Failed]);
    held.release("platform_cancel_setup");
    pump::until(&mut app, &ctx, frame, |_| mock.seen(SWITCH) == 1);
    settle(&mut app, &ctx);
    let loader = &app.booted().unwrap().accounts.loading.loader;
    assert_eq!(loader.current_account_id(), Some(clicked.as_str()));
}

/// A deck press for `OTHER` that a running game held back, its question open.
fn deck_press_over_a_game(ctx: &Context) -> AppModel {
    let mut app = fixture(ctx);
    app.mock.as_ref().unwrap().run_steam_game("Hades");
    deck_press(&mut app, ctx, OTHER);
    pump::until(&mut app, ctx, frame, |app| {
        app.running_game.is_some() && app.confirm_mount.is_some()
    });
    app
}

fn answer(app: &mut AppModel, ctx: &Context, event: DialogEvent) {
    let mount = app.confirm_mount.unwrap();
    app.apply_confirm_dialog(ctx, mount, event);
}

#[test]
fn a_link_waits_for_the_answer_about_a_running_game() {
    // Regression: the key was told of a failure while the question was open,
    // then the yes switched.
    let ctx = Context::default();
    let mut app = deck_press_over_a_game(&ctx);
    let mock = app.mock.clone().unwrap();
    assert!(app.deep_links.replies.is_empty(), "GAME_LINK: answered");
    assert!(app.deep_links.controller.is_busy());

    // Another game by then: the key waits for that answer too.
    mock.run_steam_game("Portal 2");
    answer(&mut app, &ctx, DialogEvent::Confirm);
    pump::until(&mut app, &ctx, frame, |app| {
        mock.seen(SWITCH) == 2 && app.running_game.is_some() && app.confirm_mount.is_some()
    });
    assert!(app.deep_links.replies.is_empty());

    answer(&mut app, &ctx, DialogEvent::Confirm);
    pump::until(&mut app, &ctx, frame, |app| {
        !app.deep_links.controller.is_busy()
    });
    assert_eq!(mock.seen(SWITCH), 3);
    assert!(app.deep_links.replies.is_empty());
    assert!(
        toast_keys(&app).contains(&"toast.deckSteamUnverified".to_string()),
        "{:?}",
        toast_keys(&app)
    );
}

#[test]
fn a_link_whose_game_stays_answers_that_it_did_not_switch() {
    use accshift_app::lifecycle::deep_link::DeckResult;
    for moved in [false, true] {
        let ctx = Context::default();
        let mut app = deck_press_over_a_game(&ctx);
        let mock = app.mock.clone().unwrap();
        let event = if moved {
            // The yes comes too late: its account is no longer shown.
            app.apply_one(&ctx, Action::TabChange("roblox".into()));
            DialogEvent::Confirm
        } else {
            DialogEvent::Cancel
        };
        answer(&mut app, &ctx, event);
        frames(&mut app, &ctx);
        assert_eq!(app.deep_links.replies, [DeckResult::Failed]);
        assert!(!app.deep_links.controller.is_busy());
        assert_eq!(mock.seen(SWITCH), 1);
    }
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
fn a_retry_during_another_switch_says_so() {
    let ctx = Context::default();
    let mut app = failed_switch(&ctx, "os error 5");
    let mock = app.mock.clone().unwrap();
    let id = app.toasts().toasts()[0].id;
    assert!(mock.fail(SWITCH, None));
    let mut held = HeldCommands::new(&mock);
    held.hold(SWITCH);
    app.apply_one(&ctx, Action::TabChange("roblox".into()));
    settle(&mut app, &ctx);
    app.apply_one(&ctx, Action::AccountSwitch("12345".into()));
    pump::until(&mut app, &ctx, frame, |_| mock.waiting(SWITCH) == 1);
    app.apply_one(&ctx, Action::Toast(ToastEvent::Action(id)));
    assert!(
        busy_on(&app, "Roblox"),
        "SILENT_RETRY: {:?}",
        toast_keys(&app)
    );
    // The retry stays for after.
    let mut toasts = app.toasts().toasts().iter();
    assert!(toasts.any(|t| t.id == id && t.action.is_some()));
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

fn shown_switching(app: &AppModel, id: &str) -> bool {
    let b = app.booted().unwrap();
    let mut cards = b
        .accounts
        .view
        .items()
        .iter()
        .filter_map(|item| match item {
            accshift_app::display::DisplayItem::Account(card) => Some(card),
            _ => None,
        });
    cards.any(|card| card.account.id == id && card.switching)
}

#[test]
fn a_waiting_card_shows_its_switch_until_it_is_dropped() {
    let ctx = Context::default();
    let app = fixture(&ctx);
    let (mut app, mut held) = add_being_cancelled(&ctx, app);
    app.apply_one(&ctx, Action::AccountSwitch(OTHER.into()));
    frame(&mut app, &ctx);
    assert!(
        shown_switching(&app, OTHER),
        "WAITING_CARD: nothing shows on the card"
    );
    // Leaving the tab drops it: the card goes back, with no message.
    app.apply_one(&ctx, Action::TabChange("roblox".into()));
    frame(&mut app, &ctx);
    app.apply_one(&ctx, Action::TabChange("steam".into()));
    pump::until(&mut app, &ctx, frame, |app| {
        !app.booted().unwrap().accounts.loading.loads_in_flight()
    });
    assert!(!shown_switching(&app, OTHER));
    held.release("platform_cancel_setup");
    settle(&mut app, &ctx);
    frames(&mut app, &ctx);
    assert_eq!(app.mock.as_ref().unwrap().seen(SWITCH), 0);
    assert!(toast_keys(&app).is_empty(), "{:?}", toast_keys(&app));
}
