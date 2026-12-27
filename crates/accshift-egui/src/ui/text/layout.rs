use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::{Arc, Mutex};

use egui::epaint::text::{Glyph, PlacedRow, Row};
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    pos2, vec2, Align, Color32, Context, FontFamily, FontId, Galley, Id, Painter, Pos2, Rect,
};

use super::book::{find_missing, need_cjk, resolve, resolve_fallback};
use super::fallback::{for_each_fallback, is_han, needs_cjk_faces, Fallback};
use super::style::{ui_stack_arc, LineBox, LineHeight, TextAlign, TextStyle, TextTransform};

/// Laid out text, ready to paint.
#[derive(Clone, Debug)]
pub struct TextLayout {
    pub galley: Arc<Galley>,
    /// Where the galley goes, on the device pixel grid.
    pub pos: Pos2,
    /// Widest line in CSS px: advances plus `letter-spacing` after every
    /// character, like the inline box.
    pub width: f32,
    /// All line boxes.
    pub height: f32,
    pub line_box: LineBox,
    pub lines: usize,
}

impl TextLayout {
    pub fn paint(&self, painter: &Painter) {
        painter.add(egui::epaint::TextShape::new(
            self.pos,
            self.galley.clone(),
            Color32::PLACEHOLDER,
        ));
    }
}

fn transform_id() -> Id {
    Id::unique("text-transform")
}

/// The CSS transform text is painted under, set by
/// [`crate::ui::components::TransformScope`].
pub(crate) fn transform(ctx: &Context) -> Option<egui::emath::TSTransform> {
    ctx.data(|d| d.get_temp::<Option<egui::emath::TSTransform>>(transform_id()))
        .flatten()
}

/// Sets the transform of [`transform`].
pub(crate) fn set_transform(ctx: &Context, t: Option<egui::emath::TSTransform>) {
    ctx.data_mut(|d| d.insert_temp(transform_id(), t));
}

// ---------------------------------------------------------------- cache

/// Fast non-cryptographic 64-bit word hasher for cache keys (collisions are
/// always checked against full key equality before a hit is returned).
#[derive(Default)]
struct FastHash(u64);

impl FastHash {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    fn new() -> Self {
        Self(0)
    }

    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FastHash {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            self.mix(u64::from_ne_bytes(chunk));
        }
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.mix(tail);
        }
        self.mix(bytes.len() as u64);
    }

    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }

    fn write_u16(&mut self, i: u16) {
        self.mix(u64::from(i));
    }

    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }

    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }

    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

/// Passes pre-hashed `u64` keys straight through to `HashMap`.
#[derive(Default)]
struct IdentityHasher(u64);

impl Hasher for IdentityHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_mul(31).wrapping_add(u64::from(b));
        }
    }

    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }
}

type FastMap<V> = HashMap<u64, V, BuildHasherDefault<IdentityHasher>>;

fn f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct StyleSig {
    size_bits: u32,
    weight: u16,
    lh_tag: u8,
    lh_bits: u32,
    spacing_bits: u32,
    transform: u8,
    flags: u8,
    align: u8,
    color: [u8; 4],
}

impl StyleSig {
    fn of(s: &TextStyle) -> Self {
        let (lh_tag, lh_bits) = match s.line_height {
            LineHeight::Normal => (0, 0),
            LineHeight::Number(n) => (1, f32_bits(n)),
            LineHeight::Px(px) => (2, f32_bits(px)),
        };
        let transform = match s.transform {
            TextTransform::None => 0,
            TextTransform::Uppercase => 1,
            TextTransform::Lowercase => 2,
            TextTransform::Capitalize => 3,
        };
        let flags = u8::from(s.nowrap)
            | (u8::from(s.ellipsis) << 1)
            | (u8::from(s.overflow_anywhere) << 2)
            | (u8::from(s.tabular_nums) << 3)
            | (u8::from(s.mid_item) << 4);
        let align = match s.align {
            TextAlign::Left => 0,
            TextAlign::Center => 1,
            TextAlign::Right => 2,
        };
        Self {
            size_bits: f32_bits(s.size),
            weight: s.weight,
            lh_tag,
            lh_bits,
            spacing_bits: f32_bits(s.letter_spacing),
            transform,
            flags,
            align,
            color: s.color.to_array(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MeasureSig {
    size_bits: u32,
    weight: u16,
    lh_tag: u8,
    lh_bits: u32,
    spacing_bits: u32,
    transform: u8,
    tabular_nums: bool,
}

impl MeasureSig {
    fn of(s: &TextStyle) -> Self {
        let sig = StyleSig::of(s);
        Self {
            size_bits: sig.size_bits,
            weight: sig.weight,
            lh_tag: sig.lh_tag,
            lh_bits: sig.lh_bits,
            spacing_bits: sig.spacing_bits,
            transform: sig.transform,
            tabular_nums: s.tabular_nums,
        }
    }
}

struct LayoutEntry {
    text: String,
    family: Arc<str>,
    sig: StyleSig,
    ppp_bits: u32,
    avail_bits: u32,
    left_bits: u32,
    /// Relative top LayoutUnit offset when `ppp` is a power of two (so vertical
    /// scrolling hits the cache), or raw `rect.top().to_bits()` otherwise.
    top_key: u32,
    layout: TextLayout,
    last_pass: u64,
}

struct MeasureEntry {
    text: String,
    family: Arc<str>,
    sig: MeasureSig,
    ppp_bits: u32,
    width: f32,
    last_pass: u64,
}

struct TextCache {
    /// The last pass that asked for a text.
    pass: u64,
    /// The pass that last dropped the unused entries.
    trimmed: u64,
    /// The fonts and the atlas the entries were laid out with.
    generation: u64,
    layouts: FastMap<LayoutEntry>,
    measures: FastMap<MeasureEntry>,
}

impl Default for TextCache {
    fn default() -> Self {
        Self {
            pass: u64::MAX,
            trimmed: 0,
            generation: 0,
            layouts: FastMap::default(),
            measures: FastMap::default(),
        }
    }
}

type SharedTextCache = Arc<Mutex<TextCache>>;

pub(super) const MAX_CACHE_ENTRIES: usize = 2048;
/// Passes an entry stays after its last use.
const UNUSED_PASSES: u64 = 120;
/// Longer texts (pasted ones, edited at every key) are laid out as they come.
const MAX_CACHED_TEXT: usize = 1024;

fn cache_id() -> Id {
    Id::unique("accshift.ui.text.layout_cache")
}

fn cache_and_transform(ctx: &Context) -> (SharedTextCache, Option<egui::emath::TSTransform>) {
    if let Some(hit) = ctx.data(|d| {
        d.get_temp::<SharedTextCache>(cache_id()).map(|c| {
            let t = d
                .get_temp::<Option<egui::emath::TSTransform>>(transform_id())
                .flatten();
            (c, t)
        })
    }) {
        return hit;
    }
    ctx.data_mut(|d| {
        let c = d
            .get_temp_mut_or_insert_with(cache_id(), || Arc::new(Mutex::new(TextCache::default())))
            .clone();
        let t = d
            .get_temp::<Option<egui::emath::TSTransform>>(transform_id())
            .flatten();
        (c, t)
    })
}

fn shared_cache(ctx: &Context) -> SharedTextCache {
    if let Some(c) = ctx.data(|d| d.get_temp::<SharedTextCache>(cache_id())) {
        return c;
    }
    ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(cache_id(), || Arc::new(Mutex::new(TextCache::default())))
            .clone()
    })
}

impl TextCache {
    /// Drops the entries that no longer match the fonts. Asked before every
    /// read and write: a face loaded by the first text of a pass applies
    /// within that pass.
    fn sync_fonts(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            self.layouts.clear();
            self.measures.clear();
        }
    }

    /// Whether `pass` is a new one. The entries unused for
    /// [`UNUSED_PASSES`] go every as many passes.
    fn begin_pass(&mut self, pass: u64) -> bool {
        if self.pass == pass {
            return false;
        }
        self.pass = pass;
        let due = pass.saturating_sub(self.trimmed) >= UNUSED_PASSES;
        if due || self.layouts.len().max(self.measures.len()) > MAX_CACHE_ENTRIES {
            self.trimmed = pass;
            trim(&mut self.layouts, pass, |e| e.last_pass);
            trim(&mut self.measures, pass, |e| e.last_pass);
        }
        true
    }
}

/// Keeps the entries drawn lately, and when they are too many only those of
/// the pass before: a list scrolled at a fractional scale adds one entry per
/// text and position.
pub(super) fn trim<T, S>(
    entries: &mut HashMap<u64, T, S>,
    pass: u64,
    last_pass: impl Fn(&T) -> u64,
) {
    entries.retain(|_, e| last_pass(e).saturating_add(UNUSED_PASSES) >= pass);
    if entries.len() > MAX_CACHE_ENTRIES {
        entries.retain(|_, e| last_pass(e).saturating_add(1) >= pass);
    }
}

fn generation(ctx: &Context) -> u64 {
    ctx.fonts(|f| f.galley_generation())
}

/// What a cached text owes to the pass it is drawn in: the fonts stay until
/// its end, and the missing characters are still looked for. False when
/// another thread changed the fonts since `generation`: the text is stale.
fn reuse(ctx: &Context, generation: u64, new_pass: bool) -> bool {
    let same = ctx.fonts_mut(|f| {
        let same = f.galley_generation() == generation;
        if same {
            f.mark_used();
        }
        same
    });
    if same && new_pass {
        find_missing(ctx);
    }
    same
}

fn exact_y_scale(ppp: f32) -> bool {
    ppp == 1.0 || ppp == 2.0
}

fn family_hash(family: &Arc<str>) -> u64 {
    static UI_HASH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ui = ui_stack_arc();
    if Arc::ptr_eq(family, ui) {
        return *UI_HASH.get_or_init(|| {
            let mut h = FastHash::new();
            ui.as_ref().hash(&mut h);
            h.finish()
        });
    }
    let mut h = FastHash::new();
    family.as_ref().hash(&mut h);
    h.finish()
}

fn family_eq(a: &Arc<str>, b: &Arc<str>) -> bool {
    Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref()
}

fn layout_key_hash(
    text: &str,
    family: &Arc<str>,
    sig: &StyleSig,
    ppp_bits: u32,
    avail_bits: u32,
    left_bits: u32,
    top_key: u32,
) -> u64 {
    let mut h = FastHash::new();
    text.hash(&mut h);
    h.write_u64(family_hash(family));
    sig.hash(&mut h);
    ppp_bits.hash(&mut h);
    avail_bits.hash(&mut h);
    left_bits.hash(&mut h);
    top_key.hash(&mut h);
    h.finish()
}

fn measure_key_hash(text: &str, family: &Arc<str>, sig: &MeasureSig, ppp_bits: u32) -> u64 {
    let mut h = FastHash::new();
    text.hash(&mut h);
    h.write_u64(family_hash(family));
    sig.hash(&mut h);
    ppp_bits.hash(&mut h);
    h.finish()
}

/// Lays `text` out in `rect`: its top is the top of the first line box, its
/// left and width the containing block (for wrapping, alignment and the
/// ellipsis). `None` while the style's faces are not loaded yet (the first
/// frame that uses a new face): a repaint is requested.
///
/// Under a [`transform`], the metrics and the lines stay those of the
/// layout and the galley is laid out again at the transformed size where
/// the transform puts it: Skia rasterizes glyphs at their device size (a
/// stretched atlas glyph blurs), on baselines mapped from the layout's and
/// rounded.
pub fn layout(ctx: &Context, text: &str, style: &TextStyle, rect: Rect) -> Option<TextLayout> {
    let ppp = ctx.pixels_per_point();
    let (cache, active_transform) = cache_and_transform(ctx);
    let mut laid = layout_at_cached(ctx, &cache, text, style, rect, ppp)?;
    let Some(t) = active_transform.filter(|t| *t != egui::emath::TSTransform::IDENTITY) else {
        return Some(laid);
    };
    let baselines: Vec<f32> = (0..laid.lines)
        .map(|i| {
            // Blink rounds the text box's top where it is laid out ("to
            // ensure consistent line heights"), the transform maps that.
            let device = layout_unit(rect.top() * ppp)
                + layout_unit((laid.line_box.baseline + i as f32 * laid.line_box.height) * ppp);
            t.translation.y + t.scaling * snap(device) / ppp
        })
        .collect();
    let mut drawn_style = style.scaled(t.scaling);
    // The lines as laid out, ellipsis included: rounding at the new size
    // must not wrap or cut them again. Lines that cannot be read back from
    // their glyphs are wrapped and cut from the text again.
    let lines: Option<String> = match laid.galley.rows.as_slice() {
        [_] if !laid.galley.elided => Some(text.to_owned()),
        rows => spelled(&laid.galley, &style.transformed(text)).then(|| {
            let line = |r: &PlacedRow| r.row.glyphs.iter().map(|g| g.chr).collect::<String>();
            rows.iter().map(line).collect::<Vec<_>>().join("\n")
        }),
    };
    if lines.is_some() {
        drawn_style.nowrap = true;
        drawn_style.ellipsis = false;
        drawn_style.overflow_anywhere = false;
    }
    let drawn = layout_at(
        ctx,
        lines.as_deref().unwrap_or(text),
        &drawn_style,
        t.mul_rect(rect),
        Some(&baselines),
        ppp,
    )?;
    laid.galley = drawn.galley;
    laid.pos = drawn.pos;
    Some(laid)
}

fn layout_at_cached(
    ctx: &Context,
    cache: &SharedTextCache,
    text: &str,
    style: &TextStyle,
    rect: Rect,
    ppp: f32,
) -> Option<TextLayout> {
    let avail = if rect.width().is_finite() && rect.width() > 0.0 {
        rect.width()
    } else {
        f32::INFINITY
    };
    let sig = StyleSig::of(style);
    let ppp_bits = f32_bits(ppp);
    let avail_bits = f32_bits(avail);
    let left_bits = f32_bits(rect.left());
    let rel_y = exact_y_scale(ppp);
    let top_px = rect.top() * ppp;
    let top_floor = top_px.floor();
    let top_key = if rel_y {
        f32_bits(layout_unit(top_px) - top_floor)
    } else {
        f32_bits(rect.top())
    };
    let hash = layout_key_hash(
        text,
        &style.family,
        &sig,
        ppp_bits,
        avail_bits,
        left_bits,
        top_key,
    );
    let pass = ctx.cumulative_pass_nr();
    let fonts = generation(ctx);
    let (hit, new_pass) = {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.sync_fonts(fonts);
        let new_pass = guard.begin_pass(pass);
        let hit = guard.layouts.get_mut(&hash).and_then(|entry| {
            if entry.sig == sig
                && entry.ppp_bits == ppp_bits
                && entry.avail_bits == avail_bits
                && entry.left_bits == left_bits
                && entry.top_key == top_key
                && entry.text == text
                && family_eq(&entry.family, &style.family)
            {
                entry.last_pass = pass;
                let mut laid = entry.layout.clone();
                if rel_y {
                    laid.pos.y = top_floor / ppp;
                }
                Some(laid)
            } else {
                None
            }
        });
        (hit, new_pass)
    };
    if let Some(laid) = hit.filter(|_| reuse(ctx, fonts, new_pass)) {
        return Some(laid);
    }
    let laid = layout_at(ctx, text, style, rect, None, ppp)?;
    if text.len() > MAX_CACHED_TEXT {
        return Some(laid);
    }
    let fonts = generation(ctx);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.sync_fonts(fonts);
    guard.layouts.insert(
        hash,
        LayoutEntry {
            text: text.to_owned(),
            family: Arc::clone(&style.family),
            sig,
            ppp_bits,
            avail_bits,
            left_bits,
            top_key,
            layout: laid.clone(),
            last_pass: pass,
        },
    );
    Some(laid)
}

/// [`layout`] without the transform. `baselines`: where each line's
/// baseline goes, in points, instead of the line boxes'.
fn layout_at(
    ctx: &Context,
    text: &str,
    style: &TextStyle,
    rect: Rect,
    baselines: Option<&[f32]>,
    ppp: f32,
) -> Option<TextLayout> {
    let _span = crate::bench::span("text");
    let resolved = resolve(ctx, &style.family, style.weight, style.size * ppp)?;
    let bound = ctx.fonts(|f| f.definitions().families.contains_key(&resolved.family));
    if !bound {
        ctx.request_repaint();
        return None;
    }
    let text = style.transformed(text);
    let ascii = text.is_ascii();
    // The CJK faces join every family: this frame's families do not have
    // them yet, so draw nothing rather than tofu (like any face not bound).
    if !ascii && text.chars().any(needs_cjk_faces) && need_cjk(ctx) {
        ctx.request_repaint();
        return None;
    }
    // Symbols no face of the stack has go to Chromium's per-block fallback
    // faces: one family per kind, the stack's faces first.
    let (fallback_families, has_fallback) = if ascii {
        (Default::default(), false)
    } else {
        bound_fallback_families(ctx, style, &text, ppp)?
    };
    let family_of = |kind: Fallback| {
        kind.slot()
            .and_then(|slot| fallback_families[slot].clone())
            .unwrap_or_else(|| resolved.family.clone())
    };
    let line_box = LineBox::new(&resolved.metrics, style.size, style.line_height, ppp);
    let avail = if rect.width().is_finite() && rect.width() > 0.0 {
        rect.width()
    } else {
        f32::INFINITY
    };
    let job_for = |text: &str, lead: f32| {
        let mut job = LayoutJob::default();
        let format = |kind: Fallback| TextFormat {
            font_id: FontId::new(style.size, family_of(kind)),
            extra_letter_spacing: style.letter_spacing,
            line_height: Some(line_box.height),
            color: style.color,
            valign: Align::TOP,
            ..Default::default()
        };
        if !has_fallback {
            job.append(text, lead, format(Fallback::None));
        } else {
            // One section per run of a fallback kind.
            let mut start = 0;
            let mut cur_lead = lead;
            let mut cur_kind: Option<Fallback> = None;
            for_each_fallback(text, |i, k| match cur_kind {
                None => cur_kind = Some(k),
                Some(prev) if prev != k => {
                    job.append(&text[start..i], cur_lead, format(prev));
                    start = i;
                    cur_lead = 0.0;
                    cur_kind = Some(k);
                }
                _ => {}
            });
            job.append(
                &text[start..],
                cur_lead,
                format(cur_kind.unwrap_or(Fallback::None)),
            );
        }
        if style.tabular_nums {
            job.font_features.push((*b"tnum", 1));
        }
        // egui pads the wrap width by half a point for its rounded sizes;
        // Blink wraps once the line, ceiled to a LayoutUnit (1/64 device
        // px), is wider than its box: a box sized to its text keeps it.
        job.round_output_to_gui = false;
        let fit = avail + lead + 1.0 / 64.0 / ppp;
        job.wrap = match (style.nowrap, style.ellipsis) {
            (true, true) => TextWrapping::truncate_at_width(avail + lead),
            (true, false) => TextWrapping::no_max_width(),
            (false, _) => TextWrapping::wrap_at_width(fit),
        };
        // Without a space, every character is a break opportunity; with
        // spaces egui still prefers them, and only an overlong word differs.
        if style.overflow_anywhere && !text.contains(char::is_whitespace) {
            job.wrap.break_anywhere = true;
        }
        job
    };
    let job = |lead: f32| job_for(&text, lead);
    // A row laid out again on its own, from `lead` points.
    let alone = |glyphs: &[Glyph], lead: f32| {
        let line: String = glyphs.iter().map(|glyph| glyph.chr).collect();
        let mut single = job_for(&line, lead);
        single.wrap = TextWrapping::no_max_width();
        let alone = ctx.fonts_mut(|f| f.layout_job(single));
        alone.rows.first().map(|first| first.row.clone())
    };
    // Blink aligns in LayoutUnits (1/64 device px): the box as laid out, the
    // line ceiled, no negative slack, the centre's half rounded down.
    let offset = |w: f32| {
        let units = |v: f32| (v * ppp * 64.0).round();
        let line = crate::ui::snap::content_width(w, ppp);
        let slack = (units(avail) - units(line)).max(0.0);
        match style.align {
            TextAlign::Left => 0.0,
            TextAlign::Center if avail.is_finite() => (slack / 2.0).floor() / 64.0 / ppp,
            TextAlign::Right if avail.is_finite() => slack / 64.0 / ppp,
            _ => 0.0,
        }
    };

    let mut galley = ctx.fonts_mut(|f| f.layout_job(job(0.0)));
    find_missing(ctx);
    // Rows that do not spell the text stay as egui drew them, their starts
    // on whole pixels.
    let readable = galley.rows.len() == 1 || spelled(&galley, &text);
    // A wrapped line starts on the device grid in Blink, but egui keeps the
    // sub-pixel phase its glyphs had in the paragraph: each line after the
    // first is laid out again on its own.
    if galley.rows.len() > 1 && readable {
        let g = Arc::make_mut(&mut galley);
        for placed in g.rows.iter_mut().skip(1) {
            if let Some(row) = alone(&placed.row.glyphs, 0.0) {
                placed.row = row;
            }
        }
    }
    // A line that ends at a wrap drops its trailing spaces (they hang past
    // the box and do not count for `text-align`, CSS Text 3 4.1.3).
    let last = galley.rows.len().saturating_sub(1);
    let widths: Vec<f32> = galley
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| line_width(&r.row.glyphs, i < last, style.letter_spacing))
        .collect();
    // The fractional part of each line's device x goes into its layout
    // (leading space), so glyphs land on the same quarter pixels as Skia's:
    // Blink keeps a line's sub-pixel start, wrapped or not.
    let mut lead = 0.0;
    let mut leads = vec![0.0; galley.rows.len()];
    // An item starts on a `LayoutUnit`; a word inside one keeps the float
    // pen of the shaper.
    let start = |x: f32| if style.mid_item { x } else { layout_unit(x) };
    let origin_x = if galley.rows.len() == 1 {
        // A line too long for its box is start-aligned (CSS Text 3,
        // `text-align`), the ellipsis cut included.
        let shift = if galley.elided {
            0.0
        } else {
            offset(widths[0])
        };
        let x = start((rect.left() + shift) * ppp);
        let xi = (x + 1e-3).floor();
        let frac = x - xi;
        if frac > 1e-3 {
            lead = frac;
            galley = ctx.fonts_mut(|f| f.layout_job(job(lead_points(frac, ppp))));
        }
        leads[0] = lead;
        xi / ppp
    } else {
        let origin = (rect.left() * ppp).floor() / ppp;
        let g = Arc::make_mut(&mut galley);
        for (i, placed) in g.rows.iter_mut().enumerate() {
            let x = start((rect.left() + offset(widths[i])) * ppp);
            let xi = (x + 1e-3).floor();
            let frac = x - xi;
            if frac > 1e-3 && readable {
                if let Some(row) = alone(&placed.row.glyphs, lead_points(frac, ppp)) {
                    placed.row = row;
                    leads[i] = frac;
                }
            }
            placed.pos.x = xi / ppp - origin;
        }
        origin
    };
    let origin_y = (rect.top() * ppp).floor() / ppp;
    let lines = galley.rows.len();

    let g = Arc::make_mut(&mut galley);
    let mut bounds = Rect::NOTHING;
    for (i, placed) in g.rows.iter_mut().enumerate() {
        // In LayoutUnits (1/64 device px), so that a line box scaled back
        // from CSS px lands exactly where Blink put it.
        let baseline = match baselines.and_then(|b| b.get(i)) {
            Some(b) => b * ppp,
            None => {
                layout_unit(rect.top() * ppp)
                    + layout_unit((line_box.baseline + i as f32 * line_box.height) * ppp)
            }
        };
        let target = snap(baseline) / ppp - origin_y - placed.pos.y;
        let row = Arc::make_mut(&mut placed.row);
        place_glyphs(row, target, leads[i], style.letter_spacing, ppp);
        row.visuals.mesh_bounds = row.visuals.mesh.calc_bounds();
        bounds = bounds.union(row.visuals.mesh_bounds.translate(placed.pos.to_vec2()));
    }
    g.mesh_bounds = bounds;
    let width = widths.iter().copied().fold(0.0, f32::max);
    g.rect = Rect::from_min_size(Pos2::ZERO, vec2(width, lines as f32 * line_box.height));

    Some(TextLayout {
        galley,
        pos: pos2(origin_x, origin_y),
        width,
        height: lines as f32 * line_box.height,
        line_box,
        lines,
    })
}

/// [`layout`] then paint.
pub fn paint(painter: &Painter, rect: Rect, text: &str, style: &TextStyle) -> Option<TextLayout> {
    let laid = layout(painter.ctx(), text, style, rect)?;
    laid.paint(painter);
    Some(laid)
}

/// A line's sub-pixel start in points such that epaint's pen, which
/// multiplies it back by `ppp`, starts exactly at `frac` device px: a pen
/// one ulp short puts a glyph that Blink lands on a bin boundary (an
/// eighth of a pixel) in the bin below.
fn lead_points(frac: f32, ppp: f32) -> f32 {
    let lead = frac / ppp;
    [
        lead,
        f32::from_bits(lead.to_bits() + 1),
        f32::from_bits(lead.to_bits() - 1),
    ]
    .into_iter()
    .find(|l| l * ppp == frac)
    .unwrap_or(lead)
}

/// Width of `text` in CSS px, as an inline box of this style.
pub fn measure(ctx: &Context, text: &str, style: &TextStyle) -> Option<f32> {
    let ppp = ctx.pixels_per_point();
    let cache = shared_cache(ctx);
    let sig = MeasureSig::of(style);
    let ppp_bits = f32_bits(ppp);
    let hash = measure_key_hash(text, &style.family, &sig, ppp_bits);
    let pass = ctx.cumulative_pass_nr();
    let fonts = generation(ctx);
    let (hit, new_pass) = {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.sync_fonts(fonts);
        let new_pass = guard.begin_pass(pass);
        let hit = guard.measures.get_mut(&hash).and_then(|entry| {
            if entry.sig == sig
                && entry.ppp_bits == ppp_bits
                && entry.text == text
                && family_eq(&entry.family, &style.family)
            {
                entry.last_pass = pass;
                Some(entry.width)
            } else {
                None
            }
        });
        (hit, new_pass)
    };
    if let Some(width) = hit.filter(|_| reuse(ctx, fonts, new_pass)) {
        return Some(width);
    }
    let width = measure_uncached(ctx, text, style, ppp)?;
    if text.len() > MAX_CACHED_TEXT {
        return Some(width);
    }
    let fonts = generation(ctx);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.sync_fonts(fonts);
    guard.measures.insert(
        hash,
        MeasureEntry {
            text: text.to_owned(),
            family: Arc::clone(&style.family),
            sig,
            ppp_bits,
            width,
            last_pass: pass,
        },
    );
    Some(width)
}

fn measure_uncached(ctx: &Context, text: &str, style: &TextStyle, ppp: f32) -> Option<f32> {
    if text.contains('\n') {
        let mut s = style.clone();
        s.nowrap = true;
        s.ellipsis = false;
        s.align = TextAlign::Left;
        return layout_at(
            ctx,
            text,
            &s,
            Rect::from_min_size(Pos2::ZERO, vec2(f32::INFINITY, 0.0)),
            None,
            ppp,
        )
        .map(|l| l.width);
    }
    let _span = crate::bench::span("text");
    let resolved = resolve(ctx, &style.family, style.weight, style.size * ppp)?;
    let bound = ctx.fonts(|f| f.definitions().families.contains_key(&resolved.family));
    if !bound {
        ctx.request_repaint();
        return None;
    }
    let text = style.transformed(text);
    let ascii = text.is_ascii();
    if !ascii && text.chars().any(needs_cjk_faces) && need_cjk(ctx) {
        ctx.request_repaint();
        return None;
    }
    let (fallback_families, has_fallback) = if ascii {
        (Default::default(), false)
    } else {
        bound_fallback_families(ctx, style, &text, ppp)?
    };
    let family_of = |kind: Fallback| {
        kind.slot()
            .and_then(|slot| fallback_families[slot].clone())
            .unwrap_or_else(|| resolved.family.clone())
    };
    let line_box = LineBox::new(&resolved.metrics, style.size, style.line_height, ppp);
    let mut job = LayoutJob::default();
    let format = |kind: Fallback| TextFormat {
        font_id: FontId::new(style.size, family_of(kind)),
        extra_letter_spacing: style.letter_spacing,
        line_height: Some(line_box.height),
        color: Color32::WHITE,
        valign: Align::TOP,
        ..Default::default()
    };
    if !has_fallback {
        job.append(&text, 0.0, format(Fallback::None));
    } else {
        let mut start = 0;
        let mut cur_kind: Option<Fallback> = None;
        for_each_fallback(&text, |i, k| match cur_kind {
            None => cur_kind = Some(k),
            Some(prev) if prev != k => {
                job.append(&text[start..i], 0.0, format(prev));
                start = i;
                cur_kind = Some(k);
            }
            _ => {}
        });
        job.append(
            &text[start..],
            0.0,
            format(cur_kind.unwrap_or(Fallback::None)),
        );
    }
    if style.tabular_nums {
        job.font_features.push((*b"tnum", 1));
    }
    job.round_output_to_gui = false;
    job.wrap = TextWrapping::no_max_width();
    let galley = ctx.fonts_mut(|f| f.layout_job(job));
    find_missing(ctx);
    let width = galley
        .rows
        .first()
        .map_or(0.0, |r| row_width(&r.row.glyphs, style.letter_spacing));
    Some(width)
}

/// The x of every character boundary of `text` as an inline box of this
/// style, in CSS px from its start: the pen before each glyph, then the
/// box's width.
pub fn offsets(ctx: &Context, text: &str, style: &TextStyle) -> Option<Vec<f32>> {
    let mut style = style.clone();
    style.nowrap = true;
    style.ellipsis = false;
    style.align = TextAlign::Left;
    let ppp = ctx.pixels_per_point();
    let cache = shared_cache(ctx);
    let laid = layout_at_cached(
        ctx,
        &cache,
        text,
        &style,
        Rect::from_min_size(Pos2::ZERO, vec2(f32::INFINITY, 0.0)),
        ppp,
    )?;
    let glyphs: Vec<&egui::epaint::text::Glyph> = laid
        .galley
        .rows
        .iter()
        .flat_map(|r| r.row.glyphs.iter())
        .collect();
    let start = glyphs.first().map_or(0.0, |g| g.pos.x);
    let pens: Vec<(char, f32)> = glyphs.iter().map(|g| (g.chr, g.pos.x - start)).collect();
    Some(char_offsets(text, &pens, laid.width))
}

/// The pen before each character of `text` then `width`, from the glyphs in
/// order (character, pen). Linear: a field holds whatever the user pastes.
/// Glyphs and characters usually pair one to one; where they do not (a
/// combining mark no face has is dropped, a cluster drawn with several
/// glyphs, a case mapping that changes the length) they are paired by
/// character: a glyph repeating the previous character belongs to it, and
/// a character without a glyph sits where the next glyph starts.
pub(super) fn char_offsets(text: &str, glyphs: &[(char, f32)], width: f32) -> Vec<f32> {
    let n = text.chars().count();
    if glyphs.len() == n {
        let mut out: Vec<f32> = glyphs.iter().map(|g| g.1).collect();
        out.push(width);
        return out;
    }
    // Whether glyph character `g` draws (part of) text character `c`.
    let same =
        |g: char, c: char| g == c || c.to_uppercase().chain(c.to_lowercase()).any(|m| m == g);
    let pen = |i: usize| glyphs.get(i).map_or(width, |g| g.1);
    let mut out = Vec::with_capacity(n + 1);
    let mut next = 0;
    let mut prev = None;
    for c in text.chars() {
        while next < glyphs.len()
            && !same(glyphs[next].0, c)
            && prev.is_some_and(|p| same(glyphs[next].0, p))
        {
            next += 1;
        }
        out.push(pen(next));
        if next < glyphs.len() && same(glyphs[next].0, c) {
            next += 1;
        }
        prev = Some(c);
    }
    out.push(width);
    out
}

/// Whether the faces of `style` are bound in the current frame.
pub fn ready(ctx: &Context, style: &TextStyle) -> bool {
    resolve(
        ctx,
        &style.family,
        style.weight,
        style.size * ctx.pixels_per_point(),
    )
    .is_some_and(|r| ctx.fonts(|f| f.definitions().families.contains_key(&r.family)))
}

/// The fallback family of each kind `text` needs, by slot, and whether any
/// slot was needed; `None` (and a repaint) while one is not bound to the fonts
/// yet.
fn bound_fallback_families(
    ctx: &Context,
    style: &TextStyle,
    text: &str,
    ppp: f32,
) -> Option<([Option<FontFamily>; Fallback::SLOTS], bool)> {
    let mut needed = [None; Fallback::SLOTS];
    let mut any = false;
    for_each_fallback(text, |_, kind| {
        if let Some(slot) = kind.slot() {
            needed[slot] = Some(kind);
            any = true;
        }
    });
    if !any {
        return Some((Default::default(), false));
    }
    let mut families: [Option<FontFamily>; Fallback::SLOTS] = Default::default();
    for (slot, kind) in needed.into_iter().enumerate() {
        let Some(kind) = kind else {
            continue;
        };
        let family = resolve_fallback(ctx, &style.family, style.weight, style.size * ppp, kind)?;
        if !ctx.fonts(|f| f.definitions().families.contains_key(&family)) {
            ctx.request_repaint();
            return None;
        }
        families[slot] = Some(family);
    }
    Some((families, true))
}

/// Whether the rows' glyphs read as `text`, character after character, so
/// that a row can be laid out again from them. A shaped script breaks it: an
/// Indic vowel sign is drawn before its letter, an Arabic word from the
/// right.
fn spelled(galley: &Galley, text: &str) -> bool {
    // A line break has no glyph, and the ellipsis stands for the rest.
    let mut source = text.chars().filter(|c| *c != '\n');
    let glyphs = galley.rows.iter().flat_map(|r| &r.row.glyphs);
    let kept = glyphs
        .clone()
        .count()
        .saturating_sub(usize::from(galley.elided));
    glyphs.take(kept).all(|g| source.next() == Some(g.chr))
        && (galley.elided || source.next().is_none())
}

/// A line's width for `text-align`: a line that ends at a wrap drops its
/// trailing spaces.
fn line_width(glyphs: &[Glyph], wraps: bool, spacing: f32) -> f32 {
    let hanging = if wraps {
        glyphs
            .iter()
            .rev()
            .take_while(|g| g.chr.is_whitespace())
            .count()
    } else {
        0
    };
    row_width(&glyphs[..glyphs.len() - hanging], spacing)
}

/// Puts a row's glyphs on the baseline `target` (points from the row's
/// top), their quads with them. The pen runs in device px from `lead`:
/// egui puts every CJK glyph on a whole pixel (no sub-pixel bins for
/// them), Skia on a quarter pixel like the rest. On Windows, where faces
/// carry a rasterizer, the vendored epaint bins them already.
fn place_glyphs(row: &mut Row, target: f32, lead: f32, spacing: f32, ppp: f32) {
    let bin_han = !cfg!(windows);
    let mut pen = lead;
    for (k, glyph) in row.glyphs.iter_mut().enumerate() {
        if k > 0 {
            pen += spacing * ppp;
        }
        let exact = pen;
        pen += glyph.advance_width * ppp;
        let dx = if bin_han && glyph.chr >= '\u{2E80}' && is_han(glyph.chr) {
            ((exact * 4.0).round() / 4.0 - glyph.pos.x * ppp) / ppp
        } else {
            0.0
        };
        let dy = target - glyph.pos.y;
        glyph.pos.y = target;
        if (dx == 0.0 && dy == 0.0) || glyph.uv_rect.is_nothing() {
            continue;
        }
        let first = glyph.first_vertex as usize;
        if let Some(quad) = row.visuals.mesh.vertices.get_mut(first..first + 4) {
            for v in quad {
                v.pos += vec2(dx, dy);
            }
        }
    }
}

/// Advances of a row plus the letter spacing after each character.
fn row_width(glyphs: &[Glyph], spacing: f32) -> f32 {
    glyphs.iter().map(|g| g.advance_width + spacing).sum()
}

/// Skia rounds glyph origins with `floor(v + 0.5)`: a baseline at x.5 device
/// px goes down the page.
fn snap(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// Blink's LayoutUnit precision, 1/64 device px.
fn layout_unit(v: f32) -> f32 {
    (v * 64.0).round() / 64.0
}
