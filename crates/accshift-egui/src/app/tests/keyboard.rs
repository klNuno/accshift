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
