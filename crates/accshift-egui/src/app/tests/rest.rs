//! How often each screen draws once nothing happens. A window left open must
//! let the processor sleep: a screen at rest asks for no frame, and what
//! keeps moving (the covers' wave) is capped.

use super::zoom::{demo_shell, settle, step_shell, step_viewport, PIN_HASH_1234};
use super::*;
use crate::app::onboarding::OnboardingEvent;
use crate::{Screen, Shell};
use serde_json::json;
use std::time::Duration;

const SIZE: [f32; 2] = [1000.0, 680.0];
/// The refresh rate of the simulated screen.
const HZ: f64 = 120.0;
/// The most a screen at rest draws in a second: the PIN field's caret blinks
/// twice.
const AT_REST: f64 = 5.0;

/// A booted shell left on the screen `name`, and its clock.
fn shell_on(ctx: &Context, name: &str) -> (Shell, f64) {
    shell_at(ctx, name, SIZE, "on")
}

/// `shell_on` in a window of `size`, with the `animations` setting.
fn shell_at(ctx: &Context, name: &str, size: [f32; 2], animations: &str) -> (Shell, f64) {
    let onboarding = ["welcome", "tour", "deal"].contains(&name);
    let mut patch = json!({ "animations": animations, "inactivityBlurSeconds": 0 });
    match name {
        "afk" => patch["inactivityBlurSeconds"] = json!(1),
        "streamer" => patch["streamerMode"] = json!("auto"),
        "pin" => {
            patch["pinEnabled"] = json!(true);
            patch["pinHash"] = json!(PIN_HASH_1234);
        }
        _ => {}
    }
    let mut shell = demo_shell(ctx, patch, name == "streamer", onboarding);
    let mut t = 1.0;
    settle(&mut shell, ctx, size, &mut t, |app| {
        app.booted().is_some_and(|b| {
            b.accounts.settled()
                && !b.accounts.avatars.busy()
                && b.streamer.active() == (name == "streamer")
                && b.secure.afk_overlay_visible() == (name == "afk")
                && b.secure.pin_overlay_visible() == (name == "pin")
        }) && app.onboarding.view.is_some() == onboarding
    });
    let Screen::App(app) = &mut shell.screen else {
        panic!("expected Screen::App");
    };
    let b = app.booted.as_mut().unwrap();
    assert_eq!(b.streamer.active(), name == "streamer", "{name}");
    assert_eq!(b.secure.afk_overlay_visible(), name == "afk", "{name}");
    assert_eq!(b.secure.pin_overlay_visible(), name == "pin", "{name}");
    assert_eq!(app.onboarding.view.is_some(), onboarding, "{name}");
    match name {
        "settings" => b.nav.show_settings = true,
        "personas" => b.nav.show_personas = true,
        "tour" => tour(app, ctx, 1),
        "deal" => tour(app, ctx, 5),
        _ => {}
    }
    // Every one-shot animation ends.
    for _ in 0..80 {
        t += 0.25;
        step_shell(&mut shell, ctx, size, t, Vec::new());
    }
    (shell, t)
}

/// Presses the onboarding's main button `presses` times.
fn tour(app: &mut AppModel, ctx: &Context, presses: usize) {
    for i in 0..presses {
        let event = if i == 0 {
            OnboardingEvent::GoFeatures
        } else {
            OnboardingEvent::NextFeature
        };
        let now = app.last_time;
        let effects = app.onboarding.apply(&app.jobs, event, now, "steam");
        app.apply_effects(ctx, effects);
    }
}

/// Where the window is.
#[derive(Clone, Copy, Debug)]
enum Window {
    Shown,
    Minimized,
    Tray,
}

/// The frames per second the shell asks for over two seconds on its own.
fn frame_rate(shell: &mut Shell, ctx: &Context, mut t: f64, window: Window) -> f64 {
    let (start, mut frames) = (t, 0);
    while t < start + 2.0 {
        let out = step_viewport(shell, ctx, SIZE, t, Vec::new(), |vp| match window {
            Window::Shown => {}
            Window::Minimized => vp.minimized = Some(true),
            Window::Tray => vp.occluded = Some(true),
        });
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        let delay = delay.clamp(Duration::from_secs_f64(1.0 / HZ), Duration::from_secs(2));
        // The app's timers run on the wall clock: one near enough to look like
        // a screen that draws passes for real, or it would stay as near for
        // every frame.
        if delay < Duration::from_secs_f64(1.0 / AT_REST) {
            std::thread::sleep(delay);
        }
        t += delay.as_secs_f64();
        frames += 1;
    }
    f64::from(frames) / 2.0
}

#[test]
fn screens_at_rest_let_the_processor_sleep() {
    let screens = [
        "grid", "settings", "personas", "welcome", "tour", "deal", "pin",
    ];
    let rates: Vec<String> = screens
        .into_iter()
        .filter_map(|name| {
            let ctx = Context::default();
            let (mut shell, t) = shell_on(&ctx, name);
            let rate = frame_rate(&mut shell, &ctx, t, Window::Shown);
            (rate > AT_REST).then(|| format!("{name} {rate:.0} fps"))
        })
        .collect();
    assert!(rates.is_empty(), "never at rest: {}", rates.join(", "));
}

#[test]
fn covers_wave_at_thirty_frames_a_second_at_most() {
    for name in ["afk", "streamer"] {
        let ctx = Context::default();
        let (mut shell, t) = shell_on(&ctx, name);
        let rate = frame_rate(&mut shell, &ctx, t, Window::Shown);
        // The app's timers add a frame here and there.
        assert!((20.0..45.0).contains(&rate), "{name} draws {rate:.0} fps");
    }
}

#[test]
fn covers_rest_while_the_window_is_out_of_sight() {
    for name in ["afk", "streamer"] {
        for window in [Window::Minimized, Window::Tray] {
            let ctx = Context::default();
            let (mut shell, t) = shell_on(&ctx, name);
            // The cover fades out first.
            frame_rate(&mut shell, &ctx, t, window);
            let rate = frame_rate(&mut shell, &ctx, t + 2.0, window);
            assert!(rate <= AT_REST, "{name}, {window:?}: {rate:.0} fps");
        }
    }
}

/// The low window has no clip to draw frames for: the refused deal still
/// fades and closes on time.
#[test]
fn refused_deal_moves_on_without_anything_drawing() {
    const LOW: [f32; 2] = [860.0, 440.0];
    let ctx = Context::default();
    let (mut shell, start) = shell_at(&ctx, "deal", LOW, "off");
    let Screen::App(app) = &mut shell.screen else {
        panic!("expected Screen::App");
    };
    let refuse = OnboardingEvent::Enough(None);
    let effects = app.onboarding.apply(&app.jobs, refuse, start, "steam");
    app.apply_effects(&ctx, effects);

    let (mut t, mut fades, mut saves) = (start, None, None);
    while saves.is_none() && t < start + 10.0 {
        let out = step_shell(&mut shell, &ctx, LOW, t, Vec::new());
        let Screen::App(app) = &shell.screen else {
            panic!("expected Screen::App");
        };
        let view = app.onboarding.view.as_ref().unwrap();
        if view.fading && fades.is_none() {
            fades = Some(t - start);
        }
        if view.submitting || view.persist_error {
            saves = Some(t - start);
        }
        let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        t += delay.as_secs_f64().clamp(1.0 / HZ, 10.0);
    }
    let (fades, saves) = (fades.unwrap_or(f64::MAX), saves.unwrap_or(f64::MAX));
    assert!((1.2..1.5).contains(&fades), "fades after {fades:.1} s");
    assert!((2.0..2.3).contains(&saves), "saves after {saves:.1} s");
}
