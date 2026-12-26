//! The tiles of Settings > Platforms, clicked as a user does.

use super::palette::{fixture, frame, frame_with, settle};
use super::*;
use egui::accesskit::{Node, Role, Toggled};
use egui::{Event, Modifiers, PointerButton, Pos2};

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

/// The tile of the platform named `name`, as a screen reader gets it.
fn tile(app: &mut AppModel, ctx: &Context, name: &str) -> Node {
    let input = egui::RawInput {
        screen_rect: Some(ctx.content_rect()),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
    output.textures_delta.clear();
    let update = output.platform_output.accesskit_update.unwrap();
    update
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
}
