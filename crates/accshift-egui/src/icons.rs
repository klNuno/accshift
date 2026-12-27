//! Pre-parsed vector icons of the UI, built from SVG at compile time by
//! `build_icons.rs`. Monochrome icons are drawn in white so a tint gives the
//! final colour.

/// A pre-parsed vector icon built from SVG at compile time.
#[derive(Clone, Copy)]
pub struct Icon {
    pub(crate) data: &'static IconData,
}

impl Icon {
    /// Stable pointer identity for the texture cache key.
    #[inline]
    pub(crate) fn cache_key(self) -> usize {
        self.data as *const IconData as usize
    }
}

pub(crate) struct IconData {
    /// SVG canvas size (`usvg::Tree::size()`), width and height.
    pub view: [f32; 2],
    /// Drawing operations in `resvg` order.
    pub ops: &'static [Op],
}

pub(crate) struct PathData {
    /// Path verbs: 0 = Move, 1 = Line, 2 = Quad, 3 = Cubic, 4 = Close.
    pub verbs: &'static [u8],
    /// Flat (x, y) pairs matching `verbs`.
    pub coords: &'static [f32],
}

pub(crate) struct StrokeStyle {
    pub width: f32,
    pub miter_limit: f32,
    pub line_cap: tiny_skia::LineCap,
    pub line_join: tiny_skia::LineJoin,
    pub dash: Option<(&'static [f32], f32)>,
}

#[allow(dead_code)]
pub(crate) enum Op {
    /// Non-isolated group with a non-identity transform (`pre_concat`).
    Group {
        transform: tiny_skia::Transform,
        ops: &'static [Op],
    },
    /// Isolated group (group opacity and/or blend mode), matching `resvg`.
    Layer {
        transform: tiny_skia::Transform,
        bbox: [f32; 4],
        opacity: f32,
        blend_mode: tiny_skia::BlendMode,
        ops: &'static [Op],
    },
    Fill {
        path: &'static PathData,
        color: [u8; 4],
        rule: tiny_skia::FillRule,
        anti_alias: bool,
    },
    Stroke {
        path: &'static PathData,
        color: [u8; 4],
        style: StrokeStyle,
        anti_alias: bool,
    },
}

/// FNV-1a 64-bit hash, matching `build_icons.rs`.
pub(crate) const fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    h
}

include!(concat!(env!("OUT_DIR"), "/icons_gen.rs"));
