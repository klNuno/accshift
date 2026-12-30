//! A frame's pixels: the stage, its zoom into the window, and the unscaled
//! overlay over both. Only what changed since the last frame is drawn again.

use egui::{ClippedPrimitive, TexturesDelta};
use egui_software_backend::{bounds, BufferMutRef, ColorFieldOrder, EguiSoftwareRender, Region};

use super::present::backdrop_op;
use crate::zoom::{resample, resampled, stage_size};

/// What a pass draws, and its pixels per point.
pub(super) type Pass = (Vec<ClippedPrimitive>, f32);

pub(super) struct Compositor {
    render: EguiSoftwareRender,
    /// Texture changes not rasterized yet (a minimized window has no pixels).
    textures: TexturesDelta,
    /// The renderer of the unscaled overlay pass (onboarding, AFK, streamer,
    /// PIN lock), built on the first frame an overlay actually draws.
    overlay_render: Option<EguiSoftwareRender>,
    overlay_textures: TexturesDelta,
    /// Whether the overlay pass drew into the window buffer last frame.
    overlay_shown: bool,
    /// The UI zoom of the last frame, and the stage it rendered at that
    /// zoom before the resample ([`crate::zoom`]).
    zoom: f32,
    stage: Vec<[u8; 4]>,
    /// The stage's root pixels scaled into the window, an overlay's blur
    /// source while one shows on a zoomed stage.
    overlay_backdrop: Vec<[u8; 4]>,
}

fn renderer() -> EguiSoftwareRender {
    EguiSoftwareRender::new(ColorFieldOrder::Bgra)
        .with_glyph_coverage(crate::ui::text::coverage_tables())
        .with_backdrop(Box::new(backdrop_op))
}

impl Compositor {
    pub(super) fn new() -> Compositor {
        Compositor {
            render: renderer(),
            textures: Default::default(),
            overlay_render: None,
            overlay_textures: Default::default(),
            overlay_shown: false,
            zoom: 1.0,
            stage: Vec::new(),
            overlay_backdrop: Vec::new(),
        }
    }

    /// Queues the stage's texture changes until a frame draws.
    pub(super) fn queue_textures(&mut self, delta: TexturesDelta) {
        self.textures.append(delta);
    }

    /// Queues the overlay's.
    pub(super) fn queue_overlay_textures(&mut self, delta: TexturesDelta) {
        self.overlay_textures.append(delta);
    }

    /// The bytes the stage's renderer holds.
    pub(super) fn held_bytes(&self) -> [usize; 5] {
        self.render.held_bytes()
    }

    #[cfg(test)]
    pub(super) fn filter_runs(&self) -> usize {
        self.render.filter_runs()
    }

    /// Draws `stage` at `zoom` and `overlay` over it into `window`, which
    /// must hold the last frame unless `full` is set. The pixels are
    /// premultiplied BGRA over transparent, and GDI keeps the alpha byte, so
    /// the acrylic shows through where egui paints nothing. Returns the
    /// regions drawn: the rest of `window` is the frame already.
    pub(super) fn draw(
        &mut self,
        window: &mut [[u8; 4]],
        size: [usize; 2],
        zoom: f32,
        (prims, ppp): &Pass,
        overlay: Option<&Pass>,
        full: bool,
    ) -> Vec<Region> {
        let zoomed = (zoom - 1.0).abs() > 1e-6;
        let canvas = if zoomed { stage_size(size, zoom) } else { size };
        let whole = [0, 0, size[0], size[1]];
        let overlay = overlay.filter(|(prims, _)| !prims.is_empty());
        // A departing overlay leaves the whole stage to the window.
        let full =
            full || (zoom - self.zoom).abs() > 1e-6 || (self.overlay_shown && overlay.is_none());
        self.zoom = zoom;
        // Only an overlay's backdrop blur reads the stage's root pixels:
        // without one, a glass layer skips their composite.
        let layered = overlay.is_some_and(|(prims, _)| {
            prims
                .iter()
                .any(|p| matches!(p.primitive, egui::epaint::Primitive::Callback(_)))
        });
        self.render.keep_root_frame(layered);
        let drawn = if zoomed {
            // The stage, then the compositor's scale into the window.
            let pixels = canvas[0] * canvas[1];
            let full = full || self.stage.len() != pixels;
            self.stage.resize(pixels, [0; 4]);
            let mut stage = BufferMutRef::new(&mut self.stage, canvas[0], canvas[1]);
            let render = &mut self.render;
            let drawn = render.render_to_buffer(&mut stage, full, prims, &self.textures, *ppp);
            let land = |r: Region| {
                let area = resampled(r, canvas, size, zoom);
                resample(&self.stage, canvas, window, size, zoom, area);
                area
            };
            drawn.into_iter().map(land).collect()
        } else {
            self.stage = Vec::new();
            let mut target = BufferMutRef::new(window, size[0], size[1]);
            let render = &mut self.render;
            render.render_to_buffer(&mut target, full, prims, &self.textures, *ppp)
        };
        // Applied: epaint asserts a dropped delta was handled.
        self.textures.clear();
        let Some((prims, ppp)) = overlay else {
            if std::mem::take(&mut self.overlay_shown) {
                if let Some(render) = &mut self.overlay_render {
                    render.forget_overlay();
                }
                self.overlay_backdrop = Vec::new();
            }
            return drawn;
        };
        self.overlay_shown = true;
        let over = self.overlay_render.get_or_insert_with(renderer);
        let [w, h] = size;
        let changed = over.overlay_changes(w, h, prims, &self.overlay_textures, *ppp);
        let area = bounds(drawn.iter().copied().chain([changed]));
        if area[2] == 0 {
            return Vec::new();
        }
        if drawn != [area] {
            // The overlay lands on the bare stage, not on its last frame.
            if zoomed {
                resample(&self.stage, canvas, window, size, zoom, area);
            } else {
                self.render
                    .copy_frame_to_buffer(&mut BufferMutRef::new(window, w, h), area);
            }
        }
        let root = layered.then(|| self.render.root_pixels()).flatten();
        let root = match root.as_deref() {
            Some(root) if zoomed => {
                // Kept across frames: it only reallocates on a resize.
                let scaled = &mut self.overlay_backdrop;
                scaled.resize(w * h, [0; 4]);
                resample(root, canvas, scaled, size, zoom, whole);
                Some(&scaled[..])
            }
            root => root,
        };
        over.render_overlay(
            window,
            root,
            w,
            h,
            prims,
            &self.overlay_textures,
            *ppp,
            area,
        );
        self.overlay_textures.clear();
        vec![area]
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        // Deltas of frames a minimized or closing window never drew.
        self.textures.clear();
        self.overlay_textures.clear();
    }
}
