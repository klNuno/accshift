//! The UI zoom: the app is scaled by the zoom, its width divided by it.
//! How it is drawn depends on when the app was first rastered:
//!
//! - First rastered during the boot entrance (which scales the frame), it
//!   is drawn at the window's own scale and kept: that bitmap is scaled
//!   with a bilinear filter, so zoomed text is soft, as in the browser
//!   build. The software runner does this: the app lays out in
//!   `width / zoom` points, renders at that size and the frame is
//!   resampled to the window ([`resample`]).
//! - With no entrance (reduced motion), or from the first zoom change on,
//!   it is rastered at its final size: the zoom goes into egui's zoom
//!   factor and text rasterizes sharp. The glow runner always does this.
//!
//! A scene run owns the base factor (the scene's device scale over the
//! window's); the app publishes its UI zoom once it has settings. Nothing
//! changes the factor before that.

pub use accshift_paint::bilinear::resample;
use egui::{Context, Event, Id, RawInput};

const BASE: &str = "accshift-zoom/base";
const UI: &str = "accshift-zoom/ui";
const STAGE: &str = "accshift-zoom/stage";
const FRAME_INPUT: &str = "accshift-zoom/frame-input";
const WINDOW: &str = "accshift-zoom/window";
const UPSCALE: &str = "accshift-zoom/upscale";
const CLEAR_HOVER: &str = "accshift-zoom/clear-hover";

/// The factor the window itself needs, before the UI zoom.
pub fn set_base(ctx: &Context, base: f32) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(BASE), base));
}

/// The app's UI zoom, every frame once it has settings, and
/// whether the stage keeps the raster of the boot entrance.
pub fn set_ui(ctx: &Context, zoom: f32, upscale: bool) {
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique(UI), zoom);
        d.insert_temp(Id::unique(UPSCALE), upscale);
    });
}

/// Forgets the UI zoom: a new app has not published one yet.
pub fn clear_ui(ctx: &Context) {
    ctx.data_mut(|d| {
        d.remove_temp::<f32>(Id::unique(UI));
        d.remove_temp::<bool>(Id::unique(UPSCALE));
        d.remove_temp::<bool>(Id::unique(CLEAR_HOVER));
    });
}

/// Asks the next frame to drop any stale pointer hover after a zoom change
/// (unless a fresh pointer move arrives on that frame).
pub fn request_hover_clear(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(CLEAR_HOVER), true));
}

/// Takes the pending hover-clear request, if any.
pub fn take_hover_clear(ctx: &Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(Id::unique(CLEAR_HOVER)))
        .unwrap_or(false)
}

/// Whether the software runner scales the rendered stage (the boot
/// raster) rather than egui's zoom factor.
pub fn upscaled(ctx: &Context) -> bool {
    cfg!(feature = "software")
        && ctx
            .data(|d| d.get_temp::<bool>(Id::unique(UPSCALE)))
            .unwrap_or(false)
}

/// The window's own zoom factor (scene device scale over native), before the
/// UI zoom.
pub fn base(ctx: &Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(Id::unique(BASE)))
        .unwrap_or(1.0)
}

/// The published UI zoom, 1 when none is.
pub fn ui(ctx: &Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(Id::unique(UI)))
        .unwrap_or(1.0)
}

/// Before a software frame: `stage` is the zoom the runner scales the
/// frame by, 1 when egui's zoom factor carries it, and `raw` the frame's
/// input once in the stage's points ([`stage_input`]). Call it before the
/// pass starts: the zoom factor in force now is the one the frame's events
/// and screen were converted with ([`input_frame`]).
pub fn begin_frame(ctx: &Context, stage: f32, raw: &RawInput) {
    let input = stage * ctx.zoom_factor() / base(ctx);
    let window = raw.screen_rect.map(|r| r.size() * input);
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique(STAGE), stage);
        d.insert_temp(Id::unique(FRAME_INPUT), input);
        // `None` is egui's "same as last frame" (`InputState::begin_pass`
        // keeps its rect; egui-winit sends it while minimized): the window
        // kept its size, in base points whatever the zoom. Dropping it would
        // fall back to `content_rect`, which a pending zoom has rescaled.
        if let Some(window) = window {
            d.insert_temp(Id::unique(WINDOW), window);
        }
    });
}

fn stage(ctx: &Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(Id::unique(STAGE)))
        .unwrap_or(1.0)
}

/// The zoom this frame lays out at: the screen is the window divided by
/// it. It reads the zoom factor egui applied to the pass, so on the first
/// frame of a zoom change (egui switches factors as the pass begins) the
/// geometry already follows the new one.
pub fn frame(ctx: &Context) -> f32 {
    stage(ctx) * ctx.zoom_factor() / base(ctx)
}

/// The zoom this frame's input events are in: the factor in force when
/// they were received, before the pass applied a pending zoom change
/// (egui rescales the screen then, not the events).
pub fn input_frame(ctx: &Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(Id::unique(FRAME_INPUT)))
        .unwrap_or_else(|| frame(ctx))
}

/// `100vw` by `100vh` in the stage's points: the window's CSS size, which
/// the stage's transform leaves alone. It comes from the window's own
/// size ([`begin_frame`]): on the first frame of a zoom change egui
/// derives its screen from the last frame's, which the boot raster had
/// already divided by its zoom.
pub fn viewport(ctx: &Context) -> egui::Vec2 {
    ctx.data(|d| d.get_temp::<egui::Vec2>(Id::unique(WINDOW)))
        .unwrap_or_else(|| ctx.content_rect().size() * frame(ctx))
}

/// `.app-stage` in the stage's points. It is `flex: 1` in the column
/// `.app-frame`, so its `height: calc(100% / zoom)` loses to the flex
/// basis: the stage keeps the window's CSS height and only its width is
/// divided. Past 100% its bottom is cut off, below 100% a band of the
/// window under it stays empty.
pub fn stage_rect(ctx: &Context, screen: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        screen.min,
        egui::vec2(screen.width(), screen.height() * frame(ctx)),
    )
}

/// End of frame: the zoom factor the base and the UI zoom ask for. It
/// takes effect next frame. While the software runner scales the frame
/// itself, egui keeps the base factor.
pub fn apply(ctx: &Context) {
    let base = base(ctx);
    let Some(ui) = ctx.data(|d| d.get_temp::<f32>(Id::unique(UI))) else {
        return;
    };
    let want = if upscaled(ctx) { base } else { base * ui };
    if (ctx.zoom_factor() - want).abs() > 1e-5 {
        ctx.set_zoom_factor(want);
        ctx.request_repaint();
    }
}

/// Maps `events` by `scale` (stage points back into unscaled window CSS
/// points for the overlay pass).
pub fn scale_events(events: &[Event], scale: f32) -> Vec<Event> {
    if (scale - 1.0).abs() < 1e-6 {
        return events.to_vec();
    }
    events
        .iter()
        .map(|e| match e {
            Event::PointerMoved(p) => Event::PointerMoved((p.to_vec2() * scale).to_pos2()),
            Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } => Event::PointerButton {
                pos: (pos.to_vec2() * scale).to_pos2(),
                button: *button,
                pressed: *pressed,
                modifiers: *modifiers,
            },
            Event::Touch {
                device_id,
                id,
                phase,
                pos,
                force,
            } => Event::Touch {
                device_id: *device_id,
                id: *id,
                phase: *phase,
                pos: (pos.to_vec2() * scale).to_pos2(),
                force: *force,
            },
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta,
                modifiers,
                phase,
                source,
            } => Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: *delta * scale,
                modifiers: *modifiers,
                phase: *phase,
                source: *source,
            },
            other => other.clone(),
        })
        .collect()
}

/// The window's input in the stage's points: the screen is `1 / zoom` as
/// large and every pointer position moves with it.
pub fn stage_input(raw: &mut RawInput, zoom: f32) {
    if (zoom - 1.0).abs() < 1e-6 {
        return;
    }
    let k = 1.0 / zoom;
    if let Some(r) = &mut raw.screen_rect {
        *r = egui::Rect::from_min_size(r.min, r.size() * k);
    }
    for e in &mut raw.events {
        match e {
            Event::PointerMoved(p) => *p = (p.to_vec2() * k).to_pos2(),
            Event::PointerButton { pos, .. } | Event::Touch { pos, .. } => {
                *pos = (pos.to_vec2() * k).to_pos2();
            }
            _ => {}
        }
    }
}

/// The stage's pixel size for a window of `size` device pixels.
pub fn stage_size(size: [usize; 2], zoom: f32) -> [usize; 2] {
    size.map(|n| ((n as f32 / zoom - 1e-3).ceil() as usize).max(1))
}

/// The region of the window ([`resample`]'s `dst`) that reads the region
/// `[x, y, w, h]` of the stage.
pub fn resampled(
    [x, y, w, h]: [usize; 4],
    [sw, sh]: [usize; 2],
    [dw, dh]: [usize; 2],
    zoom: f32,
) -> [usize; 4] {
    // A window pixel reads two stage pixels in each direction, the last one
    // past the edge.
    let span = |from: usize, n: usize, src: usize, dst: usize| {
        let start = ((from as f32 - 0.5) * zoom - 0.5).floor().max(0.0) as usize;
        let end = if from + n >= src {
            dst
        } else {
            (((from + n) as f32 + 0.5) * zoom).ceil() as usize
        };
        let end = end.min(dst);
        (start.min(end), end - start.min(end))
    };
    let ((x, w), (y, h)) = (span(x, w, sw, dw), span(y, h, sh, dh));
    [x, y, w, h]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_without_a_screen_rect_keeps_the_window_size() {
        let ctx = Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 680.0));
        let sized = RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        };
        begin_frame(&ctx, 1.0, &sized);
        begin_frame(&ctx, 1.0, &RawInput::default());
        assert_eq!(viewport(&ctx), egui::vec2(1000.0, 680.0));
    }

    #[test]
    fn stage_size_rounds_up() {
        assert_eq!(stage_size([860, 440], 1.25), [688, 352]);
        assert_eq!(stage_size([1290, 660], 1.1), [1173, 600]);
        assert_eq!(stage_size([1290, 660], 0.9), [1434, 734]);
    }

    /// A stage that changed in one region: resampling what reads it gives
    /// the window a whole resample does.
    #[test]
    fn a_region_of_the_stage_lands_in_its_region_of_the_window() {
        for zoom in [0.8f32, 1.1, 1.25, 1.5, 2.0] {
            let window = [97, 61];
            let stage = stage_size(window, zoom);
            let whole = [0, 0, window[0], window[1]];
            let shade = |i: usize| [(i * 37 % 251) as u8, (i * 91 % 241) as u8, 7, 255];
            let mut src: Vec<[u8; 4]> = (0..stage[0] * stage[1]).map(shade).collect();
            let mut dst = vec![[0u8; 4]; window[0] * window[1]];
            resample(&src, stage, &mut dst, window, zoom, whole);
            let last = [stage[0] - 5, stage[1] - 4, 5, 4];
            for area @ [x, y, w, h] in [[0, 0, 3, 2], [10, 7, 6, 5], last] {
                for row in y..y + h {
                    src[row * stage[0] + x..][..w].fill([255, 0, 255, 255]);
                }
                let landed = resampled(area, stage, window, zoom);
                assert!(landed[2] * landed[3] < window[0] * window[1] / 4);
                resample(&src, stage, &mut dst, window, zoom, landed);
                let mut want = vec![[0u8; 4]; window[0] * window[1]];
                resample(&src, stage, &mut want, window, zoom, whole);
                assert!(dst == want, "zoom {zoom}, {area:?} on {landed:?}");
            }
        }
    }
}
