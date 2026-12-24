use super::*;
use accshift_app::lifecycle::deep_link::{DeckAction, DeckResult};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn link(id: &str) -> String {
    format!("accshift://switch/steam/{id}?deck={TOKEN}")
}

#[test]
fn deck_launch_is_not_a_confirmed_login() {
    let mut app = App::new("steam");
    app.run(&mut started(), &link("account-1"));
    assert_eq!(app.events[0], "confirm:account-1:Steam");
    assert_eq!(app.events[1], "switch:account-1");
    assert!(app.events[2].starts_with("deck:VerifySteam"));
    assert!(!app
        .events
        .iter()
        .any(|e| e.contains("toast.deepLinkSwitched")));
}

#[test]
fn deck_missing_id_does_not_fall_back_to_another_accounts_name() {
    let mut app = App::new("steam");
    app.run(&mut started(), &link("alice"));
    assert!(!app.events.iter().any(|e| e.starts_with("switch:")));
    assert!(app.events.last().unwrap().contains("Failed"));
}

#[test]
fn deck_pin_disabled_links_and_cancel_all_decline_without_switching() {
    for (locked, enabled, confirm) in [
        (true, true, true),
        (false, false, true),
        (false, true, false),
    ] {
        let mut app = App::new("steam");
        app.pin_locked = locked;
        app.settings = settings(enabled);
        app.confirm = confirm;
        app.run(&mut started(), &link("account-1"));
        assert!(app.events.last().unwrap().contains("Refused"));
        assert!(!app.events.iter().any(|e| e.starts_with("switch:")));
    }
}

#[test]
fn deck_switch_whose_launcher_did_not_start_is_no_failure() {
    let app = App::new("steam");
    let mut controller = started();
    let now = Instant::now();
    controller.on_urls(&[link("account-1")], now);
    controller.poll(&app.view(), now);
    controller.answer(DeepLinkAnswer::Confirmed(true), &app.view(), now);
    let done = controller.answer(DeepLinkAnswer::NotStarted, &app.view(), now);
    assert!(
        matches!(
            done.as_slice(),
            [DeepLinkAction::Deck(DeckAction::Reply(
                _,
                DeckResult::NotStarted
            ))]
        ),
        "{done:?}"
    );
}

#[test]
fn deck_failed_switch_cannot_confirm_or_leak_into_the_queued_request() {
    let app = App::new("steam");
    let mut controller = started();
    let now = Instant::now();
    let first = link("account-1");
    let second = first.replace(TOKEN, &"a".repeat(64));
    controller.on_urls(&[first, second], now);
    assert!(matches!(
        controller.poll(&app.view(), now).as_slice(),
        [DeepLinkAction::Confirm { .. }]
    ));
    let answer =
        |controller: &mut DeepLinkController, answer| controller.answer(answer, &app.view(), now);
    assert!(matches!(
        answer(&mut controller, DeepLinkAnswer::Confirmed(true)).as_slice(),
        [DeepLinkAction::Switch(_)]
    ));
    let failed = answer(&mut controller, DeepLinkAnswer::Switched(false));
    let [DeepLinkAction::Deck(DeckAction::Reply(a, DeckResult::Failed)), DeepLinkAction::Confirm { .. }] =
        failed.as_slice()
    else {
        panic!()
    };
    let refused = answer(&mut controller, DeepLinkAnswer::Confirmed(false));
    let [DeepLinkAction::Deck(DeckAction::Reply(b, DeckResult::Refused))] = refused.as_slice()
    else {
        panic!()
    };
    assert_ne!(a, b);
    assert!(controller.poll(&app.view(), now).is_empty());
}

#[test]
fn deck_displaced_by_a_third_link_is_released_once_without_switching() {
    let mut controller = started();
    let plain = "accshift://switch/steam/account-1".to_string();
    controller.on_urls(&[plain.clone(), link("account-1"), plain], Instant::now());
    assert_eq!(controller.take_displaced_deck_requests().len(), 1);
    assert!(controller.take_displaced_deck_requests().is_empty());
    let mut app = App::new("steam");
    app.drive(&mut controller);
    assert_eq!(
        app.events
            .iter()
            .filter(|e| e.starts_with("switch:"))
            .count(),
        2
    );
    assert!(!app.events.iter().any(|e| e.starts_with("deck:")));
}

#[test]
fn deck_relocked_while_changing_tabs_cannot_start_a_switch() {
    let mut app = App::new("riot");
    let mut controller = started();
    let now = Instant::now();
    controller.on_urls(&[link("account-1")], now);
    controller.poll(&app.view(), now);
    app.visible = app.loaded["steam"].clone();
    controller.answer(
        DeepLinkAnswer::PlatformAccounts(app.visible.clone()),
        &app.view(),
        now,
    );
    controller.answer(DeepLinkAnswer::Confirmed(true), &app.view(), now);
    app.active_tab = "steam".into();
    app.pin_locked = true;
    let actions = controller.answer(DeepLinkAnswer::TabChanged, &app.view(), now);
    assert!(matches!(
        actions.as_slice(),
        [DeepLinkAction::Deck(DeckAction::Reply(
            _,
            DeckResult::Refused
        ))]
    ));
}
