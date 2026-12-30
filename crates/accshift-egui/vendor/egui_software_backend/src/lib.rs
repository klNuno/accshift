//! CPU software render backend for egui
//!
//! Performance will be very poor without compiler optimizations. Run in release or use (Cargo.toml):
//!```toml
//!# Enable high optimizations for dependencies
//![profile.dev.package."*"]
//!opt-level = 3
//!```
//!

#![allow(clippy::needless_doctest_main)]
#![no_std]
extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use core::ops::Range;

use alloc::{borrow::Cow, vec, vec::Vec};

use ahash::{HashMap, HashSet};
use egui::{Color32, Mesh, Pos2, Vec2, vec2};

#[cfg(feature = "raster_stats")]
use crate::stats::RasterStats;
use crate::{
    backdrop::BackdropOp,
    cache::{CachedPrimitive, FINE, Outline, PxRect, composite},
    color::{AvailableImpl, SelectedImpl, swizzle_rgba_bgra},
    egui_texture::EguiTexture,
    glyph_coverage::GlyphAtlas,
    render::{draw_egui_mesh, egui_orient2df},
};

pub mod backdrop;
mod cache;
pub(crate) mod color;
pub(crate) mod egui_texture;
pub mod glyph_coverage;
pub(crate) mod math;
pub(crate) mod raster;
pub(crate) mod render;
#[cfg(feature = "raster_stats")]
pub mod stats;

#[inline(always)]
#[allow(dead_code)]
pub(crate) fn sse41() -> bool {
    #[cfg(all(target_arch = "x86_64", feature = "std"))]
    return std::arch::is_x86_feature_detected!("sse4.1");
    #[cfg(any(not(target_arch = "x86_64"), not(feature = "std")))]
    return false;
}

#[inline(always)]
#[allow(dead_code)]
pub(crate) fn neon() -> bool {
    #[cfg(all(target_arch = "aarch64", feature = "std"))]
    // This should always be true on aarch64
    return std::arch::is_aarch64_feature_detected!("neon");
    #[cfg(any(not(target_arch = "aarch64"), not(feature = "std")))]
    return false;
}

const TILE_SIZE: usize = 64;

/// Used to define the color swizzle order. Some backends require Rgba and others require Bgra. The renderer swizzles
/// textures as they are loaded so they can later be rasterized directly onto the frame buffer.
#[derive(Copy, Clone, Default)]
pub enum ColorFieldOrder {
    #[default]
    Rgba,
    Bgra,
}

/// Software render backend for egui.
pub struct EguiSoftwareRender {
    textures: HashMap<egui::TextureId, EguiTexture>,
    /// What each job of the last frame drew, by [`FrameKey::jobs`].
    cached_primitives: HashMap<u64, CachedPrimitive>,
    /// Those that draw nothing.
    blank_jobs: HashSet<u64>,
    /// The tiles a primitive moved from this frame.
    vacated_tiles: Vec<[u16; 2]>,
    /// How many primitives `render_to_canvas` has rasterized.
    prims_drawn: usize,
    tiles_dim: [usize; 2],
    dirty_tiles: Vec<u8>,
    target_size: Vec2,
    prims_updated_this_frame: usize,
    output_field_order: ColorFieldOrder,
    canvas: Canvas,
    redraw_everything_this_frame: bool,
    convert_tris_to_rects: bool,
    allow_raster_opt: bool,
    cacheing_enabled: bool,
    simd_impl: AvailableImpl,
    /// Per-colour coverage copies of the font atlas, when the caller gave
    /// tables (`with_glyph_coverage`).
    glyph_atlas: Option<GlyphAtlas>,
    /// Reads backdrop operations out of paint callbacks (`with_backdrop`).
    backdrop_classifier: Option<BackdropClassifier>,
    backdrop: Backdrop,
    /// `render_overlay`'s blurred layer backdrops, by layer.
    overlay_blurs: Vec<Option<OverlayBlur>>,
    /// How many layer backdrops `render_overlay` has blurred.
    overlay_blur_runs: usize,
    /// The last overlay pass, and the scale and window it was drawn for,
    /// `None` when it had a layer ([`Self::overlay_changes`]).
    overlay_jobs: Vec<OverlayJob>,
    overlay_frame: Option<(u32, [usize; 2])>,
    /// What the last `render_to_canvas` drew.
    last_frame: Option<FrameKey>,
    /// How many first-layer backdrops `render_to_canvas` has blurred.
    blur_runs: usize,
    /// How many times `render_to_canvas` has drawn a filter's levels.
    filter_runs: usize,
    #[cfg(feature = "raster_stats")]
    pub stats: RasterStats,
}

/// A hash of `pixels`, to tell an unchanged backdrop.
fn pixels_hash(pixels: &[[u8; 4]]) -> u64 {
    use core::hash::Hasher;
    let mut h = ahash::AHasher::default();
    h.write(pixels.as_flattened());
    h.finish()
}

/// The mesh `job` draws, `None` for a callback.
fn job_outline(job: &egui::ClippedPrimitive) -> Option<Outline> {
    match &job.primitive {
        egui::epaint::Primitive::Mesh(mesh) => Some(Outline::of(mesh, &job.clip_rect)),
        egui::epaint::Primitive::Callback(_) => None,
    }
}

/// A hash of what `job` draws, 0 for a callback.
fn job_hash(job: &egui::ClippedPrimitive) -> u64 {
    job_outline(job).map_or(0, |outline| outline.hash)
}

/// [`job_hash`] of several jobs, in order.
fn jobs_hash(jobs: &[egui::ClippedPrimitive]) -> u64 {
    use core::hash::Hasher;
    let mut h = ahash::AHasher::default();
    for job in jobs {
        h.write_u64(job_hash(job));
    }
    h.finish()
}

/// A job of an overlay pass ([`EguiSoftwareRender::overlay_changes`]).
struct OverlayJob {
    /// [`job_hash`].
    hash: u64,
    /// Where it draws.
    region: Region,
    /// Its texture got other pixels since the last pass.
    repainted: bool,
}

impl OverlayJob {
    /// Whether it draws what `last` drew.
    fn same(&self, last: &OverlayJob) -> bool {
        self.hash == last.hash && self.region == last.region && !self.repainted
    }
}

/// A `render_overlay` layer's blurred backdrop, kept while what lies under
/// it and its filter stay the same.
struct OverlayBlur {
    /// Size, filter and a hash of the source pixels.
    key: (usize, usize, backdrop::BeginKey, u64),
    pixels: Vec<[u8; 4]>,
}

/// A backdrop layer: its `Begin` job, its `End` job (or the frame's end)
/// and the `Begin` itself.
#[derive(Clone, Copy, Debug)]
struct Layer {
    begin: usize,
    end: usize,
    op: BackdropOp,
}

/// A job of [`EguiSoftwareRender::draw_jobs_direct`], ready to draw.
struct DirectMesh {
    /// The clip in device pixels.
    clip: egui::Rect,
    mesh: Mesh,
    low_precision: bool,
    /// What its vertices span.
    bounds: egui::Rect,
}

/// The frame's top-level layers in paint order. A `Begin` inside a layer
/// opens no layer of its own: it and its `End` are skipped.
fn backdrop_layers(ops: &[(usize, BackdropOp)], len: usize) -> Vec<Layer> {
    let mut layers = Vec::new();
    let mut open: Option<(usize, BackdropOp)> = None;
    let mut depth = 0usize;
    for &(i, op) in ops {
        match op {
            BackdropOp::Begin { .. } | BackdropOp::Group { .. } if open.is_none() => {
                open = Some((i, op));
            }
            BackdropOp::Begin { .. } | BackdropOp::Group { .. } => depth += 1,
            BackdropOp::End if depth > 0 => depth -= 1,
            BackdropOp::End => {
                if let Some((begin, op)) = open.take() {
                    layers.push(Layer { begin, end: i, op });
                }
            }
            _ => {}
        }
    }
    if let Some((begin, op)) = open {
        layers.push(Layer {
            begin,
            end: len,
            op,
        });
    }
    layers
}

/// The device-pixel columns and rows a layer can touch: its clip box and
/// every mesh it draws (a shadow may spill out of the box), or the whole
/// canvas without a clip.
fn layer_span(
    clip: Option<backdrop::BackdropClip>,
    jobs: &[egui::ClippedPrimitive],
    pixels_per_point: f32,
    width: usize,
    height: usize,
) -> [Range<usize>; 2] {
    let Some(clip) = clip else {
        return [0..width, 0..height];
    };
    mesh_span(clip.min, clip.max, jobs, pixels_per_point, width, height)
}

/// `src` (`width` x `height`) on `span` over transparent.
fn copy_span(
    src: &[[u8; 4]],
    width: usize,
    height: usize,
    [columns, rows]: &[Range<usize>; 2],
) -> Vec<[u8; 4]> {
    let mut out = vec![[0u8; 4]; width * height];
    for y in rows.clone() {
        let row = y * width + columns.start..y * width + columns.end;
        out[row.clone()].copy_from_slice(&src[row]);
    }
    out
}

/// The device-pixel columns and rows of the box `min..max` grown to every
/// mesh of `jobs`.
fn mesh_span(
    mut min: [f32; 2],
    mut max: [f32; 2],
    jobs: &[egui::ClippedPrimitive],
    pixels_per_point: f32,
    width: usize,
    height: usize,
) -> [Range<usize>; 2] {
    for job in jobs {
        let egui::epaint::Primitive::Mesh(mesh) = &job.primitive else {
            continue;
        };
        let mut lo = [f32::MAX; 2];
        let mut hi = [f32::MIN; 2];
        for v in &mesh.vertices {
            lo = [lo[0].min(v.pos.x), lo[1].min(v.pos.y)];
            hi = [hi[0].max(v.pos.x), hi[1].max(v.pos.y)];
        }
        let c = job.clip_rect;
        lo = [lo[0].max(c.min.x), lo[1].max(c.min.y)];
        hi = [hi[0].min(c.max.x), hi[1].min(c.max.y)];
        if lo[0] < hi[0] && lo[1] < hi[1] {
            min = [
                min[0].min(lo[0] * pixels_per_point),
                min[1].min(lo[1] * pixels_per_point),
            ];
            max = [
                max[0].max(hi[0] * pixels_per_point),
                max[1].max(hi[1] * pixels_per_point),
            ];
        }
    }
    let span = |lo: f32, hi: f32, n: usize| {
        let a = (lo.floor().max(0.0) as usize).min(n);
        let b = (hi.ceil().max(0.0) as usize).min(n);
        a..b.max(a)
    };
    [span(min[0], max[0], width), span(min[1], max[1], height)]
}

/// The device-pixel columns and rows a group's meshes touch.
fn group_span(
    jobs: &[egui::ClippedPrimitive],
    pixels_per_point: f32,
    width: usize,
    height: usize,
) -> [Range<usize>; 2] {
    mesh_span(
        [f32::MAX; 2],
        [f32::MIN; 2],
        jobs,
        pixels_per_point,
        width,
        height,
    )
}

/// See [`EguiSoftwareRender::with_backdrop`].
pub type BackdropClassifier =
    alloc::boxed::Box<dyn Fn(&egui::PaintCallback) -> Option<BackdropOp> + Send + Sync>;

/// The backdrop layer of the current frame, and what lets the next one reuse
/// its blur.
#[derive(Default)]
struct Backdrop {
    /// This frame has a layer: `out` holds the frame with it landed.
    active: bool,
    /// The buffer holds a layered frame: the next copy has to be full.
    shown: bool,
    force_full: bool,
    out: Vec<[u8; 4]>,
    blurred: Vec<[u8; 4]>,
    /// Size, filter and root of `blurred`.
    key: Option<(usize, usize, backdrop::BeginKey, Option<usize>)>,
    /// The filter's levels ([`EguiSoftwareRender::compose_filter`]).
    filter: Option<Filtered>,
    /// Index of the last `BackdropOp::Root` in the frame's base jobs, so an
    /// overlay pass (`render_overlay`) can blur only what lies above the root.
    last_root: Option<usize>,
    /// The frame from that root on as it rendered, when a filter or a layer
    /// came after it: the cached primitives alone miss both.
    root_frame: Option<Vec<[u8; 4]>>,
    /// What `out` holds from the last frame (accshift patch: a hovered
    /// glass card copied the whole canvas into `out`, then `out` into the
    /// window, on every frame).
    out_kind: OutKind,
    /// The regions of `out` that differ from what it was copied from (the
    /// canvas, or the whole filter): where the layers landed and the jobs after
    /// them drew, as `[x, y, width, height]`.
    touched: Vec<Region>,
    /// The regions of `out` this frame changed, `None` for all of it.
    damage: Option<Vec<Region>>,
    /// Once the layers are gone, the regions the window buffer takes back
    /// from the canvas besides its dirty tiles.
    restore: Vec<Region>,
    /// The cached primitives under the first layer's box when it was
    /// blurred ([`EguiSoftwareRender::blur_fingerprint`]).
    blur_fingerprint: u64,
    /// The caller needs no `root_pixels` this frame: a single layer skips
    /// the full composite that keeps them.
    skip_root_frame: bool,
    /// `root_frame` was skipped though a layer or a filter changed the
    /// frame: the cached primitives alone would be wrong.
    root_frame_skipped: bool,
}

/// A filter drawn once, at half its strength and at all of it, landed on
/// what lies under the backdrop root. A fade mixes the two and the canvas
/// (accshift patch: it blurred the whole window on every frame).
struct Filtered {
    /// Size, filter bits, root and veil.
    key: (usize, usize, [u32; 3], Option<usize>, u64),
    levels: [Vec<[u8; 4]>; 2],
    /// The same two before they landed, when something lies under the root.
    bare: Option<[Vec<[u8; 4]>; 2]>,
    /// The canvas changed since, under a fade.
    stale: bool,
}

/// What a frame's pixels come from, to tell the same frame drawn again.
#[derive(PartialEq)]
struct FrameKey {
    size: [usize; 2],
    pixels_per_point: u32,
    /// [`job_hash`] of each job, at the scale.
    jobs: Vec<u64>,
    ops: Vec<(usize, BackdropOp)>,
}

/// `[x, y, width, height]` in device pixels.
pub type Region = [usize; 4];

/// What `Backdrop::out` holds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum OutKind {
    /// Nothing worth keeping.
    #[default]
    None,
    /// The canvas with the layers landed ([`EguiSoftwareRender::compose_backdrop`]).
    Layers,
    /// The whole filter with the jobs after it ([`EguiSoftwareRender::compose_filter`]).
    Filter,
    /// The filter fading: every pixel changes from a frame to the next.
    Fade,
}

/// Pixels a drawn mesh may reach past its vertices' box: the rasterizer's
/// rounding, kept generous since a region too small leaves a stale pixel.
const DRAW_MARGIN: usize = 2;

/// The most pixels drawn on one thread. Waking the pool for less takes more
/// processor time than the drawing does.
#[cfg(feature = "rayon")]
const DRAWN_ALONE: usize = 1 << 19;

/// [`DRAWN_ALONE`] for primitives to rasterize: a pixel of theirs takes ten
/// times longer than one to copy or to blend.
#[cfg(feature = "rayon")]
const RASTERIZED_ALONE: usize = 1 << 15;

/// `span` as a region.
fn region([columns, rows]: &[Range<usize>; 2]) -> Region {
    [columns.start, rows.start, columns.len(), rows.len()]
}

/// `span` grown by `margin` pixels on each side, inside `width` x `height`.
fn grown(
    [columns, rows]: [Range<usize>; 2],
    margin: usize,
    width: usize,
    height: usize,
) -> [Range<usize>; 2] {
    if columns.is_empty() || rows.is_empty() {
        return [0..0, 0..0];
    }
    [
        columns.start.saturating_sub(margin)..(columns.end + margin).min(width),
        rows.start.saturating_sub(margin)..(rows.end + margin).min(height),
    ]
}

/// `regions` without the empty ones and the ones another holds.
fn distinct(mut regions: Vec<Region>) -> Vec<Region> {
    regions.retain(|r| r[2] > 0 && r[3] > 0);
    regions.sort_unstable();
    regions.dedup();
    let holds = |a: &Region, b: &Region| {
        a[0] <= b[0] && a[1] <= b[1] && a[0] + a[2] >= b[0] + b[2] && a[1] + a[3] >= b[1] + b[3]
    };
    let kept: Vec<bool> = (0..regions.len())
        .map(|i| {
            !regions
                .iter()
                .enumerate()
                .any(|(j, other)| j != i && holds(other, &regions[i]))
        })
        .collect();
    regions
        .into_iter()
        .zip(kept)
        .filter_map(|(r, keep)| keep.then_some(r))
        .collect()
}

/// The smallest region that holds `regions`, empty without any.
pub fn bounds(regions: impl IntoIterator<Item = Region>) -> Region {
    regions
        .into_iter()
        .filter(|r| r[2] > 0 && r[3] > 0)
        .reduce(|a, b| {
            let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
            let right = (a[0] + a[2]).max(b[0] + b[2]);
            let bottom = (a[1] + a[3]).max(b[1] + b[3]);
            [x, y, right - x, bottom - y]
        })
        .unwrap_or_default()
}

/// Copies `regions` of `src` into `dst`, both `width` pixels wide.
fn copy_regions(dst: &mut [[u8; 4]], src: &[[u8; 4]], width: usize, regions: &[Region]) {
    // The rows from `top` on that `rows` holds.
    let copy = |top: usize, rows: &mut [[u8; 4]]| {
        let end = top + rows.len() / width;
        for &[x, y, w, h] in regions {
            for row in y.max(top)..(y + h).min(end) {
                let from = row * width + x;
                let to = (row - top) * width + x;
                rows[to..to + w].copy_from_slice(&src[from..from + w]);
            }
        }
    };
    #[cfg(feature = "rayon")]
    if regions.iter().map(|[_, _, w, h]| w * h).sum::<usize>() > DRAWN_ALONE {
        use rayon::{
            iter::{IndexedParallelIterator, ParallelIterator},
            slice::ParallelSliceMut,
        };
        let bands = dst.par_chunks_mut(width * TILE_SIZE).enumerate();
        bands.for_each(|(band, rows)| copy(band * TILE_SIZE, rows));
        return;
    }
    copy(0, dst);
}

/// The most threads that draw. Each one more looks for work it seldom finds:
/// on sixteen, a scroll takes twice the processor time for the same frames.
#[cfg(feature = "rayon")]
const MOST_THREADS: usize = 4;

/// Starts the rasterizer's threads, the calling one among them: the one that
/// draws the frames, so that it works too instead of waiting for the others
/// to wake. Call it before the first frame. Local change (accshift).
pub fn start_threads() {
    #[cfg(feature = "rayon")]
    {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        // An error means the pool runs already.
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(cores.min(MOST_THREADS))
            .use_current_thread()
            .build_global();
    }
}

impl EguiSoftwareRender {
    /// How many times a filter was blurred: a cover blurs once, however long
    /// it fades and stays.
    pub fn filter_runs(&self) -> usize {
        self.filter_runs
    }

    /// Bytes the renderer holds between frames: the primitive cache (its
    /// count, its bytes, how many of its buffers reach 1 MiB), the
    /// textures' bytes and the backdrop buffers' bytes.
    pub fn held_bytes(&self) -> [usize; 5] {
        let sizes = self.cached_primitives.values().map(|p| p.buffer.len() * 4);
        let big = sizes.clone().filter(|&b| b >= 1 << 20).count();
        let textures = self.textures.values().map(EguiTexture::bytes).sum();
        let b = &self.backdrop;
        let overlay: usize = self
            .overlay_blurs
            .iter()
            .flatten()
            .map(|o| o.pixels.capacity())
            .sum();
        let filter: usize = b
            .filter
            .iter()
            .flat_map(|f| f.levels.iter().chain(f.bare.iter().flatten()))
            .map(Vec::capacity)
            .sum();
        let root_frame = b.root_frame.as_ref().map_or(0, Vec::capacity);
        let backdrop =
            (b.out.capacity() + b.blurred.capacity() + filter + root_frame + overlay) * 4;
        [
            self.cached_primitives.len(),
            sizes.sum(),
            big,
            textures,
            backdrop,
        ]
    }

    /// # Arguments
    /// * `output_field_order` - egui textures and vertex colors will be swizzled before rendering to match the desired
    ///   output buffer order.
    pub fn new(output_field_order: ColorFieldOrder) -> Self {
        EguiSoftwareRender {
            textures: Default::default(),
            cached_primitives: Default::default(),
            blank_jobs: Default::default(),
            vacated_tiles: Vec::new(),
            prims_drawn: 0,
            tiles_dim: Default::default(),
            dirty_tiles: Default::default(),
            target_size: Default::default(),
            prims_updated_this_frame: Default::default(),
            output_field_order,
            canvas: Default::default(),
            redraw_everything_this_frame: Default::default(),
            convert_tris_to_rects: true,
            allow_raster_opt: true,
            cacheing_enabled: true,
            simd_impl: Default::default(),
            glyph_atlas: None,
            backdrop_classifier: None,
            backdrop: Backdrop::default(),
            overlay_blurs: Vec::new(),
            overlay_blur_runs: 0,
            overlay_jobs: Vec::new(),
            overlay_frame: None,
            last_frame: None,
            blur_runs: 0,
            filter_runs: 0,
            #[cfg(feature = "raster_stats")]
            stats: Default::default(),
        }
    }

    /// Paint callbacks the classifier maps to a [`BackdropOp`] draw
    /// `backdrop-filter: blur()` layers (see [`backdrop`]). Without it, or
    /// with the cache off, callbacks are skipped.
    pub fn with_backdrop(mut self, classifier: BackdropClassifier) -> Self {
        self.backdrop_classifier = Some(classifier);
        self
    }

    /// Glyph coverage goes through `tables[class]`, the class being Skia's
    /// luminance class of the text colour (see [`glyph_coverage`]). Without
    /// it, the font atlas is sampled as egui wrote it.
    pub fn with_glyph_coverage(mut self, tables: glyph_coverage::CoverageTables) -> Self {
        self.glyph_atlas = Some(GlyphAtlas::new(tables));
        self
    }

    /// Gives every luminance class drawn by a glyph this frame its copy of
    /// the atlas, rebuilding the stacked texture when one is added.
    fn ensure_glyph_classes(&mut self, paint_jobs: &[egui::ClippedPrimitive]) {
        let Some(atlas) = &mut self.glyph_atlas else {
            return;
        };
        if atlas.raw.is_empty() {
            return;
        }
        let meshes = paint_jobs.iter().filter_map(|job| match &job.primitive {
            egui::epaint::Primitive::Mesh(mesh) => Some(mesh),
            egui::epaint::Primitive::Callback(_) => None,
        });
        let missing = atlas.missing_classes(meshes);
        if !missing.contains(&true) {
            return;
        }
        for (class, _) in missing.iter().enumerate().filter(|(_, m)| **m) {
            atlas.add_slot(class);
        }
        let [w, h] = atlas.size;
        let rows = h * (1 + atlas.slots.len());
        let texture = EguiTexture::from_coverage(atlas.stacked(), [w, rows], atlas.options);
        self.textures.insert(egui::TextureId::default(), texture);
    }

    /// If true: attempts to optimize by converting suitable triangle pairs into rectangles for faster rendering.
    ///   Things *should* look the same with this set to `true` while rendering faster.
    pub fn with_convert_tris_to_rects(mut self, set: bool) -> Self {
        self.convert_tris_to_rects = set;
        self
    }

    /// If false: Rasterize everything with triangles, always calculate vertex colors, uvs, use bilinear
    ///   everywhere, etc... Things *should* look the same with this set to `true` while rendering faster.
    pub fn with_allow_raster_opt(mut self, set: bool) -> Self {
        self.allow_raster_opt = set;
        self
    }

    /// If true: rasterized ClippedPrimitives are cached and rendered to an intermediate tiled canvas. That canvas is
    /// then rendered over the frame buffer. If false ClippedPrimitives are rendered directly to the frame buffer.
    /// Rendering without caching is much slower and primarily intended for testing.
    pub fn with_caching(mut self, set: bool) -> Self {
        self.cacheing_enabled = set;
        self
    }

    /// Renders the given paint jobs to buffer_ref. Alternatively, when using caching
    /// EguiSoftwareRender::render_to_canvas() and subsequently EguiSoftwareRender::blit_canvas_to_buffer() can be run
    /// separately so that the primary rendering in render_to_canvas() can happen without a lock on the frame buffer.
    ///
    ///
    /// # Arguments
    /// * `paint_jobs` - List of `egui::ClippedPrimitive` from egui to be rendered.
    /// * `textures_delta` - The change in egui textures since last frame
    /// * `pixels_per_point` - The number of physical pixels for each logical point.
    pub fn render(
        &mut self,
        buffer_ref: &mut BufferMutRef,
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
    ) {
        if self.cacheing_enabled {
            self.render_to_canvas(
                buffer_ref.width,
                buffer_ref.height,
                paint_jobs,
                textures_delta,
                pixels_per_point,
            );
            self.blit_canvas_to_buffer(buffer_ref);
        } else {
            self.render_direct(buffer_ref, paint_jobs, textures_delta, pixels_per_point);
        }
    }

    /// Renders the given paint jobs to an intermediate canvas.
    ///
    /// # Arguments
    /// * `width` - The width of the output in pixels. Must match final output buffer dimensions.
    /// * `height` - The height of the output in pixels. Must match final output buffer dimensions.
    /// * `paint_jobs` - List of `egui::ClippedPrimitive` from egui to be rendered.
    /// * `textures_delta` - The change in egui textures since last frame
    /// * `pixels_per_point` - The number of physical pixels for each logical point.
    pub fn render_to_canvas(
        &mut self,
        width: usize,
        height: usize,
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
    ) {
        self.render_frame(
            [width, height],
            paint_jobs,
            textures_delta,
            pixels_per_point,
            None,
        );
    }

    /// `render_to_canvas`, then `copy_canvas_to_buffer`: each band of tiles
    /// lands in `buffer` as soon as it is drawn, still in the processor's
    /// cache. Local change (accshift).
    pub fn render_to_buffer(
        &mut self,
        buffer: &mut BufferMutRef,
        full: bool,
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
    ) -> Vec<Region> {
        let size = [buffer.width, buffer.height];
        let window = (!full).then_some(&mut *buffer.data);
        let landed = self.render_frame(size, paint_jobs, textures_delta, pixels_per_point, window);
        self.copy_frame(buffer, full, landed)
    }

    /// [`Self::render_to_canvas`]. Whether the tiles it recomposited are in
    /// `window` too, which holds the last frame.
    fn render_frame(
        &mut self,
        [width, height]: [usize; 2],
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
        window: Option<&mut [[u8; 4]]>,
    ) -> bool {
        // TODO: need to deal with user textures. Either make the fields of EguiUserTextures pub or need to come up with a replacement.

        #[cfg(feature = "raster_stats")]
        self.stats.clear();

        assert!(width > 0);
        assert!(height > 0);
        assert!(pixels_per_point > 0.0);

        let ops = self.backdrop_ops(paint_jobs);
        let at_scale = u64::from(pixels_per_point.to_bits()).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let outlines: Vec<Option<Outline>> = paint_jobs.iter().map(job_outline).collect();
        let hashes = outlines.iter();
        let hashes = hashes.map(|o| o.map_or(0, |o| o.hash) ^ at_scale);
        let frame = FrameKey {
            size: [width, height],
            pixels_per_point: pixels_per_point.to_bits(),
            jobs: hashes.collect(),
            ops,
        };
        if textures_delta.is_empty()
            && self.last_frame.as_ref() == Some(&frame)
            && (self.backdrop.skip_root_frame || !self.backdrop.root_frame_skipped)
        {
            // The same frame again (a cover waves over a still stage): the
            // canvas holds it.
            for mask in &mut self.dirty_tiles {
                *mask &= !Self::DIRTY_TILE_MASK;
            }
            self.backdrop.damage = Some(Vec::new());
            self.backdrop.restore = Vec::new();
            self.backdrop.force_full = false;
            return false;
        }

        self.redraw_everything_this_frame = self.canvas.resize(width, height);
        // Upstream never resets this, so every frame after the first
        // recomposited its dirty tiles anyway; the reset plus the dirty-tile
        // test below keep that, and say it.
        self.prims_updated_this_frame = 0;

        for prim in self.cached_primitives.values_mut() {
            prim.seen_this_frame = false;
        }

        self.target_size = vec2(width as f32, height as f32);
        self.tiles_dim = [width.div_ceil(TILE_SIZE), height.div_ceil(TILE_SIZE)];

        self.set_textures(textures_delta);
        self.ensure_glyph_classes(paint_jobs);

        // A backdrop layer splits the frame: what comes before it goes
        // through the cache as usual, the layer and what follows are drawn
        // over a copy.
        let ops = &frame.ops;
        let filter = ops
            .iter()
            .find_map(|&(i, op)| matches!(op, BackdropOp::Filter { .. }).then_some((i, op)));
        let layers = if filter.is_none() {
            backdrop_layers(ops, paint_jobs.len())
        } else {
            Vec::new()
        };
        let mark = |wanted: BackdropOp| ops.iter().find(|&&(_, op)| op == wanted).map(|&(i, _)| i);
        let veil = mark(BackdropOp::Veil)
            .zip(mark(BackdropOp::VeilEnd))
            .map(|(start, end)| start..end.max(start));
        let base_end = filter
            .map(|(i, _)| i)
            .or(layers.first().map(|l| l.begin))
            .unwrap_or(paint_jobs.len());
        let paint_jobs_all = paint_jobs;
        let paint_jobs = &paint_jobs_all[..base_end];

        // Pixels written over do not move: a primitive is drawn again.
        let repainted: Vec<egui::TextureId> = textures_delta
            .set
            .keys()
            .copied()
            .filter(|id| *id != egui::TextureId::default())
            .collect();
        self.render_prims_to_cache(
            paint_jobs,
            &frame.jobs,
            &outlines,
            veil.as_ref(),
            pixels_per_point,
            &repainted,
        );

        self.update_dirty_tiles();
        self.clear_unused_cached_prims();

        let mut reinit_canvas = self.redraw_everything_this_frame;

        if self.prims_updated_this_frame > 0
            || self
                .dirty_tiles
                .iter()
                .any(|mask| mask & Self::DIRTY_TILE_MASK != 0)
        {
            // Only the dirty tiles are recomposited.
            reinit_canvas = true;
        }

        // Under a filter or a layer the window shows another frame.
        let window = window.filter(|_| reinit_canvas && filter.is_none() && layers.is_empty());
        let landed = window.is_some();
        if reinit_canvas {
            self.update_canvas_from_cached(window);
        }

        self.backdrop.last_root = ops
            .iter()
            .filter(|&&(i, op)| i < base_end && op == BackdropOp::Root)
            .map(|&(i, _)| i)
            .next_back();
        self.backdrop.root_frame = None;
        self.backdrop.root_frame_skipped = false;
        let was_shown = self.backdrop.shown;
        let was_kind = self.backdrop.out_kind;
        self.backdrop.active = false;
        if let Some((
            f,
            BackdropOp::Filter {
                sigma,
                saturate,
                scale,
                amount,
            },
        )) = filter
        {
            let root = ops
                .iter()
                .filter(|&&(i, op)| i < f && op == BackdropOp::Root)
                .map(|&(i, _)| i)
                .next_back();
            self.compose_filter(
                paint_jobs_all,
                f,
                root,
                veil,
                [sigma, saturate, scale],
                amount,
                pixels_per_point,
                reinit_canvas,
            );
            self.backdrop.active = true;
        } else if let Some(first) = layers.first() {
            // The next filter blurs the page it finds, not the last one's.
            self.backdrop.filter = None;
            let root = ops
                .iter()
                .filter(|&&(i, op)| i < first.begin && op == BackdropOp::Root)
                .map(|&(i, _)| i)
                .next_back();
            self.compose_backdrop(
                paint_jobs_all,
                &layers,
                veil.unwrap_or_default(),
                root,
                pixels_per_point,
                reinit_canvas,
            );
            self.backdrop.active = true;
        }
        // The layers left: the window buffer gets back the canvas where they
        // were. A filter changed every pixel.
        let gone = was_shown && !self.backdrop.active;
        self.backdrop.restore = if gone && was_kind == OutKind::Layers {
            core::mem::take(&mut self.backdrop.touched)
        } else {
            Vec::new()
        };
        self.backdrop.force_full = gone && was_kind != OutKind::Layers;
        self.backdrop.shown = self.backdrop.active;
        if !self.backdrop.active {
            // Three frames' worth of pixels that only a layer or a filter
            // reads: the next one rebuilds them.
            self.backdrop.out = Vec::new();
            self.backdrop.blurred = Vec::new();
            self.backdrop.key = None;
            self.backdrop.filter = None;
            self.backdrop.out_kind = OutKind::None;
            self.backdrop.touched = Vec::new();
            self.backdrop.damage = None;
        }
        self.last_frame = Some(frame);

        self.free_textures(textures_delta);
        landed
    }

    /// The backdrop operations among `jobs`, with their index.
    fn backdrop_ops(&self, jobs: &[egui::ClippedPrimitive]) -> Vec<(usize, BackdropOp)> {
        let Some(classify) = &self.backdrop_classifier else {
            return Vec::new();
        };
        jobs.iter()
            .enumerate()
            .filter_map(|(i, job)| match &job.primitive {
                egui::epaint::Primitive::Callback(cb) => classify(cb).map(|op| (i, op)),
                egui::epaint::Primitive::Mesh(_) => None,
            })
            .collect()
    }

    /// The pixels painted after the frame's `BackdropOp::Root`, if one was
    /// present, as they rendered: filter and layers included (used by an
    /// unscaled overlay pass so a stand-in desktop stays sharp under the
    /// overlay's backdrop blur, which must see the shell the stage showed).
    /// None after a frame drawn with [`Self::keep_root_frame`] off and a
    /// layer or a filter.
    pub fn root_pixels(&self) -> Option<Vec<[u8; 4]>> {
        if self.backdrop.root_frame_skipped {
            return None;
        }
        match &self.backdrop.root_frame {
            Some(frame) => Some(frame.clone()),
            None => self.backdrop.last_root.map(|r| self.composite_after(r)),
        }
    }

    /// Whether the next frames keep what [`Self::root_pixels`] returns
    /// (on by default). Off, a frame with a single layer composites only
    /// the pixels that changed.
    pub fn keep_root_frame(&mut self, keep: bool) {
        self.backdrop.skip_root_frame = !keep;
    }

    /// Drops what the overlay passes kept, once no overlay shows.
    pub fn forget_overlay(&mut self) {
        self.overlay_blurs = Vec::new();
        self.overlay_jobs = Vec::new();
        self.overlay_frame = None;
    }

    /// Where the overlay pass `paint_jobs` differs from the last one asked
    /// about: the box around every job that came, went or changed (accshift
    /// patch: the letters of a cover's wave redrew the whole window).
    pub fn overlay_changes(
        &mut self,
        width: usize,
        height: usize,
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
    ) -> Region {
        // A new texture comes with a new job, and the font atlas only gains
        // glyphs until it starts over.
        let repainted = |id: egui::TextureId| {
            let grows = id == egui::TextureId::default();
            textures_delta.set.iter().any(|(set, deltas)| {
                let rewrites = !grows || deltas.iter().any(|d| d.pos.is_none());
                *set == id && rewrites && self.textures.contains_key(&id)
            })
        };
        let jobs: Vec<OverlayJob> = paint_jobs
            .iter()
            .map(|job| {
                let span = group_span(core::slice::from_ref(job), pixels_per_point, width, height);
                OverlayJob {
                    hash: job_hash(job),
                    region: region(&grown(span, DRAW_MARGIN, width, height)),
                    repainted: match &job.primitive {
                        egui::epaint::Primitive::Mesh(mesh) => repainted(mesh.texture_id),
                        egui::epaint::Primitive::Callback(_) => false,
                    },
                }
            })
            .collect();
        // A layer reads and covers more than its jobs.
        let layered = !self.backdrop_ops(paint_jobs).is_empty();
        let frame = (!layered).then_some((pixels_per_point.to_bits(), [width, height]));
        let last_frame = core::mem::replace(&mut self.overlay_frame, frame);
        let last = core::mem::replace(&mut self.overlay_jobs, jobs);
        let jobs = &self.overlay_jobs;
        if jobs.is_empty() && last.is_empty() {
            return [0; 4];
        }
        if layered || last_frame != frame {
            return [0, 0, width, height];
        }
        let head = last
            .iter()
            .zip(jobs)
            .take_while(|(old, new)| new.same(old))
            .count();
        let tail = last[head..]
            .iter()
            .rev()
            .zip(jobs[head..].iter().rev())
            .take_while(|(old, new)| new.same(old))
            .count();
        let (old, new) = (
            &last[head..last.len() - tail],
            &jobs[head..jobs.len() - tail],
        );
        if old.len() == new.len() {
            // The same jobs, some of them moved.
            let moved = old.iter().zip(new).filter(|(old, new)| !new.same(old));
            bounds(moved.flat_map(|(old, new)| [old.region, new.region]))
        } else {
            bounds(old.iter().chain(new).map(|job| job.region))
        }
    }

    /// Composites an overlay pass (`paint_jobs` at `pixels_per_point`) directly
    /// over `base` (`width` x `height` premultiplied pixels), honouring
    /// `BackdropOp::Begin`/`Group`/`End` layers (with `backdrop_root` as the
    /// blur source when present so anything below `Mark::Root` stays sharp).
    /// Only `area` is drawn, all of it with a layer: `base` holds the rest
    /// from the last pass ([`Self::overlay_changes`]).
    #[allow(clippy::too_many_arguments)]
    pub fn render_overlay(
        &mut self,
        base: &mut [[u8; 4]],
        backdrop_root: Option<&[[u8; 4]]>,
        width: usize,
        height: usize,
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
        area: Region,
    ) {
        assert!(width > 0);
        assert!(height > 0);
        assert!(pixels_per_point > 0.0);
        assert_eq!(base.len(), width * height);
        self.target_size = vec2(width as f32, height as f32);
        self.set_textures(textures_delta);
        self.ensure_glyph_classes(paint_jobs);

        let ops = self.backdrop_ops(paint_jobs);
        let layers = backdrop_layers(&ops, paint_jobs.len());
        // A layer's blur is kept while its backdrop and filter stay: a
        // still overlay (the tour's welcome) blurs once, not every frame.
        self.overlay_blurs.resize_with(layers.len(), || None);
        if layers.is_empty() {
            self.draw_jobs_in(
                &mut BufferMutRef::new(base, width, height),
                paint_jobs,
                pixels_per_point,
                area,
            );
        } else {
            let mut under = backdrop_root.map(|r| r.to_vec());
            let mut at = 0;
            for (n, layer) in layers.iter().enumerate() {
                let before = &paint_jobs[at..layer.begin];
                self.draw_jobs_direct(
                    &mut BufferMutRef::new(base, width, height),
                    before,
                    pixels_per_point,
                );
                if let Some(u) = under.as_mut() {
                    self.draw_jobs_direct(
                        &mut BufferMutRef::new(u, width, height),
                        before,
                        pixels_per_point,
                    );
                }
                let jobs = paint_jobs.get(layer.begin + 1..layer.end).unwrap_or(&[]);
                let (mut pixels, opacity, span) = match layer.op {
                    BackdropOp::Group { opacity } => (
                        vec![[0u8; 4]; width * height],
                        opacity,
                        group_span(jobs, pixels_per_point, width, height),
                    ),
                    BackdropOp::Begin {
                        sigma,
                        opacity,
                        saturate,
                        clip,
                    } => {
                        let source = under.as_deref().unwrap_or(&*base);
                        let key = (
                            width,
                            height,
                            backdrop::begin_key(sigma, saturate, clip),
                            pixels_hash(source),
                        );
                        let pixels = match &self.overlay_blurs[n] {
                            Some(kept) if kept.key == key => kept.pixels.clone(),
                            _ => {
                                self.overlay_blur_runs += 1;
                                let pixels = backdrop::backdrop_of(
                                    source, width, height, clip, sigma, saturate,
                                );
                                self.overlay_blurs[n] = Some(OverlayBlur {
                                    key,
                                    pixels: pixels.clone(),
                                });
                                pixels
                            }
                        };
                        (
                            pixels,
                            opacity,
                            layer_span(clip, jobs, pixels_per_point, width, height),
                        )
                    }
                    _ => {
                        at = (layer.end + 1).min(paint_jobs.len());
                        continue;
                    }
                };
                self.draw_jobs_layered(&mut pixels, width, height, jobs, pixels_per_point);
                backdrop::land_span(base, &pixels, opacity, width, span.clone());
                if let Some(u) = under.as_mut().filter(|_| n + 1 < layers.len()) {
                    backdrop::land_span(u, &pixels, opacity, width, span);
                }
                at = (layer.end + 1).min(paint_jobs.len());
            }
            let after = &paint_jobs[at..];
            self.draw_jobs_direct(
                &mut BufferMutRef::new(base, width, height),
                after,
                pixels_per_point,
            );
        }
        self.free_textures(textures_delta);
    }

    /// The layers of the frame, in paint order. Each starts as its backdrop
    /// (the backdrop root's pixels so far: cached primitives after `root`,
    /// or the whole canvas) blurred, takes its own jobs, and lands on the
    /// frame; the jobs up to the next layer draw on top. The first layer's
    /// blur is kept for the next frame while the primitives under its box
    /// stay; a later one's backdrop holds the layers before it, so it is
    /// blurred again each frame.
    ///
    /// `out` keeps the last frame: only the canvas's dirty tiles and the
    /// regions the layers touched, this frame or the last, are copied from
    /// the canvas and drawn again (`damage`). The jobs in `veil` are left
    /// out.
    fn compose_backdrop(
        &mut self,
        paint_jobs: &[egui::ClippedPrimitive],
        layers: &[Layer],
        veil: Range<usize>,
        root: Option<usize>,
        pixels_per_point: f32,
        canvas_changed: bool,
    ) {
        let (width, height) = (self.canvas.width, self.canvas.height);
        // Every pixel the layers and the jobs after them write to.
        let mut touched = Vec::with_capacity(layers.len() * 2);
        for (n, layer) in layers.iter().enumerate() {
            let jobs = paint_jobs.get(layer.begin + 1..layer.end).unwrap_or(&[]);
            let span = match layer.op {
                BackdropOp::Group { .. } => group_span(jobs, pixels_per_point, width, height),
                BackdropOp::Begin { clip, .. } => {
                    layer_span(clip, jobs, pixels_per_point, width, height)
                }
                _ => continue,
            };
            let next = layers.get(n + 1).map_or(paint_jobs.len(), |l| l.begin);
            let after = paint_jobs.get(layer.end + 1..next).unwrap_or(&[]);
            let drawn = group_span(after, pixels_per_point, width, height);
            touched.push(region(&span));
            touched.push(region(&grown(drawn, DRAW_MARGIN, width, height)));
        }
        let touched = distinct(touched);

        let mut out = core::mem::take(&mut self.backdrop.out);
        let size_kept = out.len() == width * height && !self.redraw_everything_this_frame;
        let damage = if size_kept && self.backdrop.out_kind == OutKind::Layers {
            // Last frame's `out` is the canvas outside its touched regions.
            let mut regions = self.dirty_regions();
            regions.extend_from_slice(&self.backdrop.touched);
            regions.extend_from_slice(&touched);
            let regions = distinct(regions);
            copy_regions(&mut out, &self.canvas.data, width, &regions);
            Some(regions)
        } else {
            out.clear();
            out.extend_from_slice(&self.canvas.data);
            // The window buffer holds the last canvas when no layer showed.
            (!self.backdrop.shown && !self.redraw_everything_this_frame).then(|| {
                let mut regions = self.dirty_regions();
                regions.extend_from_slice(&touched);
                distinct(regions)
            })
        };
        // A later layer's backdrop, and the root's frame for an overlay:
        // the root's pixels with what came since landed on them. The frame
        // itself serves when there is no root.
        let keep_under = layers.len() > 1 || !self.backdrop.skip_root_frame;
        let mut under = root.filter(|_| keep_under).map(|r| self.composite_after(r));
        for (n, layer) in layers.iter().enumerate() {
            let jobs = paint_jobs.get(layer.begin + 1..layer.end).unwrap_or(&[]);
            let (pixels, opacity, span) = match layer.op {
                BackdropOp::Group { opacity } => {
                    let mut pixels = vec![[0u8; 4]; width * height];
                    self.draw_jobs_layered(&mut pixels, width, height, jobs, pixels_per_point);
                    let span = group_span(jobs, pixels_per_point, width, height);
                    (pixels, opacity, span)
                }
                BackdropOp::Begin {
                    sigma,
                    opacity,
                    saturate,
                    clip,
                } => {
                    let span = layer_span(clip, jobs, pixels_per_point, width, height);
                    let mut pixels = if n == 0 {
                        let key = (
                            width,
                            height,
                            backdrop::begin_key(sigma, saturate, clip),
                            root,
                        );
                        let fingerprint = self.blur_fingerprint(root, clip);
                        if self.backdrop.key != Some(key)
                            || self.backdrop.blur_fingerprint != fingerprint
                            || self.dirty_under(clip, canvas_changed)
                        {
                            // A clipped backdrop reads its box only: the
                            // root's tiles there are enough.
                            let source: Cow<[[u8; 4]]> = match root {
                                Some(r) => Cow::Owned(self.composite_after_in(r, clip)),
                                None => Cow::Borrowed(&self.canvas.data),
                            };
                            self.backdrop.blurred = backdrop::backdrop_of(
                                &source, width, height, clip, sigma, saturate,
                            );
                            self.backdrop.key = Some(key);
                            self.backdrop.blur_fingerprint = fingerprint;
                            self.blur_runs += 1;
                        }
                        // Only the span lands: the rest of a fresh buffer
                        // stays untouched zero pages.
                        copy_span(&self.backdrop.blurred, width, height, &span)
                    } else {
                        let source = under.as_deref().unwrap_or(&out[..]);
                        backdrop::backdrop_of(source, width, height, clip, sigma, saturate)
                    };
                    self.draw_jobs_layered(&mut pixels, width, height, jobs, pixels_per_point);
                    (pixels, opacity, span)
                }
                _ => continue,
            };
            backdrop::land_span(&mut out, &pixels, opacity, width, span.clone());
            if let Some(under) = under.as_mut() {
                backdrop::land_span(under, &pixels, opacity, width, span);
            }
            let from = layer.end + 1;
            let next = layers.get(n + 1).map_or(paint_jobs.len(), |l| l.begin);
            let to = next.max(from);
            let unveiled = [
                from..veil.start.clamp(from, to),
                veil.end.clamp(from, to)..to,
            ];
            for part in unveiled {
                let jobs = paint_jobs.get(part).unwrap_or(&[]);
                for onto in [under.as_mut(), Some(&mut out)].into_iter().flatten() {
                    let onto = &mut BufferMutRef::new(onto, width, height);
                    self.draw_jobs_direct(onto, jobs, pixels_per_point);
                }
            }
        }
        self.backdrop.out = out;
        self.backdrop.out_kind = OutKind::Layers;
        self.backdrop.touched = touched;
        self.backdrop.damage = damage;
        self.backdrop.root_frame_skipped = root.is_some() && under.is_none();
        self.backdrop.root_frame = under;
    }

    /// The canvas tiles the last `render_to_canvas` recomposited, one
    /// region per run of them in a tile row.
    fn dirty_regions(&self) -> Vec<Region> {
        let (width, height) = (self.canvas.width, self.canvas.height);
        let [tiles_x, tiles_y] = self.tiles_dim;
        let dirty = |tx: usize, ty: usize| {
            self.dirty_tiles
                .get(tx + ty * tiles_x)
                .is_some_and(|mask| mask & Self::DIRTY_TILE_MASK != 0)
        };
        let mut regions = Vec::new();
        for ty in 0..tiles_y {
            let mut tx = 0;
            while tx < tiles_x {
                if !dirty(tx, ty) {
                    tx += 1;
                    continue;
                }
                let run_start = tx;
                while tx < tiles_x && dirty(tx, ty) {
                    tx += 1;
                }
                let x0 = run_start * TILE_SIZE;
                let x1 = (tx * TILE_SIZE).min(width);
                let y0 = ty * TILE_SIZE;
                let y1 = (y0 + TILE_SIZE).min(height);
                regions.push([x0, y0, x1 - x0, y1 - y0]);
            }
        }
        regions
    }

    /// The tiles `clip` reads ([`Self::composite_after_in`]), all of them
    /// without a clip.
    fn clip_tiles(&self, clip: Option<backdrop::BackdropClip>) -> [Range<usize>; 2] {
        let Some(clip) = clip else {
            return [0..self.tiles_dim[0], 0..self.tiles_dim[1]];
        };
        let tiles = |lo: f32, hi: f32, n: usize| {
            let lo = (lo.floor().max(0.0) as usize / TILE_SIZE).min(n);
            let hi = (hi.ceil().max(0.0) as usize).div_ceil(TILE_SIZE).min(n);
            lo..hi
        };
        [
            tiles(clip.min[0], clip.max[0], self.tiles_dim[0]),
            tiles(clip.min[1], clip.max[1], self.tiles_dim[1]),
        ]
    }

    /// Whether this frame recomposited a tile the backdrop under `clip`
    /// reads.
    fn dirty_under(&self, clip: Option<backdrop::BackdropClip>, canvas_changed: bool) -> bool {
        if clip.is_none() {
            return canvas_changed;
        }
        let [columns, rows] = self.clip_tiles(clip);
        rows.into_iter().any(|ty| {
            columns.clone().any(|tx| {
                self.dirty_tiles
                    .get(tx + ty * self.tiles_dim[0])
                    .is_some_and(|mask| mask & Self::DIRTY_TILE_MASK != 0)
            })
        })
    }

    /// The cached primitives after `root` on the tiles `clip` reads, in
    /// paint order, as one number: a primitive crossing the root, one that
    /// came or went, or two that swapped, without leaving a dirty tile,
    /// changes it.
    fn blur_fingerprint(&self, root: Option<usize>, clip: Option<backdrop::BackdropClip>) -> u64 {
        let [columns, rows] = self.clip_tiles(clip);
        let mut under: Vec<(usize, u64)> = self
            .cached_primitives
            .values()
            .filter(|prim| {
                !root.is_some_and(|r| prim.z_order <= r)
                    && prim.occupied_tiles.iter().any(|&[tx, ty]| {
                        columns.contains(&(tx as usize)) && rows.contains(&(ty as usize))
                    })
            })
            .map(|prim| (prim.z_order, prim.fingerprint()))
            .collect();
        under.sort_unstable();
        // The order matters, the paint indices themselves do not: a
        // primitive added elsewhere shifts them all.
        under
            .iter()
            .fold(0xCBF2_9CE4_8422_2325u64, |acc, &(_, hash)| {
                (acc ^ hash).wrapping_mul(0x0000_0100_0000_01B3)
            })
            ^ (under.len() as u64).rotate_left(48)
    }

    /// Draws `jobs` on `buffer`, a layer nested in them as its own: it
    /// starts as its backdrop in `buffer`, takes its jobs (layers nested in
    /// it included) and lands at its opacity, like the frame's top-level
    /// layers (a faded button in a glass dialog).
    fn draw_jobs_layered(
        &mut self,
        buffer: &mut [[u8; 4]],
        width: usize,
        height: usize,
        jobs: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
    ) {
        let ops = self.backdrop_ops(jobs);
        let mut at = 0;
        for layer in backdrop_layers(&ops, jobs.len()) {
            self.draw_jobs_direct(
                &mut BufferMutRef::new(buffer, width, height),
                &jobs[at..layer.begin],
                pixels_per_point,
            );
            at = (layer.end + 1).min(jobs.len());
            let inner = &jobs[layer.begin + 1..layer.end.min(jobs.len())];
            let (mut pixels, opacity, span) = match layer.op {
                BackdropOp::Group { opacity } => (
                    vec![[0u8; 4]; width * height],
                    opacity,
                    group_span(inner, pixels_per_point, width, height),
                ),
                BackdropOp::Begin {
                    sigma,
                    opacity,
                    saturate,
                    clip,
                } => (
                    backdrop::backdrop_of(buffer, width, height, clip, sigma, saturate),
                    opacity,
                    layer_span(clip, inner, pixels_per_point, width, height),
                ),
                _ => continue,
            };
            self.draw_jobs_layered(&mut pixels, width, height, inner, pixels_per_point);
            backdrop::land_span(buffer, &pixels, opacity, width, span);
        }
        self.draw_jobs_direct(
            &mut BufferMutRef::new(buffer, width, height),
            &jobs[at..],
            pixels_per_point,
        );
    }

    /// The filter of `paint_jobs[f]` on the element from `root` on, landed
    /// on what came before `root`, then the jobs after `f` drawn on top.
    ///
    /// The filter is drawn once, when it comes: a fade mixes its levels with
    /// the canvas, and what changes under one waits for its end. While the
    /// whole filter stays, `out` keeps the last frame and only the regions
    /// the jobs after `f` drew, this frame or the last, are drawn again.
    #[allow(clippy::too_many_arguments)]
    fn compose_filter(
        &mut self,
        paint_jobs: &[egui::ClippedPrimitive],
        f: usize,
        root: Option<usize>,
        veil: Option<Range<usize>>,
        [sigma, saturate, scale]: [f32; 3],
        amount: f32,
        pixels_per_point: f32,
        canvas_changed: bool,
    ) {
        let (width, height) = (self.canvas.width, self.canvas.height);
        let bits = [sigma.to_bits(), saturate.to_bits(), scale.to_bits()];
        let veil = veil.filter(|v| v.end <= f);
        let veil_jobs = veil.clone().map_or(&[][..], |v| &paint_jobs[v]);
        let key = (width, height, bits, root, jobs_hash(veil_jobs));
        let whole = amount >= 1.0;
        let kept = self.backdrop.filter.take().filter(|k| {
            let stale = k.stale || canvas_changed;
            k.key == key && !(whole && stale)
        });
        let refilter = kept.is_none();
        let filtered = match kept {
            Some(mut kept) => {
                kept.stale |= canvas_changed;
                kept
            }
            None => {
                self.filter_runs += 1;
                let veil = veil.map(|v| (v, veil_jobs));
                let halves = [sigma, saturate, scale];
                let (levels, bare) = self.filter_levels(root, veil, halves, pixels_per_point);
                Filtered {
                    key,
                    levels,
                    bare,
                    stale: false,
                }
            }
        };
        let after = paint_jobs.get(f + 1..).unwrap_or(&[]);
        let drawn = group_span(after, pixels_per_point, width, height);
        let touched = distinct(vec![region(&grown(drawn, DRAW_MARGIN, width, height))]);
        let mut out = core::mem::take(&mut self.backdrop.out);
        let mut damage = None;
        if !whole {
            backdrop::fade(&mut out, &self.canvas.data, &filtered.levels, amount);
        } else if !refilter
            && self.backdrop.out_kind == OutKind::Filter
            && out.len() == width * height
        {
            let mut regions = self.backdrop.touched.clone();
            regions.extend_from_slice(&touched);
            let regions = distinct(regions);
            copy_regions(&mut out, &filtered.levels[1], width, &regions);
            damage = Some(regions);
        } else {
            out.clear();
            out.extend_from_slice(&filtered.levels[1]);
        }
        self.draw_jobs_direct(
            &mut BufferMutRef::new(&mut out, width, height),
            after,
            pixels_per_point,
        );
        self.backdrop.out = out;
        self.backdrop.out_kind = if whole {
            OutKind::Filter
        } else {
            OutKind::Fade
        };
        self.backdrop.touched = touched;
        self.backdrop.damage = damage;
        if let Some(root) = root.filter(|_| !self.backdrop.skip_root_frame) {
            let levels = filtered.bare.as_ref().unwrap_or(&filtered.levels);
            let mut frame = if whole {
                levels[1].clone()
            } else {
                let mut frame = Vec::new();
                backdrop::fade(&mut frame, &self.composite_after(root), levels, amount);
                frame
            };
            self.draw_jobs_direct(
                &mut BufferMutRef::new(&mut frame, width, height),
                after,
                pixels_per_point,
            );
            self.backdrop.root_frame = Some(frame);
        }
        self.backdrop.root_frame_skipped = root.is_some() && self.backdrop.skip_root_frame;
        self.backdrop.filter = Some(filtered);
    }

    /// The levels of a filter ([`Filtered`]) on the canvas from `root` on,
    /// `veil` drawn in it at its place in the paint order.
    #[allow(clippy::type_complexity)]
    fn filter_levels(
        &mut self,
        root: Option<usize>,
        veil: Option<(Range<usize>, &[egui::ClippedPrimitive])>,
        [sigma, saturate, scale]: [f32; 3],
        pixels_per_point: f32,
    ) -> ([Vec<[u8; 4]>; 2], Option<[Vec<[u8; 4]>; 2]>) {
        let (width, height) = (self.canvas.width, self.canvas.height);
        let above = |z: usize| root.is_none_or(|r| z > r);
        let prims = || self.cached_primitives.values().map(|p| p.z_order);
        let under = prims().any(|z| !above(z));
        // What draws over the veil: a dialog, a toast.
        let over = veil
            .as_ref()
            .is_some_and(|(at, _)| prims().any(|z| z >= at.end));
        let element = under.then(|| self.composite_where(above));
        let veiled = veil.map(|(at, jobs)| {
            let mut pixels = if over {
                self.composite_where(|z| above(z) && z < at.start)
            } else {
                element.as_ref().unwrap_or(&self.canvas.data).clone()
            };
            self.draw_jobs_direct(
                &mut BufferMutRef::new(&mut pixels, width, height),
                jobs,
                pixels_per_point,
            );
            if over {
                backdrop::land(&mut pixels, &self.composite_where(|z| z >= at.end), 1.0);
            }
            pixels
        });
        let element = element.as_ref().unwrap_or(&self.canvas.data);
        let levels = backdrop::filter_halves(
            element,
            veiled.as_deref().unwrap_or(element),
            [width, height],
            sigma,
            saturate,
            scale,
        );
        if !under {
            return (levels, None);
        }
        let below = self.composite_where(|z| !above(z));
        let landed = levels.each_ref().map(|level| {
            let mut pixels = below.clone();
            backdrop::land(&mut pixels, level, 1.0);
            pixels
        });
        (landed, Some(levels))
    }

    /// The cached primitives painted after `after`, over transparent.
    fn composite_after(&self, after: usize) -> Vec<[u8; 4]> {
        self.composite_where(|z| z > after)
    }

    /// [`Self::composite_after`] on the tiles under `clip` only, transparent
    /// elsewhere (accshift patch: the full-frame composite ran on every
    /// frame of a scroll under a hovered card's frosted panel).
    fn composite_after_in(
        &self,
        after: usize,
        clip: Option<backdrop::BackdropClip>,
    ) -> Vec<[u8; 4]> {
        let Some(clip) = clip else {
            return self.composite_after(after);
        };
        let mut sorted: Vec<&CachedPrimitive> = self
            .cached_primitives
            .values()
            .filter(|p| p.z_order > after)
            .collect();
        sorted.sort_unstable_by_key(|p| p.z_order);
        let (width, height) = (self.canvas.width, self.canvas.height);
        let mut data = vec![[0u8; 4]; width * height];
        let [columns, rows] = self.clip_tiles(Some(clip));
        composite(
            self.simd_impl,
            &sorted,
            &mut data,
            width,
            0,
            columns.start * TILE_SIZE..(columns.end * TILE_SIZE).min(width),
            rows.start * TILE_SIZE..(rows.end * TILE_SIZE).min(height),
        );
        data
    }

    /// The cached primitives whose paint order passes `keep`, over
    /// transparent.
    fn composite_where(&self, keep: impl Fn(usize) -> bool) -> Vec<[u8; 4]> {
        let mut sorted: Vec<&CachedPrimitive> = self
            .cached_primitives
            .values()
            .filter(|p| keep(p.z_order))
            .collect();
        sorted.sort_unstable_by_key(|p| p.z_order);
        let (width, height) = (self.canvas.width, self.canvas.height);
        let mut data = vec![[0u8; 4]; width * height];
        composite(
            self.simd_impl,
            &sorted,
            &mut data,
            width,
            0,
            0..width,
            0..height,
        );
        data
    }

    /// Draw canvas alpha over given buffer.
    /// Only run after EguiSoftwareRender::render_to_canvas(), or use EguiSoftwareRender::render() to run both.
    /// Only writes tile regions that contain pixels that are not fully transparent.
    pub fn blit_canvas_to_buffer(&mut self, buffer: &mut BufferMutRef) {
        #[cfg(feature = "raster_stats")]
        let start = std::time::Instant::now();

        if self.backdrop.active {
            assert_eq!(buffer.data.len(), self.backdrop.out.len());
            let out = &self.backdrop.out;
            dispatch_simd_impl!(self.simd_impl, |simd_impl| {
                simd_impl.egui_blend_u8_slice(out, buffer.data)
            });
            return;
        }

        // Simple tile-less version
        // buffer.data.iter_mut().zip(self.canvas.iter()).for_each(|(pixel, src)| {
        //     *pixel = egui_blend_u8(*src, *pixel);
        // });

        if self.canvas.data.is_empty() {
            #[cfg(feature = "log")]
            log::error!(
                "Canvas not initialized, call EguiSoftwareRender::blit_canvas_to_buffer() only after EguiSoftwareRender::render_to_canvas()"
            );
            return;
        }

        let width = self.canvas.width;
        let height = self.canvas.height;
        assert_eq!(self.canvas.data.len(), width * height);
        assert_eq!(buffer.data.len(), width * height);

        let tiles_x = self.tiles_dim[0];

        #[cfg(feature = "rayon")]
        {
            use rayon::{
                iter::{IndexedParallelIterator, ParallelIterator},
                slice::ParallelSliceMut,
            };
            // blit rows of tiles in parallel

            let width = buffer.width;
            let px_per_row_of_tiles = width * TILE_SIZE;

            buffer
                .data
                .par_chunks_mut(px_per_row_of_tiles)
                .enumerate()
                .for_each(|(tile_row, tile_height_row)| {
                    let height = tile_height_row.len() / width; // Might be less than TILE_SIZE
                    let buffer_tile_row = &mut BufferMutRef::new(tile_height_row, width, height);

                    for (tile_idx, &mask) in self.dirty_tiles.iter().enumerate() {
                        if mask & Self::OCCUPIED_TILE_MASK == 0 {
                            continue;
                        }

                        let tile_y = tile_idx / tiles_x;
                        if tile_y != tile_row {
                            continue;
                        }

                        let tile_x = tile_idx % tiles_x;

                        let x_start = tile_x * TILE_SIZE;
                        let y_start = 0;
                        let x_end = (x_start + TILE_SIZE).min(width);
                        let y_end = TILE_SIZE.min(height);

                        let canvas_row_offset = tile_row * TILE_SIZE;

                        dispatch_simd_impl!(self.simd_impl, |simd_impl| self.blit_tile(
                            simd_impl,
                            buffer_tile_row,
                            x_start,
                            y_start,
                            x_end,
                            y_end,
                            canvas_row_offset,
                        ));
                    }
                });
        }
        #[cfg(not(feature = "rayon"))]
        {
            for (tile_idx, &mask) in self.dirty_tiles.iter().enumerate() {
                if mask & Self::OCCUPIED_TILE_MASK == 0 {
                    continue;
                }

                let tile_x = tile_idx % tiles_x;
                let tile_y = tile_idx / tiles_x;

                let x_start = tile_x * TILE_SIZE;
                let y_start = tile_y * TILE_SIZE;
                let x_end = (x_start + TILE_SIZE).min(width);
                let y_end = (y_start + TILE_SIZE).min(height);

                dispatch_simd_impl!(self.simd_impl, |simd_impl| self
                    .blit_tile(simd_impl, buffer, x_start, y_start, x_end, y_end, 0));
            }
        }

        #[cfg(feature = "raster_stats")]
        {
            self.stats.blit_canvas_to_buffer = start.elapsed().as_secs_f32();
        }
    }

    /// Copies the canvas into `buffer`, which must still hold the previous
    /// frame unless `full` is set: only the tiles recomposited by the last
    /// `render_to_canvas` are written. Returns the written regions as
    /// `[x, y, width, height]`, one per run of adjacent dirty tiles in a tile
    /// row, for a damage-aware present.
    ///
    /// Added for the accshift spike. Unlike `blit_canvas_to_buffer` this
    /// overwrites instead of blending, so the buffer needs no clear: the
    /// canvas already holds the final premultiplied pixels over transparent.
    /// Under a backdrop layer or filter the regions are the ones its frame
    /// changed, and after one the regions it covered come back too.
    pub fn copy_canvas_to_buffer(&self, buffer: &mut BufferMutRef, full: bool) -> Vec<[usize; 4]> {
        self.copy_frame(buffer, full, false)
    }

    /// [`Self::copy_canvas_to_buffer`], the dirty tiles `landed` already or
    /// not.
    fn copy_frame(&self, buffer: &mut BufferMutRef, full: bool, landed: bool) -> Vec<Region> {
        let width = self.canvas.width;
        let height = self.canvas.height;
        assert_eq!(buffer.data.len(), width * height);
        assert_eq!(self.canvas.data.len(), width * height);
        if self.backdrop.active {
            return match &self.backdrop.damage {
                Some(regions) if !full => {
                    copy_regions(buffer.data, &self.backdrop.out, width, regions);
                    regions.clone()
                }
                _ => {
                    let whole = [0, 0, width, height];
                    copy_regions(buffer.data, &self.backdrop.out, width, &[whole]);
                    vec![whole]
                }
            };
        }
        if full || self.backdrop.force_full {
            let whole = [0, 0, width, height];
            copy_regions(buffer.data, &self.canvas.data, width, &[whole]);
            return vec![whole];
        }
        let mut regions = self.dirty_regions();
        let restore = &self.backdrop.restore;
        if landed {
            copy_regions(buffer.data, &self.canvas.data, width, restore);
        }
        if !restore.is_empty() {
            regions.extend_from_slice(restore);
            regions = distinct(regions);
        }
        if !landed {
            copy_regions(buffer.data, &self.canvas.data, width, &regions);
        }
        regions
    }

    /// Copies `area` of the last frame drawn into `buffer`.
    pub fn copy_frame_to_buffer(&self, buffer: &mut BufferMutRef, area: Region) {
        let frame = if self.backdrop.active {
            &self.backdrop.out
        } else {
            &self.canvas.data
        };
        assert_eq!(buffer.data.len(), frame.len());
        copy_regions(buffer.data, frame, buffer.width, &[area]);
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_tile(
        &self,
        simd_impl: impl SelectedImpl,
        buffer: &mut BufferMutRef,
        x_start: usize,
        y_start: usize,
        x_end: usize,
        y_end: usize,
        canvas_row_offset: usize,
    ) {
        for y in y_start..y_end {
            let src_row = self.canvas.get_span(x_start, x_end, y + canvas_row_offset);
            let dst_row = &mut buffer.get_mut_span(x_start, x_end, y);
            simd_impl.egui_blend_u8_slice(src_row, dst_row);
        }
    }

    /// Render directly into buffer without cache. This is much slower and mainly intended for testing.
    fn render_direct(
        &mut self,
        direct_draw_buffer: &mut BufferMutRef,
        paint_jobs: &[egui::ClippedPrimitive],
        textures_delta: &egui::TexturesDelta,
        pixels_per_point: f32,
    ) {
        #[cfg(feature = "raster_stats")]
        self.stats.clear();

        self.set_textures(textures_delta);
        self.ensure_glyph_classes(paint_jobs);

        self.target_size = vec2(
            direct_draw_buffer.width as f32,
            direct_draw_buffer.height as f32,
        );

        #[cfg(feature = "raster_stats")]
        let start = std::time::Instant::now();

        self.draw_jobs_direct(direct_draw_buffer, paint_jobs, pixels_per_point);

        #[cfg(feature = "raster_stats")]
        {
            self.stats.render_direct = start.elapsed().as_secs_f32();
        }
        self.free_textures(textures_delta);
    }

    /// Draws `paint_jobs` straight into `direct_draw_buffer`, callbacks
    /// skipped. With rayon, bands of rows draw in parallel, each taking every
    /// job in order cut to its rows: what lands on a pixel is what one pass
    /// would draw (accshift patch: a frame under a backdrop layer drew
    /// everything after the layer on one thread, 3 to 5 ms).
    fn draw_jobs_direct(
        &mut self,
        direct_draw_buffer: &mut BufferMutRef,
        paint_jobs: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
    ) {
        let whole = [0, 0, direct_draw_buffer.width, direct_draw_buffer.height];
        self.draw_jobs_in(direct_draw_buffer, paint_jobs, pixels_per_point, whole);
    }

    /// [`Self::draw_jobs_direct`] on the pixels of `area` alone. A small one
    /// is drawn here: waking the pool for it costs more than it saves.
    fn draw_jobs_in(
        &mut self,
        direct_draw_buffer: &mut BufferMutRef,
        paint_jobs: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
        area: Region,
    ) {
        let [x, top, w, h] = area;
        if w == 0 || h == 0 {
            return;
        }
        let mesh = |job| self.direct_mesh(job, pixels_per_point);
        let meshes: Vec<DirectMesh> = paint_jobs.iter().filter_map(mesh).collect();
        if meshes.is_empty() {
            return;
        }
        #[cfg(feature = "rayon")]
        let alone = {
            let area = egui::Rect::from_min_size(
                Pos2::new(x as f32, top as f32),
                vec2(w as f32, h as f32),
            );
            let drawn = |m: &DirectMesh| {
                let part = m.bounds.intersect(m.clip).intersect(area);
                part.width().max(0.0) * part.height().max(0.0)
            };
            meshes.iter().map(drawn).sum::<f32>() <= DRAWN_ALONE as f32
        };
        let (simd_impl, textures) = (self.simd_impl, &self.textures);
        let (opt, rects) = (self.allow_raster_opt, self.convert_tris_to_rects);
        #[cfg_attr(
            not(all(feature = "raster_stats", not(feature = "rayon"))),
            allow(unused_mut)
        )]
        let mut draw = |buffer: &mut BufferMutRef, m: &DirectMesh, clip: &egui::Rect, dy: f32| {
            if m.low_precision {
                draw_egui_mesh::<2>(
                    simd_impl,
                    textures,
                    buffer,
                    clip,
                    &m.mesh,
                    vec2(0.0, dy),
                    opt,
                    rects,
                    #[cfg(all(feature = "raster_stats", not(feature = "rayon")))]
                    &mut self.stats,
                );
            } else {
                draw_egui_mesh::<8>(
                    simd_impl,
                    textures,
                    buffer,
                    clip,
                    &m.mesh,
                    vec2(0.0, dy),
                    opt,
                    rects,
                    #[cfg(all(feature = "raster_stats", not(feature = "rayon")))]
                    &mut self.stats,
                );
            }
        };
        // The rows from `y0` on that `data` holds, cut to the area. Integer
        // offsets: every vertex moves exactly, the clip keeps its rounding
        // (start truncated, end ceiled) in the band's rows.
        let width = direct_draw_buffer.width;
        let (x0, x1) = (x as f32, (x + w) as f32);
        #[cfg_attr(
            not(all(feature = "raster_stats", not(feature = "rayon"))),
            allow(unused_mut)
        )]
        let mut draw_band = |y0: usize, data: &mut [[u8; 4]]| {
            let height = data.len() / width;
            let (y0, y1) = (y0 as f32, (y0 + height) as f32);
            let mut buffer = BufferMutRef::new(data, width, height);
            for m in &meshes {
                if m.clip.max.y <= y0
                    || m.clip.min.y >= y1
                    || m.bounds.max.y < y0 - 1.0
                    || m.bounds.min.y > y1 + 1.0
                    || m.clip.max.x <= x0
                    || m.clip.min.x >= x1
                {
                    continue;
                }
                let clip = egui::Rect::from_min_max(
                    Pos2::new(m.clip.min.x.max(x0), m.clip.min.y.max(y0) - y0),
                    Pos2::new(m.clip.max.x.min(x1), m.clip.max.y.min(y1) - y0),
                );
                draw(&mut buffer, m, &clip, -y0);
            }
        };
        let rows = &mut direct_draw_buffer.data[top * width..(top + h) * width];
        #[cfg(feature = "rayon")]
        if !alone {
            use rayon::{
                iter::{IndexedParallelIterator, ParallelIterator},
                slice::ParallelSliceMut,
            };
            let band = h.div_ceil(rayon::current_num_threads() * 2).max(16);
            rows.par_chunks_mut(width * band)
                .enumerate()
                .for_each(|(i, data)| draw_band(top + i * band, data));
            return;
        }
        draw_band(top, rows);
    }

    /// One job as [`draw_jobs_direct`] draws it: its mesh in device pixels,
    /// None for a callback, an empty mesh or a runaway one.
    fn direct_mesh(
        &self,
        job: &egui::ClippedPrimitive,
        pixels_per_point: f32,
    ) -> Option<DirectMesh> {
        let egui::ClippedPrimitive {
            clip_rect,
            primitive,
        } = job;
        let egui::epaint::Primitive::Mesh(input_mesh) = primitive else {
            #[cfg(feature = "log")]
            log::error!("egui::epaint::Primitive::Callback(PaintCallback) not supported");
            return None;
        };
        if input_mesh.vertices.is_empty() || input_mesh.indices.is_empty() {
            return None;
        }
        let clip = egui::Rect {
            min: clip_rect.min * pixels_per_point,
            max: clip_rect.max * pixels_per_point,
        };
        let mut mesh_min = egui::Vec2::splat(f32::MAX);
        let mut mesh_max = egui::Vec2::splat(-f32::MAX);
        let mesh = self.prepare_px_mesh(pixels_per_point, input_mesh, &mut mesh_min, &mut mesh_max);
        let mesh_size = mesh_max - mesh_min;
        if mesh_size.x > 8192.0 || mesh_size.y > 8192.0 {
            // TODO it occasionally tries to make giant buffers in the first couple frames initially for some reason.
            return None;
        }
        Some(DirectMesh {
            clip,
            mesh,
            low_precision: mesh_size.x > 4096.0 || mesh_size.y > 4096.0,
            bounds: egui::Rect::from_min_max(mesh_min.to_pos2(), mesh_max.to_pos2()),
        })
    }

    fn prepare_px_mesh(
        &self,
        pixels_per_point: f32,
        mesh: &egui::Mesh,
        mesh_min: &mut Vec2,
        mesh_max: &mut Vec2,
    ) -> Mesh {
        let mut px_mesh = mesh.clone();
        let glyph_atlas = self
            .glyph_atlas
            .as_ref()
            .filter(|_| mesh.texture_id == egui::TextureId::default());

        for v in px_mesh.vertices.iter_mut() {
            v.pos *= pixels_per_point;
            if let Some(atlas) = glyph_atlas {
                v.uv = atlas.remap_uv(v.uv, v.color);
            }

            match self.output_field_order {
                ColorFieldOrder::Rgba => (), // egui uses rgba
                ColorFieldOrder::Bgra => {
                    let d = swizzle_rgba_bgra(v.color.to_array());
                    v.color = Color32::from_rgba_premultiplied(d[0], d[1], d[2], d[3]);
                }
            }

            *mesh_min = mesh_min.min(v.pos.to_vec2());
            *mesh_max = mesh_max.max(v.pos.to_vec2());
        }

        // Make all the tris face forward (ccw) to simplify rasterization.
        // TODO perf: could store the area so it's not recomputed later.
        for i in (0..px_mesh.indices.len()).step_by(3) {
            let i0 = px_mesh.indices[i] as usize;
            let i1 = px_mesh.indices[i + 1] as usize;
            let i2 = px_mesh.indices[i + 2] as usize;
            let v0 = px_mesh.vertices[i0];
            let v1 = px_mesh.vertices[i1];
            let v2 = px_mesh.vertices[i2];
            let area = egui_orient2df(&v0.pos, &v1.pos, &v2.pos);
            if area < 0.0 {
                px_mesh.indices.swap(i + 1, i + 2);
            }
        }
        px_mesh
    }

    /// Draws the jobs the cache does not hold yet, those of the `veil`
    /// aside: they belong to the filter alone. `hashes` holds
    /// [`FrameKey::jobs`], `outlines` what they come from. One the last frame
    /// drew elsewhere moves with its pixels, unless its texture is in
    /// `repainted`.
    #[allow(clippy::too_many_arguments)]
    fn render_prims_to_cache(
        &mut self,
        paint_jobs: &[egui::ClippedPrimitive],
        hashes: &[u64],
        outlines: &[Option<Outline>],
        veil: Option<&Range<usize>>,
        pixels_per_point: f32,
        repainted: &[egui::TextureId],
    ) {
        #[cfg(feature = "raster_stats")]
        let start = std::time::Instant::now();

        /// A job to rasterize.
        struct ToDraw {
            job: usize,
            outline: Outline,
            window: PxRect,
            shown: PxRect,
        }

        self.vacated_tiles.clear();
        let mut blank = HashSet::default();
        let mut missing: Vec<usize> = Vec::new();
        for (i, hash) in hashes.iter().enumerate().take(paint_jobs.len()) {
            if veil.is_some_and(|v| v.contains(&i)) {
                continue;
            }
            if let Some(prim) = self.cached_primitives.get_mut(hash) {
                prim.seen_this_frame = true;
                prim.changed_this_frame = false;
                prim.z_order = i;
            } else if self.blank_jobs.contains(hash) {
                blank.insert(*hash);
            } else {
                missing.push(i);
            }
        }

        // What the last frame drew and this one has not found, by its looks.
        let mut left: HashMap<u64, Vec<u64>> = HashMap::default();
        if !missing.is_empty() {
            for (hash, prim) in &self.cached_primitives {
                if !prim.seen_this_frame {
                    left.entry(prim.key).or_default().push(*hash);
                }
            }
        }
        let mut to_draw: Vec<ToDraw> = Vec::new();
        for i in missing {
            let egui::ClippedPrimitive {
                clip_rect,
                primitive,
            } = &paint_jobs[i];
            // A callback draws nothing here.
            let (egui::epaint::Primitive::Mesh(mesh), Some(outline)) = (primitive, outlines[i])
            else {
                blank.insert(hashes[i]);
                continue;
            };
            let shown = outline.shown(clip_rect, pixels_per_point);
            let Some(shown) = shown.filter(|_| !mesh.indices.is_empty()) else {
                blank.insert(hashes[i]);
                continue;
            };
            let mut moving = false;
            let mut found = None;
            if !repainted.contains(&mesh.texture_id)
                && let Some(alike) = left.get_mut(&outline.key)
            {
                for n in 0..alike.len() {
                    let prim = &self.cached_primitives[&alike[n]];
                    let Some(shift) = prim.shift_to(mesh, pixels_per_point) else {
                        continue;
                    };
                    moving = true;
                    if prim.holds(&shown, shift) {
                        found = Some((alike.swap_remove(n), shift));
                        break;
                    }
                }
            }
            if let Some((hash, shift)) = found
                && let Some(mut prim) = self.cached_primitives.remove(&hash)
            {
                let from = prim.occupied_tiles.clone();
                prim.changed_this_frame = prim.place(shown, shift, self.tiles_dim);
                if prim.changed_this_frame {
                    self.vacated_tiles.extend(from);
                    self.prims_updated_this_frame += 1;
                }
                prim.seen_this_frame = true;
                prim.z_order = i;
                self.cached_primitives.insert(hashes[i], prim);
                continue;
            }
            let window = outline.window(shown, pixels_per_point, moving);
            if window.size().iter().any(|n| *n > 8192) {
                // TODO it occasionally tries to make giant buffers in the first couple frames initially for some reason.
                blank.insert(hashes[i]);
                continue;
            }
            to_draw.push(ToDraw {
                job: i,
                outline,
                window,
                shown,
            });
        }

        #[cfg_attr(
            not(all(feature = "raster_stats", not(feature = "rayon"))),
            allow(unused_mut)
        )]
        let mut draw = |todo: &ToDraw| {
            let egui::epaint::Primitive::Mesh(mesh) = &paint_jobs[todo.job].primitive else {
                unreachable!("only meshes are drawn");
            };
            let ToDraw { window, shown, .. } = *todo;
            let mut prim = CachedPrimitive::new(
                mesh,
                &todo.outline,
                pixels_per_point,
                window,
                shown,
                todo.job,
            );
            let mut bounds = [egui::Vec2::splat(f32::MAX), egui::Vec2::splat(-f32::MAX)];
            let [min, max] = &mut bounds;
            let px_mesh = self.prepare_px_mesh(pixels_per_point, mesh, min, max);
            let [width, height] = window.size();
            let mut buffer = BufferMutRef::new(&mut prim.buffer, width, height);
            let clip = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(width as f32, height as f32));
            let offset = -vec2(window.min[0] as f32, window.min[1] as f32);
            if width > FINE || height > FINE {
                // Seems to not be an issue in direct draw? Seems like a bug.
                draw_egui_mesh::<2>(
                    self.simd_impl,
                    &self.textures,
                    &mut buffer,
                    &clip,
                    &px_mesh,
                    offset,
                    self.allow_raster_opt,
                    self.convert_tris_to_rects,
                    #[cfg(all(feature = "raster_stats", not(feature = "rayon")))]
                    &mut self.stats,
                );
            } else {
                draw_egui_mesh::<8>(
                    self.simd_impl,
                    &self.textures,
                    &mut buffer,
                    &clip,
                    &px_mesh,
                    offset,
                    self.allow_raster_opt,
                    self.convert_tris_to_rects,
                    #[cfg(all(feature = "raster_stats", not(feature = "rayon")))]
                    &mut self.stats,
                );
            }
            prim.finish(self.tiles_dim);
            prim
        };
        #[cfg(not(feature = "rayon"))]
        let drawn: Vec<CachedPrimitive> = to_draw.iter().map(draw).collect();
        #[cfg(feature = "rayon")]
        let drawn: Vec<CachedPrimitive> = {
            use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
            let area = to_draw.iter().map(|todo| todo.window.area());
            if to_draw.len() < 2 || area.sum::<usize>() <= RASTERIZED_ALONE {
                to_draw.iter().map(draw).collect()
            } else {
                to_draw.par_iter().map(draw).collect()
            }
        };
        self.prims_updated_this_frame += drawn.len();
        self.prims_drawn += drawn.len();
        for (todo, prim) in to_draw.iter().zip(drawn) {
            self.cached_primitives.insert(hashes[todo.job], prim);
        }
        self.blank_jobs = blank;

        #[cfg(feature = "raster_stats")]
        {
            self.stats.render_prims_to_cache = start.elapsed().as_secs_f32();
        }
    }

    /// Recomposites the dirty tiles of the canvas, and copies them to
    /// `window`.
    fn update_canvas_from_cached(&mut self, window: Option<&mut [[u8; 4]]>) {
        let simd_impl = self.simd_impl;
        #[cfg(feature = "raster_stats")]
        let start = std::time::Instant::now();

        let mut sorted = self.cached_primitives.values().collect::<Vec<_>>();
        sorted.sort_unstable_by_key(|prim| prim.z_order);

        let width = self.canvas.width;
        let row_of_tiles = width * TILE_SIZE;
        type Pixels<'a> = &'a mut [[u8; 4]];
        let mut lands = window
            .into_iter()
            .flat_map(|window| window.chunks_mut(row_of_tiles));
        let bands: Vec<(usize, Pixels, Option<Pixels>)> = self
            .canvas
            .data
            .chunks_mut(row_of_tiles)
            .enumerate()
            .map(|(row, pixels)| (row, pixels, lands.next()))
            .collect();
        // One row of tiles, by runs of dirty ones.
        let draw = |(row, pixels, mut land): (usize, Pixels, Option<Pixels>)| {
            let tiles = &self.dirty_tiles[row * self.tiles_dim[0]..][..self.tiles_dim[0]];
            let top = row * TILE_SIZE;
            let rows = top..top + pixels.len() / width;
            let mut x = 0;
            for run in tiles.chunk_by(|a, b| (a ^ b) & Self::DIRTY_TILE_MASK == 0) {
                let columns = x * TILE_SIZE..((x + run.len()) * TILE_SIZE).min(width);
                x += run.len();
                if run[0] & Self::DIRTY_TILE_MASK != 0 {
                    let (xs, ys) = (columns.clone(), rows.clone());
                    composite(simd_impl, &sorted, pixels, width, top, xs, ys);
                    if let Some(land) = &mut land {
                        let lines = land.chunks_mut(width).zip(pixels.chunks(width));
                        for (to, from) in lines {
                            to[columns.clone()].copy_from_slice(&from[columns.clone()]);
                        }
                    }
                }
            }
        };
        #[cfg(feature = "rayon")]
        {
            use rayon::iter::{IntoParallelIterator, ParallelIterator};
            let dirty = |mask: &&u8| **mask & Self::DIRTY_TILE_MASK != 0;
            let dirty = self.dirty_tiles.iter().filter(dirty).count();
            if dirty * TILE_SIZE * TILE_SIZE <= DRAWN_ALONE {
                bands.into_iter().for_each(draw);
            } else {
                bands.into_par_iter().for_each(draw);
            }
        }
        #[cfg(not(feature = "rayon"))]
        bands.into_iter().for_each(draw);
        #[cfg(feature = "raster_stats")]
        {
            self.stats.update_canvas_from_cached = start.elapsed().as_secs_f32();
        }
    }

    fn clear_unused_cached_prims(&mut self) {
        self.cached_primitives
            .retain(|_hash, prim| prim.seen_this_frame);
    }

    const DIRTY_TILE_MASK: u8 = 0b00000001;
    const OCCUPIED_TILE_MASK: u8 = 0b000000010;
    fn update_dirty_tiles(&mut self) {
        #[cfg(feature = "raster_stats")]
        let start = std::time::Instant::now();
        self.dirty_tiles
            .resize(self.tiles_dim[0] * self.tiles_dim[1], 0);
        self.dirty_tiles.fill(0);
        let wide = self.tiles_dim[0];
        let at = |tile: &[u16; 2]| tile[0] as usize + tile[1] as usize * wide;
        if self.redraw_everything_this_frame {
            // Another canvas, with other tiles.
            self.dirty_tiles.fill(Self::DIRTY_TILE_MASK);
            for prim in self.cached_primitives.values_mut() {
                if prim.seen_this_frame {
                    prim.occupy(self.tiles_dim);
                } else {
                    prim.occupied_tiles.clear();
                }
            }
        } else {
            for tile in &self.vacated_tiles {
                self.dirty_tiles[at(tile)] |= Self::DIRTY_TILE_MASK;
            }
        }
        for prim in self.cached_primitives.values() {
            for tile in &prim.occupied_tiles {
                let mask = &mut self.dirty_tiles[at(tile)];
                if !prim.seen_this_frame || prim.changed_this_frame {
                    *mask |= Self::DIRTY_TILE_MASK;
                }
                *mask |= Self::OCCUPIED_TILE_MASK;
            }
        }
        #[cfg(feature = "raster_stats")]
        {
            self.stats.update_dirty_tiles = start.elapsed().as_secs_f32();
        }
    }

    fn set_textures(&mut self, textures_delta: &egui::TexturesDelta) {
        #[cfg(feature = "raster_stats")]
        let start = std::time::Instant::now();
        // egui 0.36 queues several deltas per texture, applied in order.
        for (id, delta) in textures_delta
            .set
            .iter()
            .flat_map(|(id, deltas)| deltas.iter().map(move |delta| (id, delta)))
        {
            if delta.options.magnification != delta.options.minification {
                // Would need helper lanes to impl?
                #[cfg(feature = "log")]
                log::warn!(
                    "TextureOptions magnification and minification not matching is unsupported."
                );
            }
            let pixels = match &delta.image {
                egui::ImageData::Color(image) => {
                    assert_eq!(image.width() * image.height(), image.pixels.len());
                    Cow::Borrowed(&image.pixels)
                }
            };
            let size = delta.image.size();
            if *id == egui::TextureId::default()
                && let Some(atlas) = &mut self.glyph_atlas
            {
                // Premultiplied white: the channel order changes nothing.
                let texel = |i: usize| GlyphAtlas::coverage_of(pixels[i].to_array());
                match delta.pos {
                    Some(pos) if atlas.size[0] > 0 => {
                        if let Some(texture) = self.textures.get_mut(id) {
                            atlas.write_region(&mut texture.coverage, pos, size, texel);
                        }
                    }
                    _ => {
                        atlas.raw = (0..size[0] * size[1]).map(texel).collect();
                        atlas.size = size;
                        atlas.options = delta.options;
                        let rows = size[1] * (1 + atlas.slots.len());
                        let texture = EguiTexture::from_coverage(
                            atlas.stacked(),
                            [size[0], rows],
                            delta.options,
                        );
                        self.textures.insert(*id, texture);
                    }
                }
                continue;
            }
            if let Some(pos) = delta.pos {
                if let Some(texture) = self.textures.get_mut(id) {
                    for y in 0..size[1] {
                        for x in 0..size[0] {
                            let src_pos = x + y * size[0];
                            let dest_pos = (x + pos[0]) + (y + pos[1]) * texture.width;
                            texture.data[dest_pos] = match self.output_field_order {
                                ColorFieldOrder::Rgba => pixels[src_pos].to_array(),
                                ColorFieldOrder::Bgra => {
                                    swizzle_rgba_bgra(pixels[src_pos].to_array())
                                }
                            };
                        }
                    }
                }
            } else {
                let new_texture =
                    EguiTexture::new(self.output_field_order, delta.options, size, &pixels);

                self.textures.insert(*id, new_texture);
            }
        }
        #[cfg(feature = "raster_stats")]
        {
            self.stats.set_textures = start.elapsed().as_secs_f32();
        }
    }

    fn free_textures(&mut self, textures_delta: &egui::TexturesDelta) {
        for free in &textures_delta.free {
            self.textures.remove(free);
        }
    }
}

#[derive(Default)]
struct Canvas {
    data: Vec<[u8; 4]>,
    width: usize,
    height: usize,
    width_extent: usize,
    height_extent: usize,
}

impl Canvas {
    /// returns true if wasn't already the given size
    fn resize(&mut self, width: usize, height: usize) -> bool {
        if width != self.width || height != self.height {
            self.data.resize(width * height, [0; 4]);
            self.width = width;
            self.height = height;
            self.width_extent = width - 1;
            self.height_extent = height - 1;
            true
        } else {
            false
        }
    }

    #[inline(always)]
    pub fn get_range(&self, start: usize, end: usize, y: usize) -> Range<usize> {
        let row_start = y * self.width;
        let start = row_start + start;
        let end = row_start + end;
        start..end
    }

    #[inline(always)]
    pub fn get_span(&self, start: usize, end: usize, y: usize) -> &[[u8; 4]] {
        let range = self.get_range(start, end, y);
        &self.data[range]
    }
}

/// A mutable reference to a slice of image buffer data and corresponding image extents.
#[derive(Debug)]
pub struct BufferMutRef<'a> {
    pub data: &'a mut [[u8; 4]],
    pub width: usize,
    pub height: usize,
    pub width_extent: usize,
    pub height_extent: usize,
}

impl<'a> BufferMutRef<'a> {
    pub fn new(data: &'a mut [[u8; 4]], width: usize, height: usize) -> Self {
        assert!(width > 0);
        assert!(height > 0);
        BufferMutRef {
            data,
            width,
            height,
            width_extent: width - 1,
            height_extent: height - 1,
        }
    }

    #[inline(always)]
    pub fn get_range(&self, start: usize, end: usize, y: usize) -> Range<usize> {
        let row_start = y * self.width;
        let start = row_start + start;
        let end = row_start + end;
        start..end
    }

    #[inline(always)]
    pub fn get_mut_span(&mut self, start: usize, end: usize, y: usize) -> &mut [[u8; 4]] {
        let range = self.get_range(start, end, y);
        &mut self.data[range]
    }

    #[inline(always)]
    pub fn get_mut_clamped(&mut self, x: usize, y: usize) -> &mut [u8; 4] {
        let x = x.min(self.width_extent);
        let y = y.min(self.height_extent);
        &mut self.data[x + y * self.width]
    }

    #[inline(always)]
    pub fn get_mut(&mut self, x: usize, y: usize) -> &mut [u8; 4] {
        &mut self.data[x + y * self.width]
    }
}

/// A reference to a slice of image buffer data and corresponding image extents.
#[derive(Debug)]
pub struct BufferRef<'a> {
    pub data: &'a [[u8; 4]],
    pub width: usize,
    pub height: usize,
    pub width_extent: usize,
    pub height_extent: usize,
}

impl<'a> BufferRef<'a> {
    #[inline(always)]
    pub fn get_ref_clamped(&self, x: usize, y: usize) -> &[u8; 4] {
        let x = x.min(self.width_extent);
        let y = y.min(self.height_extent);
        &self.data[x + y * self.width]
    }

    #[inline(always)]
    pub fn get_ref(&self, x: usize, y: usize) -> &[u8; 4] {
        &self.data[x + y * self.width]
    }
}

#[cfg(test)]
mod layer_tests {
    use super::*;

    fn begin(opacity: f32) -> BackdropOp {
        BackdropOp::Begin {
            sigma: 0.0,
            opacity,
            saturate: 1.0,
            clip: None,
        }
    }

    #[test]
    fn layers_pair_each_begin_with_its_end() {
        let ops = [
            (0, BackdropOp::Root),
            (2, begin(0.6)),
            (4, BackdropOp::End),
            (6, begin(1.0)),
            (9, BackdropOp::End),
        ];
        let layers = backdrop_layers(&ops, 12);
        let spans: Vec<_> = layers.iter().map(|l| (l.begin, l.end)).collect();
        assert_eq!(spans, [(2, 4), (6, 9)]);
    }

    #[test]
    fn a_nested_begin_opens_no_layer_and_an_open_one_runs_to_the_end() {
        let ops = [
            (1, begin(1.0)),
            (2, begin(0.5)),
            (3, BackdropOp::End),
            (5, BackdropOp::End),
            (7, begin(1.0)),
        ];
        let layers = backdrop_layers(&ops, 10);
        let spans: Vec<_> = layers.iter().map(|l| (l.begin, l.end)).collect();
        assert_eq!(spans, [(1, 5), (7, 10)]);
    }

    #[test]
    fn a_group_opens_a_layer_like_a_begin() {
        let ops = [
            (1, BackdropOp::Group { opacity: 0.4 }),
            (2, begin(0.5)),
            (3, BackdropOp::End),
            (4, BackdropOp::End),
            (6, BackdropOp::Group { opacity: 0.85 }),
            (8, BackdropOp::End),
        ];
        let layers = backdrop_layers(&ops, 10);
        let spans: Vec<_> = layers.iter().map(|l| (l.begin, l.end)).collect();
        assert_eq!(spans, [(1, 4), (6, 8)]);
    }

    #[test]
    fn an_empty_group_spans_nothing() {
        let [columns, rows] = group_span(&[], 1.5, 40, 30);
        assert!(columns.is_empty() && rows.is_empty());
    }

    #[test]
    fn a_clipped_layer_spans_its_box_and_what_spills_out() {
        let clip = backdrop::BackdropClip {
            min: [10.2, 4.0],
            max: [20.0, 8.5],
            radius: 2.0,
        };
        assert_eq!(layer_span(Some(clip), &[], 2.0, 100, 50), [10..20, 4..9]);
        let mut mesh = Mesh::default();
        mesh.colored_vertex(egui::pos2(3.0, 1.0), Color32::WHITE);
        mesh.colored_vertex(egui::pos2(12.0, 30.0), Color32::WHITE);
        let job = egui::ClippedPrimitive {
            clip_rect: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(40.0, 20.0)),
            primitive: egui::epaint::Primitive::Mesh(mesh),
        };
        assert_eq!(layer_span(Some(clip), &[job], 2.0, 100, 50), [6..24, 2..40]);
        assert_eq!(layer_span(None, &[], 2.0, 100, 50), [0..100, 0..50]);
    }

    #[test]
    fn render_overlay_composites_over_buffer_and_backdrop_layers() {
        let mut render =
            EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(alloc::boxed::Box::new(
                |cb: &egui::PaintCallback| cb.callback.downcast_ref::<BackdropOp>().copied(),
            ));
        let (w, h) = (16, 16);
        let mut buf = vec![[20u8, 40, 60, 255]; w * h];
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(
            egui::Rect::from_min_max(egui::pos2(4.0, 4.0), egui::pos2(12.0, 12.0)),
            Color32::from_rgba_unmultiplied(200, 100, 50, 255),
        );
        let rect_job = egui::ClippedPrimitive {
            clip_rect: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(16.0, 16.0)),
            primitive: egui::epaint::Primitive::Mesh(mesh),
        };
        let mut tex_delta = egui::TexturesDelta::default();
        tex_delta.set.insert(
            egui::TextureId::Managed(0),
            [egui::epaint::ImageDelta::full(
                egui::ImageData::Color(alloc::sync::Arc::new(egui::ColorImage::filled(
                    [1, 1],
                    Color32::WHITE,
                ))),
                egui::TextureOptions::NEAREST,
            )]
            .into_iter()
            .collect(),
        );
        render.render_overlay(
            &mut buf,
            None,
            w,
            h,
            core::slice::from_ref(&rect_job),
            &tex_delta,
            1.0,
            [0, 0, w, h],
        );
        tex_delta.clear();
        // Outside overlay stays untouched; inside takes overlay color.
        assert_eq!(buf[0], [20, 40, 60, 255]);
        assert_eq!(buf[8 * w + 8], [200, 100, 50, 255]);

        // With BackdropOp::Begin/End at half opacity over a fresh buffer.
        let mut buf2 = vec![[20u8, 40, 60, 255]; w * h];
        let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(16.0, 16.0));
        let cb = |op: BackdropOp| egui::ClippedPrimitive {
            clip_rect: full,
            primitive: egui::epaint::Primitive::Callback(egui::PaintCallback {
                rect: full,
                callback: alloc::sync::Arc::new(op),
            }),
        };
        let jobs = [cb(begin(0.5)), rect_job, cb(BackdropOp::End)];
        render.render_overlay(&mut buf2, None, w, h, &jobs, &tex_delta, 1.0, [0, 0, w, h]);
        assert_eq!(buf2[0], [20, 40, 60, 255]);
        // Half opacity blends [200, 100, 50] over [20, 40, 60] -> ~[110, 70, 55].
        let center = buf2[8 * w + 8];
        assert!((center[0] as i32 - 110).abs() <= 2, "got {center:?}");
        assert!((center[1] as i32 - 70).abs() <= 2, "got {center:?}");
        assert!((center[2] as i32 - 55).abs() <= 2, "got {center:?}");
    }

    #[test]
    fn root_pixels_hold_the_stage_as_it_rendered() {
        let mut render =
            EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(alloc::boxed::Box::new(
                |cb: &egui::PaintCallback| cb.callback.downcast_ref::<BackdropOp>().copied(),
            ));
        let (w, h) = (16, 16);
        let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(16.0, 16.0));
        let cb = |op: BackdropOp| egui::ClippedPrimitive {
            clip_rect: full,
            primitive: egui::epaint::Primitive::Callback(egui::PaintCallback {
                rect: full,
                callback: alloc::sync::Arc::new(op),
            }),
        };
        let red = || {
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(full, Color32::from_rgb(200, 0, 0));
            egui::ClippedPrimitive {
                clip_rect: full,
                primitive: egui::epaint::Primitive::Mesh(mesh),
            }
        };
        let mut tex_delta = egui::TexturesDelta::default();
        tex_delta.set.insert(
            egui::TextureId::Managed(0),
            [egui::epaint::ImageDelta::full(
                egui::ImageData::Color(alloc::sync::Arc::new(egui::ColorImage::filled(
                    [1, 1],
                    Color32::WHITE,
                ))),
                egui::TextureOptions::NEAREST,
            )]
            .into_iter()
            .collect(),
        );
        // The obscured shell's filter grays what lies above the root.
        let gray = BackdropOp::Filter {
            sigma: 0.0,
            saturate: 0.0,
            scale: 1.0,
            amount: 1.0,
        };
        render.render_to_canvas(
            w,
            h,
            &[cb(BackdropOp::Root), red(), cb(gray)],
            &tex_delta,
            1.0,
        );
        tex_delta.clear();
        let p = render.root_pixels().unwrap()[8 * w + 8];
        let spread = p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap();
        assert!(spread <= 2, "an overlay blurs the shell filtered: {p:?}");
        // A group above the root lands at its opacity.
        let jobs = [
            cb(BackdropOp::Root),
            cb(BackdropOp::Group { opacity: 0.5 }),
            red(),
            cb(BackdropOp::End),
        ];
        render.render_to_canvas(w, h, &jobs, &tex_delta, 1.0);
        let p = render.root_pixels().unwrap()[8 * w + 8];
        assert!((126..=129).contains(&p[3]), "and its layers landed: {p:?}");
    }

    #[test]
    fn render_overlay_reuses_the_blur_while_its_backdrop_stays() {
        let mut render =
            EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(alloc::boxed::Box::new(
                |cb: &egui::PaintCallback| cb.callback.downcast_ref::<BackdropOp>().copied(),
            ));
        let (w, h) = (16, 16);
        let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(16.0, 16.0));
        let cb = |op: BackdropOp| egui::ClippedPrimitive {
            clip_rect: full,
            primitive: egui::epaint::Primitive::Callback(egui::PaintCallback {
                rect: full,
                callback: alloc::sync::Arc::new(op),
            }),
        };
        let blur = |sigma| BackdropOp::Begin {
            sigma,
            opacity: 1.0,
            saturate: 1.0,
            clip: None,
        };
        let striped = |shift: usize| -> Vec<[u8; 4]> {
            (0..w * h)
                .map(|i| {
                    if (i + shift).is_multiple_of(3) {
                        [250, 10, 10, 255]
                    } else {
                        [10, 10, 250, 255]
                    }
                })
                .collect()
        };
        let tex = egui::TexturesDelta::default();
        let frame = |render: &mut EguiSoftwareRender, root: &[[u8; 4]], sigma: f32| {
            let mut buf = root.to_vec();
            let jobs = [cb(blur(sigma)), cb(BackdropOp::End)];
            let area = [0, 0, w, h];
            render.render_overlay(&mut buf, Some(root), w, h, &jobs, &tex, 1.0, area);
            buf
        };
        let root = striped(0);
        let first = frame(&mut render, &root, 2.0);
        assert_ne!(first, root, "the layer blurs its backdrop");
        let second = frame(&mut render, &root, 2.0);
        assert_eq!(second, first, "the same frame again");
        assert_eq!(
            render.overlay_blur_runs, 1,
            "an unchanged backdrop is not blurred again"
        );
        let moved = frame(&mut render, &striped(1), 2.0);
        assert_eq!(render.overlay_blur_runs, 2, "a changed backdrop is");
        assert_ne!(moved, first);
        frame(&mut render, &striped(1), 3.0);
        assert_eq!(render.overlay_blur_runs, 3, "so is a changed filter");
    }

    #[test]
    fn a_still_layer_copies_only_what_changed() {
        let classify = || {
            alloc::boxed::Box::new(|cb: &egui::PaintCallback| {
                cb.callback.downcast_ref::<BackdropOp>().copied()
            })
        };
        let (w, h) = (192, 128);
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
            egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
        };
        let whole = rect(0.0, 0.0, w as f32, h as f32);
        let cb = |op: BackdropOp, at: egui::Rect| egui::ClippedPrimitive {
            clip_rect: whole,
            primitive: egui::epaint::Primitive::Callback(egui::PaintCallback {
                rect: at,
                callback: alloc::sync::Arc::new(op),
            }),
        };
        let fill = |at: egui::Rect, color: Color32| {
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(at, color);
            egui::ClippedPrimitive {
                clip_rect: whole,
                primitive: egui::epaint::Primitive::Mesh(mesh),
            }
        };
        let clip = backdrop::BackdropClip {
            min: [140.0, 70.0],
            max: [180.0, 110.0],
            radius: 6.0,
        };
        // A shell, a dot far from the layer that changes, the layer over
        // stripes, and a label drawn after it.
        let jobs = |dot: u8| {
            vec![
                fill(whole, Color32::from_rgb(30, 30, 60)),
                cb(BackdropOp::Root, whole),
                fill(rect(0.0, 0.0, 192.0, 128.0), Color32::from_rgb(40, 50, 70)),
                fill(
                    rect(130.0, 60.0, 150.0, 128.0),
                    Color32::from_rgb(220, 40, 40),
                ),
                fill(rect(10.0, 10.0, 20.0, 20.0), Color32::from_rgb(dot, 200, 0)),
                cb(
                    BackdropOp::Begin {
                        sigma: 4.0,
                        opacity: 0.9,
                        saturate: 1.15,
                        clip: Some(clip),
                    },
                    rect(140.0, 70.0, 180.0, 110.0),
                ),
                fill(
                    rect(140.0, 70.0, 180.0, 110.0),
                    Color32::from_rgba_premultiplied(10, 10, 10, 120),
                ),
                cb(BackdropOp::End, rect(140.0, 70.0, 180.0, 110.0)),
                fill(rect(150.0, 80.0, 170.5, 90.5), Color32::WHITE),
            ]
        };
        let texture = || {
            let mut delta = egui::TexturesDelta::default();
            delta.set.insert(
                egui::TextureId::Managed(0),
                [egui::epaint::ImageDelta::full(
                    egui::ImageData::Color(alloc::sync::Arc::new(egui::ColorImage::filled(
                        [1, 1],
                        Color32::WHITE,
                    ))),
                    egui::TextureOptions::NEAREST,
                )]
                .into_iter()
                .collect(),
            );
            delta
        };
        let mut render = EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(classify());
        render.keep_root_frame(false);
        let mut window = vec![[0u8; 4]; w * h];
        let mut tex = texture();
        for (n, dot) in [0u8, 0, 90, 90, 180].into_iter().enumerate() {
            render.render_to_canvas(w, h, &jobs(dot), &tex, 1.0);
            tex.clear();
            let regions =
                render.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut window, w, h), n == 0);
            let mut fresh =
                EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(classify());
            let mut fresh_tex = texture();
            fresh.render_to_canvas(w, h, &jobs(dot), &fresh_tex, 1.0);
            fresh_tex.clear();
            let mut expected = vec![[0u8; 4]; w * h];
            fresh.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut expected, w, h), true);
            assert!(window == expected, "frame {n}: the window holds the frame");
            assert!(render.root_pixels().is_none(), "no root frame was kept");
            let presented: usize = regions.iter().map(|r| r[2] * r[3]).sum();
            if n > 0 {
                assert!(
                    presented < w * h / 2,
                    "frame {n} presented {presented} of {} pixels",
                    w * h
                );
            }
        }
        assert_eq!(
            render.blur_runs, 1,
            "a dot outside the layer's box never blurs it again"
        );
        // Asked for, the root frame is there again.
        render.keep_root_frame(true);
        render.render_to_canvas(w, h, &jobs(180), &tex, 1.0);
        assert!(render.root_pixels().is_some());
        // Once the layer goes, the window gets the canvas back where it was.
        let plain = &jobs(180)[..5];
        render.render_to_canvas(w, h, plain, &tex, 1.0);
        render.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut window, w, h), false);
        let mut fresh = EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(classify());
        let mut fresh_tex = texture();
        fresh.render_to_canvas(w, h, plain, &fresh_tex, 1.0);
        fresh_tex.clear();
        let mut expected = vec![[0u8; 4]; w * h];
        fresh.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut expected, w, h), true);
        assert!(window == expected, "the layer's pixels are gone");
    }

    #[test]
    fn swapped_shapes_under_a_layer_blur_it_again() {
        let classify = || {
            alloc::boxed::Box::new(|cb: &egui::PaintCallback| {
                cb.callback.downcast_ref::<BackdropOp>().copied()
            })
        };
        let (w, h) = (192, 128);
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
            egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
        };
        let whole = rect(0.0, 0.0, w as f32, h as f32);
        let cb = |op: BackdropOp, at: egui::Rect| egui::ClippedPrimitive {
            clip_rect: whole,
            primitive: egui::epaint::Primitive::Callback(egui::PaintCallback {
                rect: at,
                callback: alloc::sync::Arc::new(op),
            }),
        };
        let fill = |at: egui::Rect, color: Color32| {
            let mut mesh = Mesh::default();
            mesh.add_colored_rect(at, color);
            egui::ClippedPrimitive {
                clip_rect: whole,
                primitive: egui::epaint::Primitive::Mesh(mesh),
            }
        };
        let clip = backdrop::BackdropClip {
            min: [100.0, 40.0],
            max: [180.0, 120.0],
            radius: 0.0,
        };
        // Red and green overlap under the layer; the second frame swaps
        // them (the same meshes, so the same cached primitives) and moves
        // a dot far away, so the canvas changed elsewhere.
        let jobs = |green_on_top: bool, dot: u8| {
            let red = fill(
                rect(110.0, 50.0, 160.0, 110.0),
                Color32::from_rgb(220, 30, 30),
            );
            let green = fill(
                rect(120.0, 60.0, 170.0, 115.0),
                Color32::from_rgb(30, 200, 30),
            );
            let (under, over) = if green_on_top {
                (red, green)
            } else {
                (green, red)
            };
            vec![
                fill(whole, Color32::from_rgb(30, 30, 60)),
                cb(BackdropOp::Root, whole),
                fill(whole, Color32::from_rgb(40, 50, 70)),
                under,
                over,
                fill(rect(10.0, 10.0, 20.0, 20.0), Color32::from_rgb(dot, 200, 0)),
                cb(
                    BackdropOp::Begin {
                        sigma: 2.0,
                        opacity: 1.0,
                        saturate: 1.0,
                        clip: Some(clip),
                    },
                    rect(100.0, 40.0, 180.0, 120.0),
                ),
                cb(BackdropOp::End, rect(100.0, 40.0, 180.0, 120.0)),
            ]
        };
        let texture = || {
            let mut delta = egui::TexturesDelta::default();
            delta.set.insert(
                egui::TextureId::Managed(0),
                [egui::epaint::ImageDelta::full(
                    egui::ImageData::Color(alloc::sync::Arc::new(egui::ColorImage::filled(
                        [1, 1],
                        Color32::WHITE,
                    ))),
                    egui::TextureOptions::NEAREST,
                )]
                .into_iter()
                .collect(),
            );
            delta
        };
        let shown = |render: &mut EguiSoftwareRender, jobs: &[egui::ClippedPrimitive]| {
            let mut tex = texture();
            render.render_to_canvas(w, h, jobs, &tex, 1.0);
            tex.clear();
            let mut window = vec![[0u8; 4]; w * h];
            render.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut window, w, h), true);
            window
        };
        let mut render = EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(classify());
        shown(&mut render, &jobs(true, 0));
        let swapped = shown(&mut render, &jobs(false, 90));
        let mut fresh = EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(classify());
        let expected = shown(&mut fresh, &jobs(false, 90));
        // Inside the layer's box, where only its blur shows.
        let wrong = (42..118)
            .flat_map(|y| (102..178).map(move |x| y * w + x))
            .filter(|&i| swapped[i] != expected[i])
            .count();
        assert_eq!(wrong, 0, "the layer still blurs the old order");
        assert_eq!(render.blur_runs, 2);
    }

    const W: usize = 192;
    const H: usize = 128;

    fn boxed(x0: f32, y0: f32, x1: f32, y1: f32) -> egui::Rect {
        egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
    }

    fn whole() -> egui::Rect {
        boxed(0.0, 0.0, W as f32, H as f32)
    }

    fn mark(op: BackdropOp) -> egui::ClippedPrimitive {
        egui::ClippedPrimitive {
            clip_rect: whole(),
            primitive: egui::epaint::Primitive::Callback(egui::PaintCallback {
                rect: whole(),
                callback: alloc::sync::Arc::new(op),
            }),
        }
    }

    fn fill(at: egui::Rect, color: Color32) -> egui::ClippedPrimitive {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(at, color);
        egui::ClippedPrimitive {
            clip_rect: whole(),
            primitive: egui::epaint::Primitive::Mesh(mesh),
        }
    }

    /// A renderer that knows the marks and the white texture.
    fn marked() -> EguiSoftwareRender {
        let mut render =
            EguiSoftwareRender::new(ColorFieldOrder::Rgba).with_backdrop(alloc::boxed::Box::new(
                |cb: &egui::PaintCallback| cb.callback.downcast_ref::<BackdropOp>().copied(),
            ));
        let mut delta = white();
        render.set_textures(&delta);
        delta.clear();
        render
    }

    /// The font atlas, one white texel.
    fn white() -> egui::TexturesDelta {
        let mut delta = egui::TexturesDelta::default();
        delta.set.insert(
            egui::TextureId::Managed(0),
            [egui::epaint::ImageDelta::full(
                egui::ImageData::Color(alloc::sync::Arc::new(egui::ColorImage::filled(
                    [1, 1],
                    Color32::WHITE,
                ))),
                egui::TextureOptions::NEAREST,
            )]
            .into_iter()
            .collect(),
        );
        delta
    }

    /// Draws `jobs` and copies what changed into `window`: the regions.
    fn step(
        render: &mut EguiSoftwareRender,
        window: &mut [[u8; 4]],
        jobs: &[egui::ClippedPrimitive],
    ) -> Vec<Region> {
        let none = egui::TexturesDelta::default();
        render.render_to_canvas(W, H, jobs, &none, 1.0);
        render.copy_canvas_to_buffer(&mut BufferMutRef::new(window, W, H), false)
    }

    /// The frame `jobs` make in a renderer that never drew.
    fn alone(jobs: &[egui::ClippedPrimitive]) -> Vec<[u8; 4]> {
        let mut window = vec![[0u8; 4]; W * H];
        step(&mut marked(), &mut window, jobs);
        window
    }

    fn channel_gap(a: &[[u8; 4]], b: &[[u8; 4]]) -> u8 {
        let pairs = a.as_flattened().iter().zip(b.as_flattened());
        pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    /// A page with a dot, veiled, under a filter that shows by `amount`.
    fn covered(dot: u8, amount: f32) -> Vec<egui::ClippedPrimitive> {
        let mut jobs = vec![
            fill(whole(), Color32::from_rgb(40, 50, 70)),
            fill(
                boxed(60.0, 30.0, 130.0, 90.0),
                Color32::from_rgb(230, 220, 40),
            ),
            fill(
                boxed(10.0, 10.0, 40.0, 40.0),
                Color32::from_rgb(dot, 200, 0),
            ),
            mark(BackdropOp::Veil),
            fill(whole(), Color32::from_rgba_premultiplied(0, 0, 90, 128)),
            mark(BackdropOp::VeilEnd),
            fill(
                boxed(150.0, 90.0, 180.0, 120.0),
                Color32::from_rgb(250, 250, 250),
            ),
        ];
        if amount > 0.0 {
            jobs.push(mark(BackdropOp::Filter {
                sigma: 10.0,
                saturate: 0.82,
                scale: 1.01,
                amount,
            }));
        }
        jobs
    }

    /// A cover comes, stays and goes: one blur, whatever moves under it as
    /// it fades, and the frames it settles on are the ones drawn in one go.
    #[test]
    fn a_fading_filter_blurs_once() {
        let mut render = marked();
        let mut window = vec![[0u8; 4]; W * H];
        step(&mut render, &mut window, &covered(0, 0.0));
        let sharp = window.clone();
        assert_eq!(sharp[(60 * W) + 95], [230, 220, 40, 255], "no veil");
        let mut last = sharp.clone();
        for n in 1..=10u8 {
            // The dot changes for the first half of the fade.
            let dot = n.min(5) * 40;
            step(&mut render, &mut window, &covered(dot, f32::from(n) / 10.0));
            assert_ne!(window, last, "step {n} of the fade");
            // The dot aside, no step jumps.
            let at = 60 * W + 58;
            let moved = window[at].iter().zip(last[at]).map(|(a, b)| a.abs_diff(b));
            assert!(moved.max().unwrap() < 40, "step {n}");
            last.copy_from_slice(&window);
        }
        assert_eq!(render.filter_runs(), 2, "as it comes, and once it is whole");
        assert_eq!(window, alone(&covered(200, 1.0)));
        assert!(step(&mut render, &mut window, &covered(200, 1.0)).is_empty());
        for n in (0..10u8).rev() {
            step(&mut render, &mut window, &covered(200, f32::from(n) / 10.0));
        }
        assert_eq!(render.filter_runs(), 2, "and none as it goes");
        assert_eq!(window, alone(&covered(200, 0.0)), "sharp again");
    }

    /// The same with a glass panel under the veil, which takes the frames
    /// without a filter down the way of the layers: no veil shows on them,
    /// and the next cover blurs the page as it is by then.
    #[test]
    fn a_veil_over_a_layer_waits_for_its_filter() {
        let page = |dot: u8, amount: f32| {
            let mut jobs = covered(dot, amount);
            let begin = BackdropOp::Begin {
                sigma: 2.0,
                opacity: 1.0,
                saturate: 1.0,
                clip: None,
            };
            let panel = fill(
                boxed(100.0, 20.0, 170.0, 60.0),
                Color32::from_rgba_premultiplied(20, 20, 20, 60),
            );
            jobs.splice(3..3, [mark(begin), panel, mark(BackdropOp::End)]);
            jobs
        };
        let unveiled = |dot: u8| {
            let mut jobs = page(dot, 0.0);
            jobs.drain(6..9);
            alone(&jobs)
        };
        let mut render = marked();
        let mut window = vec![[0u8; 4]; W * H];
        step(&mut render, &mut window, &page(0, 0.0));
        assert!(window == unveiled(0), "no veil without the filter");
        step(&mut render, &mut window, &page(0, 1.0));
        assert!(window == alone(&page(0, 1.0)), "covered");
        step(&mut render, &mut window, &page(200, 0.0));
        assert!(window == unveiled(200), "sharp again");
        step(&mut render, &mut window, &page(200, 0.5));
        assert!(window == alone(&page(200, 0.5)), "the page of today");
    }

    /// Half way, the frame is the filter at half its strength.
    #[test]
    fn half_a_filter_is_half_as_strong() {
        let bare = |sigma, saturate, scale, amount| {
            let mut jobs = covered(90, 0.0);
            jobs.drain(3..6);
            jobs.push(mark(BackdropOp::Filter {
                sigma,
                saturate,
                scale,
                amount,
            }));
            alone(&jobs)
        };
        let gap = channel_gap(&bare(10.0, 0.82, 1.01, 0.5), &bare(5.0, 0.91, 1.005, 1.0));
        assert!(gap <= 12, "{gap} levels apart");
    }

    /// The same frame again draws nothing and asks for no copy.
    #[test]
    fn the_same_frame_again_changes_nothing() {
        let mut render = marked();
        let mut window = vec![[0u8; 4]; W * H];
        for amount in [0.0, 1.0] {
            let jobs = covered(20, amount);
            assert!(!step(&mut render, &mut window, &jobs).is_empty());
            assert!(step(&mut render, &mut window, &jobs).is_empty());
            // A full copy still gets it all.
            let mut other = vec![[0u8; 4]; W * H];
            render.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut other, W, H), true);
            assert_eq!(other, window);
        }
        assert!(!step(&mut render, &mut window, &covered(21, 1.0)).is_empty());
        assert_eq!(window, alone(&covered(21, 1.0)));
    }

    /// A quad on its own, the last of its mesh, goes the way of a rectangle:
    /// it draws what its two triangles draw, whatever its place, its texture's
    /// direction and its colours.
    #[test]
    fn a_lone_quad_draws_as_its_triangles() {
        let id = egui::TextureId::Managed(7);
        let mut delta = white();
        let texels = (0..16 * 12).map(|i| {
            let (x, y) = (i % 16, i / 16);
            // Neighbours far apart: a sample off by a hair shows.
            let light = if (x + y) % 2 == 0 { 0 } else { 100 };
            Color32::from_rgba_premultiplied(light + 3 * x, light + 4 * y, 40, 150 + 5 * x)
        });
        delta.set.insert(
            id,
            [egui::epaint::ImageDelta::full(
                egui::ColorImage::new([16, 12], texels.collect()),
                egui::TextureOptions::LINEAR,
            )]
            .into_iter()
            .collect(),
        );
        let plain = Color32::from_rgba_premultiplied(200, 180, 160, 220);
        let full = [0.0, 0.0, 1.0, 1.0];
        let quads = [
            ("in place", boxed(20.0, 30.0, 36.0, 42.0), full, plain),
            ("off by a half", boxed(20.5, 30.5, 36.5, 42.5), full, plain),
            ("off by a bit", boxed(20.3, 30.7, 36.3, 42.7), full, plain),
            ("off by less", boxed(20.0, 30.25, 36.0, 42.25), full, plain),
            ("larger", boxed(20.0, 30.0, 61.0, 57.0), full, plain),
            (
                "out of the window",
                boxed(-6.0, -3.0, 10.0, 9.0),
                full,
                plain,
            ),
            (
                "mirrored",
                boxed(20.0, 30.0, 36.0, 42.0),
                [1.0, 0.0, 0.0, 1.0],
                plain,
            ),
            ("one texel", boxed(20.5, 30.0, 60.0, 41.5), [0.3; 4], plain),
            (
                "two colours",
                boxed(20.0, 30.0, 60.0, 42.0),
                [0.3; 4],
                Color32::RED,
            ),
        ];
        let mut results = Vec::new();
        for (name, rect, uv, last) in quads {
            let mut mesh = egui::Mesh::with_texture(id);
            let uv = egui::Rect::from_min_max(egui::pos2(uv[0], uv[1]), egui::pos2(uv[2], uv[3]));
            mesh.add_rect_with_uv(rect, uv, plain);
            mesh.vertices[3].color = last;
            let jobs = [egui::ClippedPrimitive {
                clip_rect: whole(),
                primitive: egui::epaint::Primitive::Mesh(mesh),
            }];
            let draw = |rects: bool| {
                let mut render = marked().with_convert_tris_to_rects(rects);
                render.set_textures(&delta);
                let mut out = vec![[30u8, 60, 90, 255]; W * H];
                let none = egui::TexturesDelta::default();
                render.render_overlay(&mut out, None, W, H, &jobs, &none, 1.0, [0, 0, W, H]);
                out
            };
            let (rect, triangles) = (draw(true), draw(false));
            let drawn = rect.iter().any(|px| *px != [30, 60, 90, 255]);
            results.push((name, drawn, channel_gap(&rect, &triangles)));
        }
        delta.clear();
        let right = |(_, drawn, gap): &(&str, bool, u8)| *drawn && *gap <= 3;
        assert!(results.iter().all(right), "{results:?}");
    }

    /// A shadow is cut in slices of one picture: under a scale or between two
    /// pixels they all sample where their triangles would, or the edge breaks
    /// from one slice to the next.
    #[test]
    fn a_sliced_picture_draws_as_its_triangles() {
        let id = egui::TextureId::Managed(7);
        let mut delta = white();
        let texels = (0..16 * 12).map(|i| {
            let light = if (i % 16 + i / 16) % 2 == 0 { 0 } else { 100 };
            Color32::from_rgba_premultiplied(light, light, 40, 200)
        });
        delta.set.insert(
            id,
            [egui::epaint::ImageDelta::full(
                egui::ColorImage::new([16, 12], texels.collect()),
                egui::TextureOptions::LINEAR,
            )]
            .into_iter()
            .collect(),
        );
        let mut results = Vec::new();
        for (name, y, height) in [("scaled", 20.3, 12.6), ("off by a bit", 20.3, 12.0)] {
            let mut mesh = egui::Mesh::with_texture(id);
            for (x0, x1, u0, u1) in [
                (10.25, 18.25, 0.0, 0.5),
                (18.25, 50.25, 0.5, 0.5),
                (50.25, 58.25, 0.5, 1.0),
            ] {
                mesh.add_rect_with_uv(
                    boxed(x0, y, x1, y + height),
                    egui::Rect::from_min_max(egui::pos2(u0, 0.0), egui::pos2(u1, 1.0)),
                    Color32::WHITE,
                );
            }
            let jobs = [egui::ClippedPrimitive {
                clip_rect: whole(),
                primitive: egui::epaint::Primitive::Mesh(mesh),
            }];
            let draw = |rects: bool| {
                let mut render = marked().with_convert_tris_to_rects(rects);
                render.set_textures(&delta);
                let mut out = vec![[30u8, 60, 90, 255]; W * H];
                let none = egui::TexturesDelta::default();
                render.render_overlay(&mut out, None, W, H, &jobs, &none, 1.0, [0, 0, W, H]);
                out
            };
            results.push((name, channel_gap(&draw(true), &draw(false))));
        }
        delta.clear();
        assert!(results.iter().all(|(_, gap)| *gap <= 3), "{results:?}");
    }

    /// Letters move over a still stage: only the box around them is drawn
    /// again, and the window holds what a whole draw gives.
    #[test]
    fn an_overlay_draws_only_where_it_changed() {
        let none = egui::TexturesDelta::default();
        let stage: Vec<[u8; 4]> = (0..W * H)
            .map(|i| [(i % W) as u8, (i / W) as u8, 90, 255])
            .collect();
        // A veil, three letters, a label that stays.
        let jobs = |dy: [f32; 3]| {
            let mut jobs = vec![fill(whole(), Color32::from_black_alpha(60))];
            for (i, dy) in dy.into_iter().enumerate() {
                let x = 40.0 + 20.0 * i as f32;
                jobs.push(fill(
                    boxed(x, 40.0 + dy, x + 12.5, 60.0 + dy),
                    Color32::from_rgba_premultiplied(120, 120, 120, 128),
                ));
            }
            jobs.push(fill(boxed(150.0, 110.0, 180.0, 116.0), Color32::WHITE));
            jobs
        };
        let mut render = marked();
        let mut window = stage.clone();
        let mut draw = |jobs: &[egui::ClippedPrimitive]| {
            let area = render.overlay_changes(W, H, jobs, &none, 1.0);
            copy_regions(&mut window, &stage, W, &[area]);
            render.render_overlay(&mut window, None, W, H, jobs, &none, 1.0, area);
            let mut fresh = stage.clone();
            let all = [0, 0, W, H];
            marked().render_overlay(&mut fresh, None, W, H, jobs, &none, 1.0, all);
            assert_eq!(window, fresh, "{area:?}");
            area
        };
        assert_eq!(draw(&jobs([0.0; 3])), [0, 0, W, H]);
        assert_eq!(draw(&jobs([0.0; 3])), [0; 4], "nothing moved");
        let area = draw(&jobs([0.0, 3.25, -4.0]));
        assert!(area[0] >= 56 && area[1] >= 32, "{area:?}");
        assert!(area[2] <= 40 && area[3] <= 36, "{area:?}");
        // One letter less: the ones after it are not where they were.
        let mut fewer = jobs([0.0, 3.25, -4.0]);
        fewer.remove(1);
        let area = draw(&fewer);
        assert!(area[2] * area[3] < W * H / 4, "{area:?}");
        assert_eq!(draw(&jobs([5.0; 3])[..1]), [58, 34, 124, 84]);
        // A texture the jobs use gets other pixels: they are drawn again.
        let mut grey = white();
        let textured = &jobs([5.0; 3])[1..2];
        render.overlay_changes(W, H, textured, &none, 1.0);
        let area = render.overlay_changes(W, H, textured, &grey, 1.0);
        assert_eq!(area, [38, 43, 17, 24]);
        assert_eq!(render.overlay_changes(W, H, textured, &none, 1.0), [0; 4]);
        grey.clear();
        // Forgotten, the next one is drawn whole.
        render.forget_overlay();
        let area = render.overlay_changes(W, H, &fewer, &none, 1.0);
        assert_eq!(area, [0, 0, W, H]);
        assert_eq!(render.overlay_changes(W, H, &fewer, &none, 1.0), [0; 4]);
    }
    const PICTURE: egui::TextureId = egui::TextureId::Managed(7);

    /// The font atlas and a picture of `light`.
    fn pictures(light: u8) -> egui::TexturesDelta {
        let mut delta = white();
        let texels = (0..24 * 24).map(|i| {
            let (x, y) = ((i % 24) as u8, (i / 24) as u8);
            Color32::from_rgba_premultiplied(light + 3 * x, light + 4 * y, 40, 150 + 4 * x)
        });
        delta.set.insert(
            PICTURE,
            [egui::epaint::ImageDelta::full(
                egui::ColorImage::new([24, 24], texels.collect()),
                egui::TextureOptions::LINEAR,
            )]
            .into_iter()
            .collect(),
        );
        delta
    }

    /// A page of cards scrolled by `scroll` under a bar: a disc that fades
    /// at its edge on a panel, then a picture, of its own mesh.
    fn page(scroll: f32) -> Vec<egui::ClippedPrimitive> {
        let clip = boxed(0.0, 20.0, W as f32 - 8.0, H as f32);
        let job = |clip_rect, mesh| egui::ClippedPrimitive {
            clip_rect,
            primitive: egui::epaint::Primitive::Mesh(mesh),
        };
        let mut jobs = vec![fill(whole(), Color32::from_rgb(40, 50, 70))];
        for n in 0..24 {
            let x = 4.5 + 60.0 * (n % 3) as f32;
            let y = 24.5 + 50.0 * (n / 3) as f32 - scroll;
            let mut mesh = Mesh::default();
            let shade = Color32::from_rgba_premultiplied(20, 20 + 4 * n, 30, 90);
            mesh.add_colored_rect(boxed(x, y, x + 52.0, y + 44.0), shade);
            let hub = mesh.vertices.len() as u32;
            let ink = Color32::from_rgb(250, 9 * n, 90);
            mesh.colored_vertex(egui::pos2(x + 15.3, y + 14.8), ink);
            for i in 0..12u32 {
                let (sin, cos) = (i as f32 * core::f32::consts::TAU / 12.0).sin_cos();
                let edge = egui::pos2(x + 15.3 + 11.7 * cos, y + 14.8 + 11.7 * sin);
                mesh.colored_vertex(edge, Color32::TRANSPARENT);
                mesh.add_triangle(hub, hub + 1 + i, hub + 1 + (i + 1) % 12);
            }
            jobs.push(job(clip, mesh));
            let mut picture = Mesh::with_texture(PICTURE);
            let uv = boxed(0.0, 0.0, 1.0, 1.0);
            let at = boxed(x + 25.5, y + 8.5, x + 49.5, y + 32.5);
            picture.add_rect_with_uv(at, uv, Color32::from_gray(255 - 5 * n));
            jobs.push(job(clip, picture));
        }
        jobs.push(fill(
            boxed(0.0, 0.0, W as f32, 21.0),
            Color32::from_rgba_premultiplied(9, 9, 9, 128),
        ));
        jobs
    }

    /// A renderer that holds [`pictures`].
    fn illustrated(light: u8) -> EguiSoftwareRender {
        let mut render = marked();
        let mut delta = pictures(light);
        render.set_textures(&delta);
        delta.clear();
        render
    }

    /// The frame `jobs` make in a renderer that never drew.
    fn illustrated_alone(light: u8, jobs: &[egui::ClippedPrimitive]) -> Vec<[u8; 4]> {
        let mut window = vec![[0u8; 4]; W * H];
        step(&mut illustrated(light), &mut window, jobs);
        window
    }

    /// Every frame of a scroll is the one drawn from nothing, and what only
    /// moved is not rasterized again.
    #[test]
    fn a_scrolled_page_moves_its_pixels() {
        let mut render = illustrated(20);
        let mut window = vec![[0u8; 4]; W * H];
        step(&mut render, &mut window, &page(0.0));
        let start = render.prims_drawn;
        let mut scrolls: Vec<f32> = (1..=120).map(|n| n as f32 * 2.0).collect();
        scrolls.extend((0..60).rev().map(|n| n as f32 * 4.0 + 1.0));
        let mut worst = 0;
        for &scroll in &scrolls {
            let jobs = page(scroll);
            step(&mut render, &mut window, &jobs);
            worst = worst.max(channel_gap(&window, &illustrated_alone(20, &jobs)));
        }
        assert!(worst <= 1, "{worst} levels off");
        // Down and up: a card is drawn as it comes in, once more when it
        // turns out to move, and never while it goes.
        let drawn = render.prims_drawn - start;
        assert!(drawn <= 150, "{drawn} for {} frames", scrolls.len());
    }

    /// A frame drawn into the window as it goes is the one drawn, then
    /// copied: a scroll, a still frame, a layer and a filter that come and go.
    #[test]
    fn a_frame_lands_in_the_window_as_it_is_drawn() {
        let layered = |scroll: f32| {
            let mut jobs = page(scroll);
            jobs.insert(9, mark(begin(0.5)));
            jobs.insert(14, mark(BackdropOp::End));
            jobs
        };
        let filtered = |scroll: f32, amount: f32| {
            let mut jobs = page(scroll);
            jobs.push(mark(BackdropOp::Filter {
                sigma: 6.0,
                saturate: 0.8,
                scale: 1.0,
                amount,
            }));
            jobs
        };
        let frames = [
            page(0.0),
            page(3.0),
            page(3.0),
            page(7.0),
            layered(7.0),
            layered(12.0),
            page(12.0),
            page(15.0),
            filtered(15.0, 0.5),
            filtered(18.0, 1.0),
            page(18.0),
            page(1.0),
        ];
        let none = egui::TexturesDelta::default();
        let (mut twice, mut once) = (illustrated(20), illustrated(20));
        let mut copied = vec![[0u8; 4]; W * H];
        let mut landed = copied.clone();
        for (n, jobs) in frames.iter().enumerate() {
            let regions = step(&mut twice, &mut copied, jobs);
            let mut buffer = BufferMutRef::new(&mut landed, W, H);
            let same = once.render_to_buffer(&mut buffer, n == 0, jobs, &none, 1.0);
            assert!(landed == copied, "frame {n}");
            // The first one is copied whole, whatever it drew.
            assert!(n == 0 || same == regions, "frame {n}: {same:?}");
        }
    }

    /// Between two pixels, a picture blends its texels otherwise: it is
    /// drawn again.
    #[test]
    fn a_half_pixel_step_is_drawn() {
        let mut render = illustrated(20);
        let mut window = vec![[0u8; 4]; W * H];
        for n in 0..12 {
            let jobs = page(n as f32 * 1.5);
            step(&mut render, &mut window, &jobs);
            let gap = channel_gap(&window, &illustrated_alone(20, &jobs));
            assert!(gap <= 1, "{gap} levels off at step {n}");
        }
    }

    /// A picture that moves as its texture changes shows the new one.
    #[test]
    fn a_repainted_picture_does_not_move_its_old_pixels() {
        let mut render = illustrated(20);
        let mut window = vec![[0u8; 4]; W * H];
        step(&mut render, &mut window, &page(0.0));
        let mut delta = pictures(90);
        render.render_to_canvas(W, H, &page(4.0), &delta, 1.0);
        render.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut window, W, H), false);
        delta.clear();
        assert!(channel_gap(&window, &illustrated_alone(90, &page(4.0))) <= 1);
    }

    /// On a very tall window, what is drawn ahead leaves a moving shape as
    /// fine as a still one.
    #[test]
    fn a_tall_page_scrolls_as_fine_as_it_stands() {
        let (w, h) = (48, 3700);
        let none = egui::TexturesDelta::default();
        let jobs = |scroll: f32| {
            let mut mesh = Mesh::default();
            for n in 0..60 {
                let (x, y) = (
                    3.3 + (n % 7) as f32 * 0.37,
                    n as f32 * 90.0 - 400.0 - scroll,
                );
                let from = mesh.vertices.len() as u32;
                for (dx, dy) in [(0.0, 7.4), (39.2, 0.0), (31.7, 61.9)] {
                    mesh.colored_vertex(egui::pos2(x + dx, y + dy), Color32::WHITE);
                }
                mesh.add_triangle(from, from + 1, from + 2);
            }
            let at = egui::Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32));
            [egui::ClippedPrimitive {
                clip_rect: at,
                primitive: egui::epaint::Primitive::Mesh(mesh),
            }]
        };
        let draw = |render: &mut EguiSoftwareRender, window: &mut [[u8; 4]], scroll: f32| {
            let mut buffer = BufferMutRef::new(window, w, h);
            render.render_to_buffer(&mut buffer, false, &jobs(scroll), &none, 1.0);
        };
        let mut render = marked();
        let mut window = vec![[0u8; 4]; w * h];
        for scroll in [0.0, 3.0, 11.0] {
            draw(&mut render, &mut window, scroll);
            let mut alone = vec![[0u8; 4]; w * h];
            draw(&mut marked(), &mut alone, scroll);
            assert!(window == alone, "scrolled by {scroll}");
        }
    }

    /// A window that grows keeps what it drew and shows all of it.
    #[test]
    fn a_resized_canvas_is_whole() {
        let mut render = illustrated(20);
        let none = egui::TexturesDelta::default();
        let jobs = page(6.0);
        let mut at = |w: usize, h: usize| {
            render.render_to_canvas(w, h, &jobs, &none, 1.0);
            let mut window = vec![[0u8; 4]; w * h];
            render.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut window, w, h), true);
            let mut fresh = illustrated(20);
            fresh.render_to_canvas(w, h, &jobs, &none, 1.0);
            let mut alone = vec![[0u8; 4]; w * h];
            fresh.copy_canvas_to_buffer(&mut BufferMutRef::new(&mut alone, w, h), true);
            assert!(window == alone, "{w}x{h}");
        };
        for (w, h) in [(W, H), (W - 70, H - 40), (W + 90, H + 30), (W, H)] {
            at(w, h);
        }
        // The page, the bar and the nine cards that show.
        assert_eq!(render.prims_drawn, 2 + 9 * 2);
    }
}
