use std::num::NonZeroU32;
use std::time::Duration;

use super::compose::{Compositor, Pass};
use super::platform::{is_shortcut_press, is_stray_repeat};
use super::present::{frame_buffer, holds_last_frame, Faults, Present, LOGGED_FAULTS};
use super::window_ops::{hide_covered, take_minimize};

#[test]
fn shortcut_capture_ignores_synthetic_focus_presses() {
    assert!(!is_shortcut_press(true, false, true));
    assert!(!is_shortcut_press(true, true, false));
    assert!(!is_shortcut_press(false, false, false));
    assert!(is_shortcut_press(true, false, false));
}

#[test]
fn a_repeat_pressed_in_another_window_confirms_nothing() {
    use egui_winit::winit::keyboard::{Key, NamedKey};
    let (enter, space) = (Key::Named(NamedKey::Enter), Key::Named(NamedKey::Space));
    let up = |_| false;
    assert!(is_stray_repeat(&enter, true, true, up));
    assert!(is_stray_repeat(&space, true, true, up));
    assert!(is_stray_repeat(&enter, true, true, |key| {
        key == egui::Key::Space
    }));
    // Pressed here, a first press or a release: egui reads those right.
    assert!(!is_stray_repeat(&enter, true, true, |_| true));
    assert!(!is_stray_repeat(&enter, true, false, up));
    assert!(!is_stray_repeat(&enter, false, true, up));
    let arrow = Key::Named(NamedKey::ArrowDown);
    assert!(!is_stray_repeat(&arrow, true, true, up));
}

/// A presenter whose buffer fails a given number of times.
struct Flaky {
    failures: u32,
    rebuilt: u32,
}

impl Present for Flaky {
    type Buffer<'a> = ();

    fn rebuild(&mut self) -> Result<(), String> {
        self.rebuilt += 1;
        Ok(())
    }

    fn resize(&mut self, _: NonZeroU32, _: NonZeroU32) -> Result<(), String> {
        Ok(())
    }

    fn buffer(&mut self) -> Result<(), String> {
        if self.failures == 0 {
            return Ok(());
        }
        self.failures -= 1;
        Err("buffer: lost".into())
    }
}

#[test]
fn a_failed_frame_is_skipped_and_the_next_rebuilds_the_surface() {
    let size = NonZeroU32::new(8).unwrap();
    let mut presenter = Flaky {
        failures: 1,
        rebuilt: 0,
    };
    let mut faults = Faults::default();
    assert!(frame_buffer(&mut presenter, &mut faults, size, size).is_err());
    assert!(faults.logged());
    assert!(frame_buffer(&mut presenter, &mut faults, size, size).is_ok());
    assert_eq!(presenter.rebuilt, 1);
    faults.succeeded();
    // A healthy frame does not rebuild.
    assert!(frame_buffer(&mut presenter, &mut faults, size, size).is_ok());
    assert_eq!(presenter.rebuilt, 1);
}

#[test]
fn repeated_failures_back_off_and_stop_logging() {
    let mut faults = Faults::default();
    let mut last = Duration::ZERO;
    for _ in 0..LOGGED_FAULTS {
        faults.fail();
        assert!(faults.logged());
        assert!(faults.retry_after() > last);
        last = faults.retry_after();
    }
    for _ in 0..20 {
        faults.fail();
    }
    assert!(!faults.logged());
    assert_eq!(faults.retry_after(), Duration::from_secs(1));
}

/// A scene's app in the runner's shell without a window: what `paint`
/// hands the renderer.
struct Stage {
    ctx: egui::Context,
    shell: crate::Shell,
    scale: f32,
    /// The window in points.
    size: egui::Vec2,
    /// The clock runs at 60 frames a second whatever the machine does, so
    /// two runs draw the same frames.
    time: f64,
    /// Deltas for the persistent renderer, cleared once applied.
    textures: egui::TexturesDelta,
    /// Every delta so far, for a renderer built fresh each frame.
    every_texture: egui::TexturesDelta,
    /// The same two for the overlay pass.
    overlay_textures: egui::TexturesDelta,
    every_overlay_texture: egui::TexturesDelta,
    /// What the next frame hears besides the pointer.
    events: Vec<egui::Event>,
}

/// One frame of a [`Stage`].
struct Drawn {
    stage: Pass,
    overlay: Option<Pass>,
    zoom: f32,
    /// Seconds until the frame it asks for.
    #[cfg(target_os = "linux")]
    wait: f64,
    /// Whether the next frame comes at the screen's own rate.
    #[cfg(target_os = "linux")]
    in_use: bool,
    /// Milliseconds the interface took, then the tessellation.
    #[cfg(target_os = "linux")]
    took: [f64; 2],
}

impl Stage {
    fn new(scene: &str, scale: f32) -> Stage {
        Self::of(&Self::scene(scene), scale)
    }

    fn scene(name: &str) -> crate::harness::Scene {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("parity/scenes")
            .join(format!("{name}.json"));
        crate::harness::load(&path).unwrap()
    }

    fn of(scene: &crate::harness::Scene, scale: f32) -> Stage {
        let ctx = egui::Context::default();
        let screen = crate::Screen::for_scene(&ctx, scene).unwrap();
        let mut stage = Stage {
            ctx,
            shell: crate::Shell::new(screen, None),
            scale,
            size: egui::vec2(860.0, 440.0),
            time: 0.0,
            textures: Default::default(),
            every_texture: Default::default(),
            overlay_textures: Default::default(),
            every_overlay_texture: Default::default(),
            events: Vec::new(),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut streak = 0;
        while streak < 3 {
            assert!(std::time::Instant::now() < deadline, "never settled");
            stage.frame(egui::pos2(250.0, 18.0));
            streak = if stage.shell.screen.ready() {
                streak + 1
            } else {
                0
            };
        }
        stage
    }

    fn pixels(&self) -> [usize; 2] {
        [self.size.x, self.size.y].map(|n| (n * self.scale) as usize)
    }

    /// One frame with the pointer at `pointer` (points): its primitives and
    /// pixels per point.
    fn frame(&mut self, pointer: egui::Pos2) -> (Vec<egui::ClippedPrimitive>, f32) {
        self.time += 1.0 / 60.0;
        self.run(Some(pointer), true).stage
    }

    /// One frame at [`Self::time`], both passes of it.
    fn run(&mut self, pointer: Option<egui::Pos2>, focused: bool) -> Drawn {
        let mut raw = egui::RawInput {
            focused,
            time: Some(self.time),
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
            events: (pointer.map(egui::Event::PointerMoved).into_iter())
                .chain(self.events.drain(..))
                .collect(),
            ..Default::default()
        };
        let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        vp.native_pixels_per_point = Some(self.scale);
        vp.focused = Some(focused);
        let zoom = self.shell.stage_zoom(&self.ctx);
        self.shell.input_hook(&self.ctx, &mut raw, zoom);
        crate::zoom::begin_frame(&self.ctx, zoom, &raw);
        let shell = &mut self.shell;
        #[cfg(target_os = "linux")]
        let started = std::time::Instant::now();
        let mut out = self.ctx.run_ui(raw, |ui| shell.frame(ui));
        #[cfg(target_os = "linux")]
        let ui_done = std::time::Instant::now();
        let delta = std::mem::take(&mut out.textures_delta);
        self.every_texture.append(delta.clone());
        self.textures.append(delta);
        let overlay = self.shell.take_overlay().map(|(ctx, mut out)| {
            let delta = std::mem::take(&mut out.textures_delta);
            self.every_overlay_texture.append(delta.clone());
            self.overlay_textures.append(delta);
            (
                ctx.tessellate(out.shapes, out.pixels_per_point),
                out.pixels_per_point,
            )
        });
        let ppp = out.pixels_per_point;
        let stage = (self.ctx.tessellate(out.shapes, ppp), ppp);
        Drawn {
            stage,
            overlay,
            zoom,
            #[cfg(target_os = "linux")]
            wait: out.viewport_output[&egui::ViewportId::ROOT]
                .repaint_delay
                .as_secs_f64(),
            #[cfg(target_os = "linux")]
            in_use: crate::ui::anim::in_use(&self.ctx),
            #[cfg(target_os = "linux")]
            took: [ui_done - started, ui_done.elapsed()].map(|t| t.as_secs_f64() * 1000.0),
        }
    }

    /// What `paint` does with `frame`: the regions drawn.
    fn compose(
        &mut self,
        pixels: &mut Compositor,
        window: &mut [[u8; 4]],
        frame: &Drawn,
        full: bool,
    ) -> Vec<[usize; 4]> {
        pixels.queue_textures(std::mem::take(&mut self.textures));
        pixels.queue_overlay_textures(std::mem::take(&mut self.overlay_textures));
        let overlay = frame.overlay.as_ref();
        pixels.draw(
            window,
            self.pixels(),
            frame.zoom,
            &frame.stage,
            overlay,
            full,
        )
    }

    /// `frame` as a compositor that never drew makes it.
    fn alone(&self, frame: &Drawn) -> Vec<[u8; 4]> {
        let mut pixels = Compositor::new();
        pixels.queue_textures(self.every_texture.clone());
        pixels.queue_overlay_textures(self.every_overlay_texture.clone());
        let size = self.pixels();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        let overlay = frame.overlay.as_ref();
        pixels.draw(&mut window, size, frame.zoom, &frame.stage, overlay, true);
        window
    }

    fn secure(&self) -> &accshift_app::secure::SecureScreen {
        let crate::Screen::App(app) = &self.shell.screen else {
            panic!("expected Screen::App");
        };
        &app.booted().unwrap().secure
    }

    /// Frames until the AFK cover came: its timer runs on the wall clock.
    fn wait_for_the_cover(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !self.secure().afk_overlay_visible() {
            assert!(std::time::Instant::now() < deadline, "never covered");
            std::thread::sleep(Duration::from_millis(20));
            self.time += 0.02;
            self.run(None, true);
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.textures.clear();
        self.every_texture.clear();
        self.overlay_textures.clear();
        self.every_overlay_texture.clear();
    }
}

fn renderer() -> egui_software_backend::EguiSoftwareRender {
    egui_software_backend::EguiSoftwareRender::new(egui_software_backend::ColorFieldOrder::Bgra)
        .with_glyph_coverage(crate::ui::text::coverage_tables())
        .with_backdrop(Box::new(super::present::backdrop_op))
}

/// What `paint` does with a frame and a window buffer that holds the last
/// one: the presented regions.
fn present(
    render: &mut egui_software_backend::EguiSoftwareRender,
    window: &mut [[u8; 4]],
    [w, h]: [usize; 2],
    (prims, ppp): &(Vec<egui::ClippedPrimitive>, f32),
    textures: &mut egui::TexturesDelta,
    full: bool,
) -> Vec<[usize; 4]> {
    let mut buffer = egui_software_backend::BufferMutRef::new(window, w, h);
    let drawn = render.render_to_buffer(&mut buffer, full, prims, textures, *ppp);
    textures.clear();
    drawn
}

/// The window hides after its last frame: with streamer mode on and nothing
/// streaming, that frame is covered, so what Windows shows first when the
/// window comes back is not the grid. With it off nothing more is drawn.
#[test]
fn the_window_hides_after_a_covered_frame() {
    let at = egui::pos2(430.0, 300.0);
    for auto in [true, false] {
        let mut scene = Stage::scene("streamer-glass-dark-100");
        scene.streaming = false;
        if !auto {
            scene.seed = None;
        }
        let mut stage = Stage::of(&scene, 1.0);
        let size = stage.pixels();
        let mut render = renderer();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        for _ in 0..3 {
            let frame = stage.frame(at);
            present(
                &mut render,
                &mut window,
                size,
                &frame,
                &mut stage.textures,
                true,
            );
        }
        let clear = window.clone();
        let mut done = (stage, Vec::new());
        hide_covered(
            &mut done,
            |(stage, _)| stage.shell.cover_to_hide(true),
            |(stage, log)| {
                let frame = stage.frame(at);
                let textures = &mut stage.textures;
                present(&mut render, &mut window, size, &frame, textures, true);
                log.push("frame");
            },
            |(_, log)| log.push("hide"),
        );
        let changed = clear
            .iter()
            .zip(&window)
            .filter(|(a, b)| a.iter().zip(b.iter()).any(|(a, b)| a.abs_diff(*b) > 8))
            .count();
        println!("auto {auto}: {:?}, {changed} pixels changed", done.1);
        if let Some(dir) = std::env::var_os("ACCSHIFT_TEST_SHOTS") {
            for (name, pixels) in [("clear", &clear), ("last", &window)] {
                let rgba: Vec<u8> = pixels
                    .iter()
                    .flat_map(|p| [p[2], p[1], p[0], 255])
                    .collect();
                let file = std::path::Path::new(&dir).join(format!("hide-{auto}-{name}.png"));
                image::save_buffer(
                    file,
                    &rgba,
                    size[0] as u32,
                    size[1] as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
        }
        if auto {
            assert_eq!(done.1, ["frame", "hide"], "HIDES_CLEAR: no covered frame");
            // The blur spreads every edge of the grid.
            assert!(changed > window.len() / 20, "{changed} pixels changed");
        } else {
            assert_eq!(done.1, ["hide"]);
        }
    }
}

#[test]
fn a_minimize_leaves_the_frames_commands_and_a_restore_stays() {
    use egui::ViewportCommand::{Focus, Minimized};
    let mut commands = vec![Focus, Minimized(true), Minimized(false)];
    assert!(take_minimize(&mut commands));
    assert_eq!(commands, [Focus, Minimized(false)]);
    assert!(!take_minimize(&mut commands));
}

/// The cards the `cardext` scenes hover, with the title bar in between.
const HOVERS: [(f32, f32); 5] = [
    (205.0, 150.0),
    (425.0, 150.0),
    (250.0, 18.0),
    (535.0, 150.0),
    (755.0, 150.0),
];

/// Hovering glass cards, moving between them and leaving them: the window
/// buffer, fed only what each frame presents, holds the frame a renderer
/// built fresh for it draws, and a still hover presents less than the
/// whole window.
#[test]
fn a_hovered_glass_card_presents_only_what_changed() {
    for scale in [1.0f32, 1.5] {
        let mut stage = Stage::new("cardext-glass-dark-100", scale);
        let size = stage.pixels();
        let mut render = renderer();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        let mut first = true;
        let mut still = usize::MAX;
        for (n, &(x, y)) in HOVERS.iter().enumerate() {
            for step in 0..4 {
                // A pixel of jiggle: the pointer moves, the card stays hovered.
                let frame = stage.frame(egui::pos2(x + (step % 2) as f32, y));
                let presented = present(
                    &mut render,
                    &mut window,
                    size,
                    &frame,
                    &mut stage.textures,
                    first,
                );
                first = false;
                if n == 0 && step == 3 {
                    still = presented.iter().map(|r| r[2] * r[3]).sum();
                }
                let mut fresh = renderer();
                let mut expected = vec![[0u8; 4]; size[0] * size[1]];
                let mut every = stage.every_texture.clone();
                present(&mut fresh, &mut expected, size, &frame, &mut every, true);
                // A cached canvas can land a level off a fresh one on a few
                // edge pixels (main does it too, about one run in six); a
                // stale pixel is a card's glass against the page.
                let wrong = window
                    .iter()
                    .zip(&expected)
                    .filter(|(a, b)| a.iter().zip(b.iter()).any(|(a, b)| a.abs_diff(*b) > 2))
                    .count();
                assert_eq!(
                    wrong, 0,
                    "@{scale} hover {n} step {step}: {wrong} pixels differ"
                );
            }
        }
        let whole = size[0] * size[1];
        assert!(
            still < whole / 2,
            "@{scale}: a still hover presented {still} of {whole} pixels"
        );
    }
}

/// A glass card hovered for 150 frames, the pointer jiggling a pixel, the
/// first 30 left out: renderer time (`render_to_buffer`, which copies into
/// the window buffer) and presented pixels per frame. `cargo test
/// --release -p accshift-egui --lib hovered_glass_card_frame_cost --
/// --ignored --nocapture`.
#[test]
#[ignore]
fn hovered_glass_card_frame_cost() {
    for scale in [1.0f32, 1.5] {
        let mut stage = Stage::new("cardext-glass-dark-100", scale);
        let size = stage.pixels();
        let mut render = renderer();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        let mut times = Vec::new();
        let mut presented = 0usize;
        for i in 0..150 {
            let frame = stage.frame(egui::pos2(205.0 + (i % 2) as f32, 150.0));
            let started = std::time::Instant::now();
            let rects = present(
                &mut render,
                &mut window,
                size,
                &frame,
                &mut stage.textures,
                i == 0,
            );
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            if i >= 30 {
                times.push(ms);
                presented += rects.iter().map(|r| r[2] * r[3]).sum::<usize>();
            }
        }
        let frames = times.len();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "hovered glass card @{scale}: {frames} frames, raster median {:.3} ms, p99 {:.3} ms, presented {} px a frame of {}",
            times[frames / 2],
            times[(frames * 99).div_ceil(100) - 1],
            presented / frames,
            size[0] * size[1],
        );
    }
}

/// Two window buffers presented in turn (Wayland's swap): each one holds
/// the frame before last, so it gets every pixel, and the old card leaves
/// no glass behind.
#[test]
fn swapped_window_buffers_keep_no_old_card() {
    let mut stage = Stage::new("cardext-glass-dark-100", 1.0);
    let size = stage.pixels();
    let mut render = renderer();
    let mut windows = [
        vec![[0u8; 4]; size[0] * size[1]],
        vec![[0u8; 4]; size[0] * size[1]],
    ];
    let mut frames = 0usize;
    for &(x, y) in &HOVERS {
        for step in 0..3 {
            let frame = stage.frame(egui::pos2(x + (step % 2) as f32, y));
            // softbuffer's age: 0 for a buffer never presented, then 2.
            let age = if frames < 2 { 0 } else { 2 };
            let window = &mut windows[frames % 2];
            let full = !holds_last_frame(age);
            present(&mut render, window, size, &frame, &mut stage.textures, full);
            let mut fresh = renderer();
            let mut expected = vec![[0u8; 4]; size[0] * size[1]];
            let mut every = stage.every_texture.clone();
            present(&mut fresh, &mut expected, size, &frame, &mut every, true);
            let wrong = window
                .iter()
                .zip(&expected)
                .filter(|(a, b)| a.iter().zip(b.iter()).any(|(a, b)| a.abs_diff(*b) > 2))
                .count();
            assert_eq!(
                wrong, 0,
                "frame {frames} at ({x}, {y}): {wrong} pixels differ"
            );
            frames += 1;
        }
    }
}

/// Pixels of `window` more than two levels off `expected`: a cached canvas
/// can land a level off a fresh one on a few edge pixels.
fn stale(window: &[[u8; 4]], expected: &[[u8; 4]]) -> usize {
    let off = |(a, b): &(&[u8; 4], &[u8; 4])| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 2);
    window.iter().zip(expected).filter(off).count()
}

/// A cover over the grid, from its first frame to the grid again: the window,
/// fed only what each frame draws, holds what a new compositor makes of the
/// frame. The app is blurred once as the cover comes, and the wave draws the
/// letters alone.
#[test]
fn a_cover_blurs_the_app_once_and_its_wave_draws_the_letters_alone() {
    for (afk, percent) in [(true, 125), (false, 100)] {
        let mut scene = Stage::scene("streamer-glass-dark-100");
        scene.streaming = !afk;
        scene.seed = Some(serde_json::json!({ "SETTINGS": {
            "inactivityBlurSeconds": i32::from(afk),
            "streamerMode": if afk { "off" } else { "auto" },
            "animations": "on",
            "uiScalePercent": percent,
        }}));
        let mut stage = Stage::of(&scene, 1.0);
        let size = stage.pixels();
        let mut pixels = Compositor::new();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        let frame = stage.run(None, true);
        stage.compose(&mut pixels, &mut window, &frame, true);
        if afk {
            stage.wait_for_the_cover();
        }
        let name = if afk { "afk" } else { "streamer" };
        let mut play = |stage: &mut Stage, pointer: Option<egui::Pos2>, frames: usize, fps: f64| {
            let mut most = 0;
            for n in 0..frames {
                stage.time += 1.0 / fps;
                let frame = stage.run(pointer, true);
                let drawn = stage.compose(&mut pixels, &mut window, &frame, false);
                most = most.max(drawn.iter().map(|r| r[2] * r[3]).sum());
                if n % 7 == 0 || n + 1 == frames {
                    let wrong = stale(&window, &stage.alone(&frame));
                    let at = stage.time;
                    assert_eq!(wrong, 0, "{name} {percent}% at {at:.2}: {wrong} pixels");
                }
            }
            (most, pixels.filter_runs())
        };
        // The fades, then the wave: the AFK letters show after 2.5 s.
        play(&mut stage, None, 60, 13.0);
        let (most, runs) = play(&mut stage, None, 14, 30.0);
        assert!(most > 0, "{name} {percent}%: the letters are still");
        let whole = size[0] * size[1];
        assert!(most < whole / 3, "{name}: the wave draws {most} of {whole}");
        assert!(runs <= 2, "{name} {percent}%: {runs} blurs for one cover");
        if afk {
            let (_, after) = play(&mut stage, Some(egui::pos2(430.0, 8.0)), 24, 17.0);
            assert!(!stage.secure().is_obscured());
            assert_eq!(after, runs, "{name} {percent}%: a blur as the cover goes");
        }
    }
}

/// Processor time of the whole process so far in milliseconds, every thread.
#[cfg(target_os = "linux")]
fn cpu_ms() -> f64 {
    let tasks = std::fs::read_dir("/proc/self/task").unwrap();
    let ns = |task: std::io::Result<std::fs::DirEntry>| -> Option<f64> {
        let stat = std::fs::read_to_string(task.ok()?.path().join("schedstat")).ok()?;
        stat.split_whitespace().next()?.parse().ok()
    };
    tasks.filter_map(ns).sum::<f64>() / 1e6
}

/// What the AFK cover costs the processor, on a 240 Hz screen: the frames the
/// app asks for, drawn as `paint` does and copied as a blit would. The share
/// is the one of 16 logical processors, as the Task Manager counts.
/// `ACCSHIFT_COST=4k` measures the largest window instead. `cargo test
/// --release -p accshift-egui --lib cover_frame_cost -- --ignored
/// --nocapture`.
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn cover_frame_cost() {
    egui_software_backend::start_threads();
    let large = std::env::var("ACCSHIFT_COST").is_ok_and(|v| v == "4k");
    let (name, points) = if large {
        ("3840x2160", egui::vec2(3840.0, 2160.0))
    } else {
        ("1140x979", egui::vec2(1140.0, 979.0))
    };
    for (hover, percent) in [(false, 100), (true, 100), (false, 110)] {
        let mut scene = Stage::scene("secure-afk-early-glass-dark-100");
        scene.seed = Some(serde_json::json!({ "SETTINGS": {
            "inactivityBlurSeconds": 4,
            "animations": "on",
            "uiScalePercent": percent,
        }}));
        if hover {
            // Its fourth name overflows the card and runs.
            scene.scenario = "dev".into();
        }
        let mut stage = Stage::of(&scene, 1.0);
        stage.size = points;
        let size = stage.pixels();
        let mut pixels = Compositor::new();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        let mut screen = window.clone();
        let mut full = true;
        let mut run = |stage: &mut Stage,
                       label: &str,
                       secs: f64,
                       at: Option<egui::Pos2>,
                       on: bool| {
            let (cpu, end) = (cpu_ms(), stage.time + secs);
            let (mut frames, mut drawn, mut at) = (0u32, 0usize, at);
            while stage.time < end {
                let pointer = if label == "hovering" {
                    // Over a row of cards, 500 points a second.
                    let x = 120.0 + ((stage.time * 500.0) % 1800.0 - 900.0).abs();
                    Some(egui::pos2(x as f32, 150.0))
                } else {
                    at.take()
                };
                let frame = stage.run(pointer, on);
                let regions = stage.compose(&mut pixels, &mut window, &frame, full);
                full = false;
                for [x, y, w, h] in regions {
                    drawn += w * h;
                    for row in y..y + h {
                        let at = row * size[0] + x;
                        screen[at..at + w].copy_from_slice(&window[at..at + w]);
                    }
                }
                frames += 1;
                // egui asks for a frame at once after its first ones.
                let least = if frame.in_use { 240.0 } else { 60.0 };
                let wait = if label == "hovering" { 0.0 } else { frame.wait };
                let wait = wait.clamp(1.0 / least, 1.0);
                // The app's timers run on the wall clock: one near enough to
                // look like a screen that draws passes for real.
                if wait < 0.2 {
                    std::thread::sleep(Duration::from_secs_f64(wait));
                }
                stage.time += wait;
            }
            let cpu = cpu_ms() - cpu;
            println!(
                "{name} {percent}% hover {hover} {label}: {:.0} fps, {:.2} ms a frame, {:.0} ms in {secs} s = {:.2}% of the processor, {} px a frame",
                f64::from(frames) / secs,
                cpu / f64::from(frames),
                cpu,
                cpu / secs / 160.0,
                drawn / frames as usize,
            );
        };
        let at = if hover {
            egui::pos2(700.0, 150.0)
        } else {
            egui::pos2(430.0, 8.0)
        };
        run(&mut stage, "grid", 0.5, Some(at), true);
        run(&mut stage, "grid at rest", 2.0, None, true);
        run(&mut stage, "hovering", 2.0, None, true);
        stage.wait_for_the_cover();
        run(&mut stage, "blur in", 1.0, None, true);
        run(&mut stage, "letters in", 3.0, None, true);
        run(&mut stage, "wave", 4.0, None, true);
        run(&mut stage, "focus lost", 1.0, None, false);
        run(&mut stage, "no focus", 4.0, None, false);
        run(&mut stage, "focus back", 1.0, None, true);
        let away = Some(at + egui::vec2(1.0, 0.0));
        run(&mut stage, "cover gone", 1.0, away, true);
    }
}

/// What a frame costs while the app is in use, by phase: a list that
/// scrolls, cards the pointer crosses, a page that opens. A 240 Hz screen
/// leaves 4.17 ms to each. `ACCSHIFT_COST=4k` measures the largest window.
/// `cargo test --release -p accshift-egui --lib use_frame_cost -- --ignored
/// --nocapture`.
#[cfg(target_os = "linux")]
#[test]
#[ignore]
fn use_frame_cost() {
    egui_software_backend::start_threads();
    let large = std::env::var("ACCSHIFT_COST").is_ok_and(|v| v == "4k");
    let size_px = if large {
        [3840.0, 2160.0]
    } else {
        [1140.0, 979.0]
    };
    for (name, scale) in [
        ("workspace-huge-100", 1.0f32),
        ("workspace-huge-100", 1.5),
        ("list-glass-dark-100", 1.5),
    ] {
        // Large enough for the 200 accounts not to fit.
        let scale = if large { scale + 1.0 } else { scale };
        let mut scene = Stage::scene(name);
        scene.scenario = "huge".into();
        let view = if name.starts_with("list") {
            "list"
        } else {
            "grid"
        };
        scene.seed = Some(serde_json::json!({
            "SETTINGS": { "animations": "on" },
            "VIEW_MODE": view,
        }));
        let mut stage = Stage::of(&scene, scale);
        stage.size = egui::vec2(size_px[0], size_px[1]) / scale;
        let size = stage.pixels();
        let mut pixels = Compositor::new();
        let mut window = vec![[0u8; 4]; size[0] * size[1]];
        let mut screen = window.clone();
        let mut full = true;
        let mut run =
            |stage: &mut Stage,
             label: &str,
             frames: usize,
             input: &dyn Fn(usize) -> (Option<egui::Pos2>, Vec<egui::Event>)| {
                let mut took = vec![Vec::new(); 5];
                let mut drawn = 0usize;
                let cpu = cpu_ms();
                for i in 0..frames {
                    stage.time += 1.0 / 240.0;
                    let (at, events) = input(i);
                    stage.events = events;
                    let frame = stage.run(at, true);
                    let started = std::time::Instant::now();
                    let regions = stage.compose(&mut pixels, &mut window, &frame, full);
                    let composed = std::time::Instant::now();
                    full = false;
                    for [x, y, w, h] in regions {
                        drawn += w * h;
                        for row in y..y + h {
                            let at = row * size[0] + x;
                            screen[at..at + w].copy_from_slice(&window[at..at + w]);
                        }
                    }
                    let ms = [
                        frame.took[0],
                        frame.took[1],
                        (composed - started).as_secs_f64() * 1000.0,
                        composed.elapsed().as_secs_f64() * 1000.0,
                    ];
                    took[4].push(ms.iter().sum::<f64>());
                    for (all, ms) in took.iter_mut().zip(ms) {
                        all.push(ms);
                    }
                }
                let cpu = (cpu_ms() - cpu) / frames as f64;
                let at = |all: &mut Vec<f64>, part: usize| {
                    all.sort_by(f64::total_cmp);
                    all[(all.len() * part / 100).min(all.len() - 1)]
                };
                let [ui, tess, raster, copy] = [0, 1, 2, 3].map(|n| at(&mut took[n], 50));
                println!(
                "{name} {}x{} @{scale} {label}: frame p50 {:.2} p95 {:.2} max {:.2} ms (ui {ui:.2}, tessellate {tess:.2}, raster {raster:.2}, copy {copy:.2}), {cpu:.2} ms of processor, {:.0}% of the window",
                size[0],
                size[1],
                at(&mut took[4], 50),
                at(&mut took[4], 95),
                at(&mut took[4], 100),
                100.0 * drawn as f64 / frames as f64 / (size[0] * size[1]) as f64,
            );
            };
        let middle = egui::pos2(stage.size.x / 2.0, stage.size.y / 2.0);
        let still = |_: usize| (None, Vec::new());
        run(&mut stage, "settling", 240, &|i| {
            ((i == 0).then_some(middle), Vec::new())
        });
        // A notch every 25 frames, down then up.
        run(&mut stage, "scrolling", 480, &|i| {
            let turn = if i < 240 { -1.0 } else { 1.0 };
            let notch = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, turn),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            };
            (
                Some(middle),
                if i % 25 == 0 { vec![notch] } else { Vec::new() },
            )
        });
        run(&mut stage, "at rest", 120, &still);
        run(&mut stage, "hovering", 480, &|i| {
            let x = 120.0 + ((i as f32 * 2.0) % 1200.0 - 600.0).abs();
            (Some(egui::pos2(x, 150.0)), Vec::new())
        });
        let press = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(87.0, 18.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(&mut stage, "opening the settings", 120, &|i| {
            let events = match i {
                1 => vec![press(true)],
                2 => vec![press(false)],
                _ => Vec::new(),
            };
            (Some(egui::pos2(87.0, 18.0)), events)
        });
    }
}
