use super::*;
use crate::app::onboarding::Step;
use crate::{Screen, Shell};
use egui::{
    pos2, vec2, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    ViewportCommand, ViewportId,
};
use serde_json::json;

pub(super) const PIN_HASH_1234: &str = "000102030405060708090a0b0c0d0e0f:e19d9507e40b77fbb7503faedce7cb4ebf8c6820a8b746d9dfa9fcab899ec65d";

/// Builds a booted `Shell` over the `demo` scenario with custom settings.
pub(super) fn demo_shell(
    ctx: &Context,
    settings_patch: Value,
    streaming: bool,
    onboarding: bool,
) -> Shell {
    let demo = include_str!("../../../parity/data/demo.json");
    shell_over(ctx, demo, settings_patch, streaming, onboarding)
}

/// [`demo_shell`] over another scenario.
pub(super) fn shell_over(
    ctx: &Context,
    scenario: &str,
    settings_patch: Value,
    streaming: bool,
    onboarding: bool,
) -> Shell {
    let mut fixture: Value = serde_json::from_str(scenario).unwrap();
    fixture["spec"]["switchDelayMs"] = json!(0);
    let settings = &mut fixture["commands"]["get_boot_payload"][0]["result"]["storageSnapshot"]
        ["stores"]["client.settings"];
    if let (Some(dst), Some(src)) = (settings.as_object_mut(), settings_patch.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    mock.set_streaming(streaming);
    mock.set_onboarding(onboarding);
    let clock = Clock::pinned(mock.now());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock), clock);
    app.wait_boot(ctx).unwrap();
    Shell::new(Screen::App(Box::new(app)), None)
}

/// Runs one `Shell` frame at `window_size` CSS px (`scale = 1.0`) with
/// `events` in window CSS coordinates, matching `soft.rs`'s input/zoom path.
pub(super) fn step_shell(
    shell: &mut Shell,
    ctx: &Context,
    window_size: [f32; 2],
    time: f64,
    events: Vec<Event>,
) -> FullOutput {
    step_viewport(shell, ctx, window_size, time, events, |_| {})
}

/// [`step_shell`] with the window's state changed by `edit`.
pub(super) fn step_viewport(
    shell: &mut Shell,
    ctx: &Context,
    window_size: [f32; 2],
    time: f64,
    events: Vec<Event>,
    edit: impl FnOnce(&mut egui::ViewportInfo),
) -> FullOutput {
    let stage = shell.stage_zoom(ctx);
    let ppp = ctx.pixels_per_point();
    let mut raw = RawInput {
        focused: true,
        time: Some(time),
        screen_rect: Some(Rect::from_min_size(
            Pos2::ZERO,
            vec2(window_size[0] / ppp, window_size[1] / ppp),
        )),
        events: events
            .into_iter()
            .map(|e| match e {
                Event::PointerMoved(p) => Event::PointerMoved((p.to_vec2() / ppp).to_pos2()),
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => Event::PointerButton {
                    pos: (pos.to_vec2() / ppp).to_pos2(),
                    button,
                    pressed,
                    modifiers,
                },
                other => other,
            })
            .collect(),
        ..Default::default()
    };
    let vp = raw.viewports.get_mut(&ViewportId::ROOT).unwrap();
    vp.focused = Some(true);
    vp.minimized = Some(false);
    vp.native_pixels_per_point = Some(1.0);
    edit(vp);
    shell.input_hook(ctx, &mut raw, stage);
    crate::zoom::begin_frame(ctx, stage, &raw);
    let mut out = ctx.run_ui(raw, |ui| shell.frame(ui));
    out.textures_delta.clear();
    out
}

fn click_at(
    shell: &mut Shell,
    ctx: &Context,
    window_size: [f32; 2],
    time: &mut f64,
    pos: Pos2,
) -> Vec<ViewportCommand> {
    let mut cmds = Vec::new();
    for events in [
        vec![Event::PointerMoved(pos)],
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    ] {
        *time += 0.05;
        let out = step_shell(shell, ctx, window_size, *time, events);
        if let Some(vp) = out.viewport_output.get(&ViewportId::ROOT) {
            cmds.extend(vp.commands.iter().cloned());
        }
    }
    cmds
}

/// Runs frames until `ready` holds (a real deadline: the mock's jobs run
/// on their own threads), then lets transitions finish in simulated time.
pub(super) fn settle(
    shell: &mut Shell,
    ctx: &Context,
    size: [f32; 2],
    t: &mut f64,
    ready: impl Fn(&AppModel) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        *t += 0.05;
        step_shell(shell, ctx, size, *t, Vec::new());
        if ready(app_ref(shell)) || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..5 {
        *t += 0.4;
        step_shell(shell, ctx, size, *t, Vec::new());
    }
}

/// [`settle`] until the mock's streamer job turned streamer mode on.
fn settle_streamer(shell: &mut Shell, ctx: &Context, size: [f32; 2], t: &mut f64) {
    settle(shell, ctx, size, t, |app| {
        app.booted().is_some_and(|b| b.streamer.active())
    });
}

fn app_ref(shell: &Shell) -> &AppModel {
    match &shell.screen {
        Screen::App(app) => app,
        _ => panic!("expected Screen::App"),
    }
}

#[test]
fn bulk_toolbar_stays_at_the_visible_bottom_at_125_percent() {
    use crate::ui::components::bulk_edit::COVER_ID;
    let ctx = Context::default();
    let mut shell = demo_shell(
        &ctx,
        json!({"animations":"off", "uiScalePercent":125}),
        false,
        false,
    );
    let size = [860.0, 440.0];
    let mut time = 1.0;
    settle(&mut shell, &ctx, size, &mut time, |_| true);
    let Screen::App(app) = &mut shell.screen else {
        unreachable!()
    };
    app.toggle_bulk_edit();
    settle(&mut shell, &ctx, size, &mut time, |_| true);
    let rects: Vec<Rect> = ctx
        .data(|d| d.get_temp(egui::Id::unique(COVER_ID)))
        .unwrap();
    let bottom = rects[0].bottom() * crate::zoom::frame(&ctx);
    assert!((bottom - size[1]).abs() < 1.0, "bar bottom {bottom}");

    // On a small window a fully wrapped toolbar would cover the grid.
    let size = [400.0, 300.0];
    settle(&mut shell, &ctx, size, &mut time, |_| true);
    let cover = || {
        ctx.data(|d| d.get_temp::<Vec<Rect>>(egui::Id::unique(COVER_ID)))
            .unwrap()[0]
            .height()
            * crate::zoom::frame(&ctx)
    };
    assert!(cover() < 100.0, "closed toolbar height {}", cover());
    click_at(&mut shell, &ctx, size, &mut time, pos2(55.0, 270.0));
    settle(&mut shell, &ctx, size, &mut time, |_| true);
    assert!(cover() > 100.0, "tools did not expand");
    click_at(&mut shell, &ctx, size, &mut time, pos2(55.0, 270.0));
    settle(&mut shell, &ctx, size, &mut time, |_| true);
    assert!(cover() < 100.0, "tools did not collapse");
}

#[test]
fn pin_lock_caption_buttons_stay_unscaled_at_150_percent() {
    for animations in ["off", "on"] {
        let ctx = Context::default();
        let mut shell = demo_shell(
            &ctx,
            json!({
                "animations": animations,
                "uiScalePercent": 150,
                "pinEnabled": true,
                "pinHash": PIN_HASH_1234,
            }),
            false,
            false,
        );
        let size = [860.0, 440.0];
        let mut t = 1.0;
        for _ in 0..4 {
            t += 0.05;
            step_shell(&mut shell, &ctx, size, t, Vec::new());
        }
        assert!(
            app_ref(&shell)
                .booted()
                .unwrap()
                .secure
                .pin_overlay_visible(),
            "PIN lock visible ({animations})"
        );
        // At 150% scaled, the 36px close button stretches to [806..860, 0..54],
        // so (810, 45) wrongly hits it. At 100%, the button is [824..860, 0..36].
        let missed = click_at(&mut shell, &ctx, size, &mut t, pos2(810.0, 45.0));
        assert!(
            !missed.contains(&ViewportCommand::Close),
            "PIN close button must not stretch to (810, 45) at 150% ({animations})"
        );
        let hit = click_at(&mut shell, &ctx, size, &mut t, pos2(842.0, 18.0));
        assert!(
            hit.contains(&ViewportCommand::Close),
            "PIN close button must hit at 100% position (842, 18) ({animations})"
        );
    }
}

#[test]
fn streamer_overlay_buttons_stay_unscaled_at_150_percent() {
    for animations in ["off", "on"] {
        let ctx = Context::default();
        let mut shell = demo_shell(
            &ctx,
            json!({
                "animations": animations,
                "uiScalePercent": 150,
                "streamerMode": "auto",
            }),
            true,
            false,
        );
        let size = [860.0, 440.0];
        let mut t = 1.0;
        settle_streamer(&mut shell, &ctx, size, &mut t);
        assert!(
            app_ref(&shell).booted().unwrap().streamer.active(),
            "streamer overlay active ({animations})"
        );
        // Caption close button stays 36x36 at 100%, not 54x54 at 150%.
        let missed = click_at(&mut shell, &ctx, size, &mut t, pos2(810.0, 45.0));
        assert!(
            !missed.contains(&ViewportCommand::Close),
            "streamer close button must not stretch to (810, 45) at 150% ({animations})"
        );
        // Exact 100% coordinates of the "Disable" button in streamer-glass-dark-100.
        click_at(&mut shell, &ctx, size, &mut t, pos2(351.0, 268.0));
        t += 0.05;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
        assert!(
            !app_ref(&shell).booted().unwrap().streamer.active(),
            "streamer Disable button must stay at 100% coordinates (351, 268) at 150% ({animations})"
        );
    }
}

#[test]
fn afk_overlay_stays_unscaled_at_150_percent() {
    for animations in ["off", "on"] {
        let bounds_at = |scale_percent: i64| -> (f32, Rect) {
            let ctx = Context::default();
            let mut shell = demo_shell(
                &ctx,
                json!({
                    "animations": animations,
                    "uiScalePercent": scale_percent,
                    "inactivityBlurSeconds": 1,
                }),
                false,
                false,
            );
            let size = [860.0, 440.0];
            let mut t = 1.0;
            // Let boot settle, then trigger AFK after >1s inactivity.
            for _ in 0..3 {
                t += 0.05;
                step_shell(&mut shell, &ctx, size, t, Vec::new());
            }
            std::thread::sleep(std::time::Duration::from_millis(1100));
            for _ in 0..4 {
                t += 0.5;
                step_shell(&mut shell, &ctx, size, t, Vec::new());
            }
            assert!(
                app_ref(&shell)
                    .booted()
                    .unwrap()
                    .secure
                    .afk_overlay_visible(),
                "AFK overlay visible at {scale_percent}% ({animations})"
            );
            let (_, mut overlay_out) = shell
                .take_overlay()
                .expect("AFK overlay must render on the unscaled overlay pass");
            overlay_out.textures_delta.clear();
            let ppp = overlay_out.pixels_per_point;
            let mut union = Rect::NOTHING;
            for cs in &overlay_out.shapes {
                let r = cs.shape.visual_bounding_rect();
                if r.is_positive() {
                    union = union.union(Rect::from_min_max(
                        (r.min.to_vec2() * ppp).to_pos2(),
                        (r.max.to_vec2() * ppp).to_pos2(),
                    ));
                }
            }
            (ppp, union)
        };
        let (ppp_100, rect_100) = bounds_at(100);
        let (ppp_150, rect_150) = bounds_at(150);
        assert!(
            (ppp_100 - 1.0).abs() < 1e-5 && (ppp_150 - 1.0).abs() < 1e-5,
            "AFK overlay ppp must stay 1.0 (got {ppp_100} vs {ppp_150}, {animations})"
        );
        assert!(
            rect_100.is_positive() && (rect_100.width() - rect_150.width()).abs() < 0.5
                && (rect_100.height() - rect_150.height()).abs() < 0.5
                && (rect_100.min.x - rect_150.min.x).abs() < 0.5
                && (rect_100.min.y - rect_150.min.y).abs() < 0.5,
            "AFK overlay physical bounds must match at 100% ({rect_100:?}) and 150% ({rect_150:?}) ({animations})"
        );
    }
}

/// The middle of Welcome's Next button at 100%, in a 1000 x 680 window. Each
/// row of platform names the step lists moves it 17 px down.
const WELCOME_NEXT: Pos2 = pos2(677.0, 507.0);

#[test]
fn onboarding_modal_stays_unscaled_at_150_percent() {
    for animations in ["off", "on"] {
        let ctx = Context::default();
        let mut shell = demo_shell(
            &ctx,
            json!({
                "animations": animations,
                "uiScalePercent": 150,
            }),
            false,
            true,
        );
        let size = [1000.0, 680.0];
        let mut t = 1.0;
        for _ in 0..8 {
            t += 0.3;
            step_shell(&mut shell, &ctx, size, t, Vec::new());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            app_ref(&shell).onboarding.view.as_ref().map(|v| v.step),
            Some(Step::Welcome),
            "onboarding Welcome visible ({animations})"
        );
        click_at(&mut shell, &ctx, size, &mut t, WELCOME_NEXT);
        t += 0.05;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
        assert_eq!(
            app_ref(&shell).onboarding.view.as_ref().map(|v| v.step),
            Some(Step::Features),
            "onboarding Welcome Next button must stay at its 100% coordinates at 150% ({animations})"
        );
    }
}

#[test]
fn zoom_shortcut_clears_stuck_hover() {
    let ctx = Context::default();
    let mut shell = demo_shell(
        &ctx,
        json!({
            "animations": "off",
            "uiScalePercent": 100,
        }),
        false,
        false,
    );
    let size = [860.0, 440.0];
    let mut t = 1.0;
    for _ in 0..4 {
        t += 0.05;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
    }
    // Hover over a clickable title-bar tab.
    for _ in 0..2 {
        t += 0.05;
        step_shell(
            &mut shell,
            &ctx,
            size,
            t,
            vec![Event::PointerMoved(pos2(24.0, 18.0))],
        );
    }
    assert!(
        ctx.input(|i| i.pointer.hover_pos()).is_some(),
        "pointer is hovering before zoom shortcut"
    );
    assert!(
        ctx.viewport(|vp| vp
            .hits
            .contains_pointer
            .iter()
            .any(|w| w.sense.senses_click())),
        "a clickable widget is under the pointer before zoom shortcut"
    );
    // Zoom in with Ctrl+= without moving the mouse.
    t += 0.05;
    step_shell(
        &mut shell,
        &ctx,
        size,
        t,
        vec![Event::Key {
            key: Key::Equals,
            physical_key: Some(Key::Equals),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL,
        }],
    );
    // Advance frames so the new zoom factor applies.
    for _ in 0..2 {
        t += 0.05;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
    }
    assert!(
        crate::zoom::ui(&ctx) > 1.0,
        "Ctrl+= increased ui zoom (got {})",
        crate::zoom::ui(&ctx)
    );
    assert_eq!(
        ctx.input(|i| i.pointer.hover_pos()),
        None,
        "hover must be cleared after a zoom shortcut so the old widget does not stay hovered"
    );
    // A subsequent pointer move restores hover normally.
    t += 0.05;
    step_shell(
        &mut shell,
        &ctx,
        size,
        t,
        vec![Event::PointerMoved(pos2(24.0, 18.0))],
    );
    assert!(ctx.input(|i| i.pointer.hover_pos()).is_some());
    // Ctrl+wheel zoom also clears stuck hover.
    t += 0.05;
    step_shell(
        &mut shell,
        &ctx,
        size,
        t,
        vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, 1.0),
            modifiers: Modifiers::CTRL,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        }],
    );
    for _ in 0..2 {
        t += 0.05;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
    }
    assert_eq!(
        ctx.input(|i| i.pointer.hover_pos()),
        None,
        "hover must also be cleared after Ctrl+wheel zoom"
    );
}

/// Three warm-up frames, `stall` of wall time before the last one (a loaded
/// CI runner), then no overlay pass yet. The AFK timer runs on the wall
/// clock from the first frame: each frame moves the pointer, so slow frames
/// never reach the 1 s threshold.
fn afk_warm_up(
    shell: &mut Shell,
    ctx: &Context,
    size: [f32; 2],
    t: &mut f64,
    stall: std::time::Duration,
) {
    for frame in 0..3 {
        if frame == 2 {
            std::thread::sleep(stall);
        }
        *t += 0.05;
        step_shell(
            shell,
            ctx,
            size,
            *t,
            vec![Event::PointerMoved(pos2(24.0, 18.0))],
        );
    }
    assert_no_overlay_pass(shell, "no overlay pass runs while AFK is hidden");
}

/// Fails with `message` when an overlay pass ran, its textures released so
/// the assertion, not the `TexturesDelta` drop check, reports it.
fn assert_no_overlay_pass(shell: &mut Shell, message: &str) {
    let early = shell
        .take_overlay()
        .map(|(_, mut out)| out.textures_delta.clear());
    assert!(early.is_none(), "{message}");
}

#[test]
fn afk_overlay_stays_hidden_through_slow_warm_up_frames() {
    let ctx = Context::default();
    let mut shell = demo_shell(
        &ctx,
        json!({
            "animations": "on",
            "uiScalePercent": 150,
            "inactivityBlurSeconds": 1,
        }),
        false,
        false,
    );
    let mut t = 1.0;
    afk_warm_up(
        &mut shell,
        &ctx,
        [860.0, 440.0],
        &mut t,
        std::time::Duration::from_millis(1100),
    );
}

#[test]
fn afk_overlay_fades_in_after_idle_frames() {
    let ctx = Context::default();
    let mut shell = demo_shell(
        &ctx,
        json!({
            "animations": "on",
            "uiScalePercent": 150,
            "inactivityBlurSeconds": 1,
        }),
        false,
        false,
    );
    let size = [860.0, 440.0];
    let mut t = 1.0;
    afk_warm_up(&mut shell, &ctx, size, &mut t, std::time::Duration::ZERO);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    t += 0.05;
    step_shell(&mut shell, &ctx, size, t, Vec::new());
    assert!(app_ref(&shell)
        .booted()
        .unwrap()
        .secure
        .afk_overlay_visible());
    let (overlay_ctx, mut overlay_out) = shell
        .take_overlay()
        .expect("AFK overlay pass runs on first visible frame");
    overlay_out.textures_delta.clear();
    // The letters are all the cover draws.
    let letters = crate::ui::anim::peek::<f32>(&overlay_ctx, egui::Id::unique("afk").with("text"))
        .expect("AFK letters transition state present");
    assert!(
        letters < 0.5,
        "the AFK letters must fade in from below half opacity"
    );
}

#[test]
fn overlays_keep_hidpi_base_scale_at_150_ui_scale() {
    // Scene-style base zoom (1.5x over a 1.0 native monitor) + 150% UI scale.
    let ctx = Context::default();
    let physical = [1290.0, 660.0];
    // Establish initial screen_rect & base zoom just like SceneRun's Sizing phase.
    crate::zoom::set_base(&ctx, 1.5);
    ctx.set_zoom_factor(1.5);
    let mut init_raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(860.0, 440.0))),
        time: Some(0.5),
        ..Default::default()
    };
    init_raw
        .viewports
        .get_mut(&ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(1.0);
    let mut init_out = ctx.run_ui(init_raw, |_| {});
    init_out.textures_delta.clear();

    let mut shell = demo_shell(
        &ctx,
        json!({
            "animations": "off",
            "uiScalePercent": 150,
            "pinEnabled": true,
            "pinHash": PIN_HASH_1234,
        }),
        false,
        false,
    );
    let mut t = 1.0;
    for _ in 0..4 {
        t += 0.05;
        step_shell(&mut shell, &ctx, physical, t, Vec::new());
    }
    // Stage runs at base (1.5) * ui (1.5) = 2.25 ppp; overlay must stay at base (1.5).
    assert!(
        (ctx.pixels_per_point() - 2.25).abs() < 1e-4,
        "stage ppp should be 2.25 (got {})",
        ctx.pixels_per_point()
    );
    let (_, mut overlay_out) = shell
        .take_overlay()
        .expect("PIN overlay must render on the unscaled overlay pass");
    overlay_out.textures_delta.clear();
    assert!(
        (overlay_out.pixels_per_point - 1.5).abs() < 1e-4,
        "overlay ppp must stay at HiDPI base 1.5, not 2.25 (got {})",
        overlay_out.pixels_per_point
    );
}

fn ctrl_equals() -> Event {
    Event::Key {
        key: Key::Equals,
        physical_key: Some(Key::Equals),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    }
}

#[test]
fn overlay_keeps_the_window_size_on_the_first_frame_of_a_zoom_change() {
    // With animations on, the app is first drawn as the boot raster (the
    // runner scales the stage, egui's factor stays 1); the first zoom change
    // switches to the sharp raster and egui's factor at once.
    for (animations, percent, next) in [
        ("off", 100, 1.05),
        ("on", 100, 1.05),
        ("off", 125, 1.30),
        ("on", 125, 1.30),
    ] {
        let case = format!("animations {animations}, {percent}%");
        let ctx = Context::default();
        let mut shell = demo_shell(
            &ctx,
            json!({
                "animations": animations,
                "uiScalePercent": percent,
                "streamerMode": "auto",
            }),
            true,
            false,
        );
        let size = [1000.0, 680.0];
        let mut t = 1.0;
        settle_streamer(&mut shell, &ctx, size, &mut t);
        assert!(
            app_ref(&shell).booted().unwrap().streamer.active(),
            "{case}"
        );
        let boot_raster = (shell.stage_zoom(&ctx) - 1.0).abs() > 1e-6;
        assert_eq!(
            boot_raster,
            animations == "on" && percent != 100,
            "{case}: the boot raster scales the stage"
        );
        let before = ctx.zoom_factor() * shell.stage_zoom(&ctx);
        t += 0.05;
        step_shell(&mut shell, &ctx, size, t, vec![ctrl_equals()]);
        let pointer = pos2(500.0, 300.0);
        for frame in 0..3 {
            t += 0.05;
            step_shell(
                &mut shell,
                &ctx,
                size,
                t,
                vec![Event::PointerMoved(pointer)],
            );
            let (overlay_ctx, mut overlay_out) = shell
                .take_overlay()
                .expect("the streamer overlay runs its pass");
            overlay_out.textures_delta.clear();
            let screen = overlay_ctx.content_rect();
            assert!(
                (screen.width() - size[0]).abs() < 0.5 && (screen.height() - size[1]).abs() < 0.5,
                "{case}, frame {frame} after Ctrl+=: the overlay screen {screen:?} must stay the window's {size:?}"
            );
            let latest = overlay_ctx.input(|i| i.pointer.latest_pos());
            assert!(
                latest.is_some_and(|p| (p - pointer).length() < 0.5),
                "{case}, frame {frame} after Ctrl+=: the pointer lands at {latest:?}, not {pointer:?}"
            );
        }
        let after = ctx.zoom_factor() * shell.stage_zoom(&ctx);
        assert!(
            after > before + 0.01,
            "{case}: Ctrl+= zoomed in ({before} -> {after})"
        );
        assert!(
            (shell.stage_zoom(&ctx) - 1.0).abs() < 1e-6,
            "{case}: the zoom change leaves the boot raster"
        );
        assert!(
            (crate::zoom::ui(&ctx) - next).abs() < 1e-4,
            "{case}: Ctrl+= steps to {next}, not {}",
            crate::zoom::ui(&ctx)
        );
    }
}

#[test]
fn overlay_sees_modifiers_pressed_before_it_showed() {
    let ctx = Context::default();
    let mut shell = demo_shell(
        &ctx,
        json!({
            "animations": "off",
            "uiScalePercent": 150,
            "inactivityBlurSeconds": 1,
        }),
        false,
        false,
    );
    let size = [860.0, 440.0];
    let mut t = 1.0;
    afk_warm_up(&mut shell, &ctx, size, &mut t, std::time::Duration::ZERO);
    // Shift goes down while no overlay runs.
    t += 0.05;
    step_shell(
        &mut shell,
        &ctx,
        size,
        t,
        vec![
            Event::ModifiersChanged(Modifiers::SHIFT),
            Event::PointerMoved(pos2(24.0, 18.0)),
        ],
    );
    assert_no_overlay_pass(&mut shell, "no overlay pass yet");
    assert!(ctx.input(|i| i.modifiers.shift));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    t += 0.05;
    step_shell(&mut shell, &ctx, size, t, Vec::new());
    let (overlay_ctx, mut overlay_out) =
        shell.take_overlay().expect("the AFK overlay runs its pass");
    overlay_out.textures_delta.clear();
    assert!(
        overlay_ctx.input(|i| i.modifiers.shift),
        "Shift held on the window must reach the overlay (Shift+click extends a selection in the PIN)"
    );
}

#[test]
fn streamer_overlay_nodes_reach_the_screen_reader() {
    use crate::overlay_output::{graft, remap};
    use egui::accesskit::{Action, ActionRequest, Role, TreeId};
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut shell = demo_shell(
        &ctx,
        json!({
            "animations": "off",
            "uiScalePercent": 150,
            "streamerMode": "auto",
        }),
        true,
        false,
    );
    let size = [860.0, 440.0];
    let mut t = 1.0;
    settle_streamer(&mut shell, &ctx, size, &mut t);
    assert!(app_ref(&shell).booted().unwrap().streamer.active());
    t += 0.05;
    let mut out = step_shell(&mut shell, &ctx, size, t, Vec::new());
    let (overlay_ctx, mut overlay_out) = shell
        .take_overlay()
        .expect("the streamer overlay runs its pass");
    overlay_out.textures_delta.clear();
    let sub = overlay_out
        .platform_output
        .accesskit_update
        .take()
        .expect("the overlay builds its AccessKit tree while the window's is on");
    let sub_root = sub.tree.as_ref().unwrap().root;
    let button = sub
        .nodes
        .iter()
        .find(|(id, n)| n.role() == Role::Button && *id != sub.focus)
        .map(|(id, _)| *id)
        .expect("the streamer overlay exposes its buttons");
    let mut merged = out.platform_output.accesskit_update.take();
    graft(&mut merged, Some(sub), true);
    let merged = merged.expect("the stage's tree");
    let root = merged.tree.as_ref().unwrap().root;
    let children = merged
        .nodes
        .iter()
        .find(|(id, _)| *id == root)
        .map(|(_, n)| n.children().to_vec())
        .unwrap();
    assert!(
        children.contains(&sub_root),
        "the overlay hangs off the window's root"
    );
    assert!(merged.nodes.iter().any(|(id, _)| *id == button));
    let scale = merged
        .nodes
        .iter()
        .find(|(id, _)| *id == sub_root)
        .and_then(|(_, n)| n.transform().copied())
        .map(|a| a.as_coeffs()[0]);
    assert!(
        scale.is_some_and(|s| (s - 1.0 / 1.5).abs() < 1e-4),
        "the overlay's points are 1/1.5 of the stage's (got {scale:?})"
    );

    // The screen reader focuses the overlay's button.
    for _ in 0..2 {
        t += 0.05;
        let events = vec![Event::AccessKitActionRequest(ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: button,
            data: None,
        })];
        step_shell(&mut shell, &ctx, size, t, events);
        if let Some((_, mut o)) = shell.take_overlay() {
            o.textures_delta.clear();
        }
    }
    let focused = overlay_ctx
        .memory(|m| m.focused())
        .map(|id| remap(id.accesskit_id()));
    assert_eq!(
        focused,
        Some(button),
        "the overlay's button takes the focus"
    );
}

#[test]
fn the_stage_gets_no_keyboard_under_the_onboarding() {
    let ctx = Context::default();
    let mut shell = demo_shell(&ctx, json!({ "animations": "off" }), false, true);
    let size = [1000.0, 680.0];
    let mut t = 1.0;
    settle(&mut shell, &ctx, size, &mut t, |app| {
        app.onboarding.view.is_some()
    });
    assert!(
        app_ref(&shell).onboarding.view.is_some(),
        "the tour is open"
    );
    // A stage field that has focus behind the tour (the overlay keeps its
    // own focus, so the stage's survives).
    let search = egui::Id::unique(crate::app::keys::SEARCH_ID);
    ctx.memory_mut(|m| m.request_focus(search));
    t += 0.05;
    step_shell(&mut shell, &ctx, size, t, Vec::new());
    assert!(ctx.memory(|m| m.has_focus(search)), "the search has focus");
    t += 0.05;
    step_shell(&mut shell, &ctx, size, t, vec![Event::Text("abc".into())]);
    let query = app_ref(&shell)
        .booted()
        .unwrap()
        .accounts
        .navigation
        .search_query()
        .to_string();
    assert_eq!(query, "", "typing under the tour stays out of the stage");
    // egui moves focus on Tab as the pass begins, before the shell takes
    // the keys: the stage's focus stays put, the tour's moves.
    let overlay = app_ref(&shell).overlay_ctx.clone();
    let before = overlay.memory(|m| m.focused());
    t += 0.05;
    step_shell(&mut shell, &ctx, size, t, vec![tab_key()]);
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(search),
        "Tab under the tour leaves the stage's focus alone"
    );
    assert_ne!(
        overlay.memory(|m| m.focused()),
        before,
        "Tab moves the tour's focus"
    );
}

fn tab_key() -> Event {
    Event::Key {
        key: Key::Tab,
        physical_key: Some(Key::Tab),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn the_tour_spotlight_follows_a_zoom_change() {
    let ctx = Context::default();
    let mut shell = demo_shell(&ctx, json!({ "animations": "off" }), false, true);
    let size = [1000.0, 680.0];
    let mut t = 1.0;
    settle(&mut shell, &ctx, size, &mut t, |app| {
        app.onboarding.view.is_some()
    });
    click_at(&mut shell, &ctx, size, &mut t, WELCOME_NEXT);
    for _ in 0..4 {
        t += 0.1;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
    }
    let view = app_ref(&shell).onboarding.view.as_ref().unwrap();
    assert_eq!(view.step, Step::Features);
    let mount = view.mount;
    let spot = |shell: &mut Shell| {
        let (overlay_ctx, mut out) = shell.take_overlay().expect("the tour runs its pass");
        out.textures_delta.clear();
        let target = crate::ui::components::onboarding::targets(&overlay_ctx).add_account;
        let spot = crate::ui::components::onboarding::measured_spot(&overlay_ctx, mount);
        (
            target.expect("the first feature's target").expand(6.0),
            spot,
        )
    };
    let (before, spot_before) = spot(&mut shell);
    assert_eq!(spot_before, Some(before), "measured at 100%");
    t += 0.05;
    step_shell(&mut shell, &ctx, size, t, vec![ctrl_equals()]);
    for _ in 0..4 {
        t += 0.1;
        step_shell(&mut shell, &ctx, size, t, Vec::new());
    }
    let (after, spot_after) = spot(&mut shell);
    assert_ne!(after, before, "the zoom moved the target");
    assert_eq!(spot_after, Some(after), "the spotlight follows it");
}
