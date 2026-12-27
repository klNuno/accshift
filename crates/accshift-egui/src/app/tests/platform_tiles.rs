//! The tiles of Settings > Platforms, clicked as a user does, and the tab that
//! each one adds.

use super::palette::{fixture, frame, frame_with, settle};
use super::*;
use egui::accesskit::{Node, Role, Toggled, TreeUpdate};
use egui::{Event, Key, Modifiers, PointerButton, Pos2};

/// Settings on the Platforms tab, in an app running on `os`.
fn opened(ctx: &Context, os: RuntimeOs) -> AppModel {
    ctx.enable_accesskit();
    let mut app = fixture(ctx);
    settle(&mut app, ctx);
    app.booted_mut().unwrap().runtime_os = os;
    app.toggle_settings_panel();
    let panel = app.settings_panel.as_mut().unwrap();
    panel.tab_bar.select("platforms");
    frame(&mut app, ctx);
    app
}

/// What a screen reader gets from one frame.
fn tree(app: &mut AppModel, ctx: &Context, events: Vec<Event>) -> TreeUpdate {
    let input = egui::RawInput {
        events,
        focused: true,
        screen_rect: Some(ctx.content_rect()),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
    output.textures_delta.clear();
    output.platform_output.accesskit_update.unwrap()
}

/// The tile of the platform named `name`.
fn tile(app: &mut AppModel, ctx: &Context, name: &str) -> Node {
    tree(app, ctx, vec![])
        .nodes
        .into_iter()
        .map(|(_, node)| node)
        .find(|node| node.role() == Role::Switch && node.label() == Some(name))
        .unwrap_or_else(|| panic!("no tile for {name}"))
}

fn click(app: &mut AppModel, ctx: &Context, node: &Node) {
    let b = node.bounds().unwrap();
    let pos = Pos2::new((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0);
    frame_with(app, ctx, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        let event = Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame_with(app, ctx, vec![event]);
    }
}

fn enabled(app: &AppModel, id: &str) -> bool {
    let panel = app.settings_panel.as_ref().unwrap();
    panel.draft.enabled_platforms.iter().any(|p| p == id)
}

#[test]
fn a_tile_turns_its_platform_on_and_off() {
    let ctx = Context::default();
    let mut app = opened(&ctx, RuntimeOs::Windows);
    let node = tile(&mut app, &ctx, "Riot Games");
    assert_eq!(node.toggled(), Some(Toggled::False));
    click(&mut app, &ctx, &node);
    assert!(enabled(&app, "riot"));
    let node = tile(&mut app, &ctx, "Riot Games");
    assert_eq!(node.toggled(), Some(Toggled::True));
    click(&mut app, &ctx, &node);
    assert!(!enabled(&app, "riot"));
}

#[test]
fn a_tile_the_system_cannot_run_stays_off_and_says_why() {
    let ctx = Context::default();
    let mut app = opened(&ctx, RuntimeOs::Linux);
    let node = tile(&mut app, &ctx, "Riot Games");
    assert!(node.is_disabled());
    assert_eq!(node.description(), Some("Unsupported OS"));
    click(&mut app, &ctx, &node);
    assert!(!enabled(&app, "riot"));

    // The keyboard reaches it, for its tip, and cannot turn it on either.
    let key = |key, pressed| Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let reached = (0..60).any(|_| {
        tree(&mut app, &ctx, vec![key(Key::Tab, true)]);
        let update = tree(&mut app, &ctx, vec![key(Key::Tab, false)]);
        let focus = update.nodes.iter().find(|(id, _)| *id == update.focus);
        focus.is_some_and(|(_, node)| node.label() == Some("Riot Games"))
    });
    assert!(reached, "Tab skips the locked tile");
    tree(&mut app, &ctx, vec![key(Key::Space, true)]);
    tree(&mut app, &ctx, vec![key(Key::Space, false)]);
    assert!(!enabled(&app, "riot"));
}

#[test]
fn every_shipped_platform_has_something_in_its_own_tab() {
    let ctx = Context::default();
    let mut app = opened(&ctx, RuntimeOs::Windows);
    for def in crate::app::platforms::shipped() {
        let panel = app.settings_panel.as_mut().unwrap();
        panel.draft.enabled_platforms = vec![def.id.clone()];
        panel.platform_paths.insert(def.id.clone(), String::new());
        panel.tab_bar.select(&format!("platform:{}", def.id));
        frame(&mut app, &ctx);
        let shown = tree(&mut app, &ctx, vec![]).nodes;
        let last_login = shown.iter().any(|(_, node)| {
            let label = node.label().unwrap_or_default();
            node.role() == Role::Switch && label.ends_with("last login")
        });
        assert!(last_login, "{}", def.id);
    }
}
