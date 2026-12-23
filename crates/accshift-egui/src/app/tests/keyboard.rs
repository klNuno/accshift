//! Keys on the grid, from the press to the switch.

use super::palette::{fixture, frame, frame_with, settle};
use super::*;
use accshift_app::folders::ItemKind;
use accshift_app::stores::ViewMode;
use egui::{Event, Key, Modifiers};

fn press(app: &mut AppModel, ctx: &Context, key: Key) {
    let events = [true, false].map(|pressed| Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    frame_with(app, ctx, events.to_vec());
    frame(app, ctx);
}

/// `key` held down: a press, then the repeats the system sends before the
/// release, one per frame.
fn hold(app: &mut AppModel, ctx: &Context, key: Key) {
    for repeat in [false, true, true, true] {
        let event = Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat,
            modifiers: Modifiers::NONE,
        };
        frame_with(app, ctx, vec![event]);
    }
    let release = Event::Key {
        key,
        physical_key: Some(key),
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    frame_with(app, ctx, vec![release]);
}

/// Walks to the first account card.
fn walk_to_account(app: &mut AppModel, ctx: &Context) -> String {
    for _ in 0..30 {
        press(app, ctx, Key::ArrowRight);
        let b = app.booted().unwrap();
        let focus = b.workspace.kb_focus.clone().unwrap();
        let mut items = b.accounts.card_focus_items().into_iter();
        let item = items.find(|item| item.id == focus).unwrap();
        if item.kind == ItemKind::Account {
            return focus;
        }
    }
    panic!("no account card");
}

fn switches(app: &AppModel) -> usize {
    app.mock.as_ref().unwrap().seen("platform_switch_account")
}

fn switching(app: &AppModel) -> bool {
    app.booted().unwrap().accounts.loading.loader.switching()
}

#[test]
fn enter_arms_the_focused_card_then_switches() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let target = walk_to_account(&mut app, &ctx);
    press(&mut app, &ctx, Key::Enter);
    assert!(!switching(&app), "one Enter switched");
    assert_eq!(switches(&app), 0);

    // Leaving the card drops its confirmation, coming back asks again.
    press(&mut app, &ctx, Key::ArrowRight);
    press(&mut app, &ctx, Key::ArrowLeft);
    press(&mut app, &ctx, Key::Enter);
    assert!(!switching(&app), "the card stayed armed");
    press(&mut app, &ctx, Key::Enter);
    settle(&mut app, &ctx);
    assert_eq!(switches(&app), 1);
    let loader = &app.booted().unwrap().accounts.loading.loader;
    assert_eq!(loader.current_account_id(), Some(target.as_str()));
}

#[test]
fn a_click_confirms_a_card_armed_by_enter() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let target = walk_to_account(&mut app, &ctx);
    press(&mut app, &ctx, Key::Enter);
    let ws = &app.booted().unwrap().workspace;
    let mut cards = ws.cards.iter();
    let pos = cards
        .find(|(item, _)| item.id == target)
        .unwrap()
        .1
        .center();
    frame_with(&mut app, &ctx, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        let button = egui::PointerButton::Primary;
        let event = Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame_with(&mut app, &ctx, vec![event]);
    }
    settle(&mut app, &ctx);
    assert_eq!(switches(&app), 1);
}

#[test]
fn enter_switches_a_list_row_at_once() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    app.apply_one(&ctx, Action::SetViewMode(ViewMode::List));
    frame(&mut app, &ctx);
    walk_to_account(&mut app, &ctx);
    press(&mut app, &ctx, Key::Enter);
    settle(&mut app, &ctx);
    assert_eq!(switches(&app), 1);
}

#[test]
fn a_held_enter_arms_a_card_and_never_confirms_it() {
    // Regression: the repeats of a held Enter counted as presses, so the
    // second one confirmed the card the first had armed.
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    walk_to_account(&mut app, &ctx);
    hold(&mut app, &ctx, Key::Enter);
    assert!(!switching(&app), "HELD_ENTER: a repeat switched");
    settle(&mut app, &ctx);
    assert_eq!(switches(&app), 0, "HELD_ENTER: a repeat switched");
    // The card stayed armed: the next press confirms it.
    press(&mut app, &ctx, Key::Enter);
    settle(&mut app, &ctx);
    assert_eq!(switches(&app), 1);
}

#[test]
fn a_held_enter_opens_a_confirm_dialog_and_never_answers_it() {
    // Regression: Enter held on "Delete folder" opened the confirm dialog,
    // whose focused Cancel button the repeats then pressed.
    for key in [Key::Enter, Key::Space] {
        let ctx = Context::default();
        let mut app = fixture(&ctx);
        let folders = |app: &AppModel| {
            let b = app.booted().unwrap();
            b.stores.folders().folders.len()
        };
        let before = folders(&app);
        press(&mut app, &ctx, Key::ArrowRight);
        press(&mut app, &ctx, Key::Home);
        press(&mut app, &ctx, Key::Delete);
        press(&mut app, &ctx, Key::ArrowUp);
        hold(&mut app, &ctx, key);
        assert!(
            app.dialogs.confirm_dialog().is_some(),
            "HELD_CONFIRM: a repeat of {key:?} answered"
        );
        // A new press answers it: Cancel has the focus.
        press(&mut app, &ctx, key);
        assert!(app.dialogs.confirm_dialog().is_none());
        assert_eq!(folders(&app), before);
    }
}

#[test]
fn held_arrows_keep_moving_the_card_focus() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    walk_to_account(&mut app, &ctx);
    let focus = |app: &AppModel| app.booted().unwrap().workspace.kb_focus.clone();
    press(&mut app, &ctx, Key::Home);
    let items = app.booted().unwrap().accounts.card_focus_items();
    let mut seen = Vec::new();
    for repeat in [false, true] {
        let event = Event::Key {
            key: Key::ArrowRight,
            physical_key: Some(Key::ArrowRight),
            pressed: true,
            repeat,
            modifiers: Modifiers::NONE,
        };
        frame_with(&mut app, &ctx, vec![event]);
        seen.push(focus(&app));
    }
    assert_ne!(seen[0], seen[1], "{items:?}");
}
