//! Primitives rasterized once and kept while they show, wherever they move.
//!
//! Local change (accshift): the cache knew a primitive by its place, so a
//! scroll rasterized the whole page again on every frame. One that moves by
//! whole pixels now keeps its pixels ([`CachedPrimitive::shift_to`]), and what a clip
//! cuts of it is drawn ahead once it moves ([`Outline::window`]).

use alloc::{vec, vec::Vec};
use core::hash::{Hash, Hasher};
use core::ops::Range;

use egui::{Mesh, Rect, Vec2, vec2};

use crate::{TILE_SIZE, color::AvailableImpl, color::SelectedImpl, dispatch_simd_impl};

/// The side of a [`Cell`] in pixels.
const CELL: usize = 16;

/// How far past what shows of it a moving primitive is drawn, in pixels.
const AHEAD: isize = 256;

/// The largest side the rasterizer draws finely: a larger one gets a quarter
/// of a pixel instead of 1/256.
pub(crate) const FINE: usize = 4096;

/// The most two vertices may differ by to draw the same pixels: half the
/// rasterizer's own step.
const SAME: f32 = 1.0 / 512.0;

/// The most their places in a texture may: a picture's corners get theirs
/// from where it stands, to the last bits of an `f32`.
const SAME_UV: f32 = 1.0 / (1 << 17) as f32;

/// What a square of a primitive's pixels holds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cell {
    Empty,
    /// One colour all over: painted without reading its pixels, which most of
    /// a card's are.
    Flat([u8; 4]),
    Mixed,
    Opaque,
}

impl Cell {
    fn is_opaque(self) -> bool {
        matches!(self, Cell::Opaque | Cell::Flat([_, _, _, 0xFF]))
    }
}

/// A rectangle of whole pixels, its end excluded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PxRect {
    pub min: [isize; 2],
    pub max: [isize; 2],
}

impl PxRect {
    pub fn size(&self) -> [usize; 2] {
        [0, 1].map(|i| (self.max[i] - self.min[i]).max(0) as usize)
    }

    pub fn area(&self) -> usize {
        let [w, h] = self.size();
        w * h
    }

    fn moved(&self, by: [isize; 2]) -> PxRect {
        PxRect {
            min: [self.min[0] + by[0], self.min[1] + by[1]],
            max: [self.max[0] + by[0], self.max[1] + by[1]],
        }
    }

    fn holds(&self, other: &PxRect) -> bool {
        (0..2).all(|i| self.min[i] <= other.min[i] && self.max[i] >= other.max[i])
    }

    /// The pixels in both, `None` without any.
    fn shared(&self, other: &PxRect) -> Option<PxRect> {
        let both = PxRect {
            min: [0, 1].map(|i| self.min[i].max(other.min[i])),
            max: [0, 1].map(|i| self.max[i].min(other.max[i])),
        };
        (both.area() > 0).then_some(both)
    }
}

/// What a mesh looks like whatever its place, and where it is.
#[derive(Clone, Copy)]
pub(crate) struct Outline {
    /// A hash of all that stays as it moves.
    pub key: u64,
    /// A hash of all it draws, its place included, at any scale.
    pub hash: u64,
    /// The box of its vertices, in points.
    min: Vec2,
    max: Vec2,
}

impl Outline {
    pub fn of(mesh: &Mesh, clip: &Rect) -> Outline {
        let pair = |a: f32, b: f32| u64::from(a.to_bits()) << 32 | u64::from(b.to_bits());
        let mut place = ahash::AHasher::default();
        place.write_u64(pair(clip.min.x, clip.min.y));
        place.write_u64(pair(clip.max.x, clip.max.y));
        let mut h = ahash::AHasher::default();
        mesh.texture_id.hash(&mut h);
        h.write_usize(mesh.vertices.len());
        for pair in mesh.indices.chunks(2) {
            h.write_u64(u64::from(pair[0]) << 32 | u64::from(pair.get(1).copied().unwrap_or(0)));
        }
        // Letters, told apart by their exact places in the font atlas.
        let exact = mesh.texture_id == egui::TextureId::default();
        let mut min = Vec2::splat(f32::MAX);
        let mut max = Vec2::splat(-f32::MAX);
        for v in &mesh.vertices {
            let uv = pair(v.uv.x, v.uv.y);
            if exact {
                h.write_u64(uv);
            } else {
                place.write_u64(uv);
            }
            h.write_u32(u32::from_le_bytes(v.color.to_array()));
            place.write_u64(pair(v.pos.x, v.pos.y));
            min = min.min(v.pos.to_vec2());
            max = max.max(v.pos.to_vec2());
        }
        let key = h.finish();
        place.write_u64(key);
        Outline {
            key,
            hash: place.finish(),
            min,
            max,
        }
    }

    /// The device pixels `clip`, in points, leaves of it.
    pub fn shown(&self, clip: &Rect, pixels_per_point: f32) -> Option<PxRect> {
        let min = (self.min * pixels_per_point).max(clip.min.to_vec2() * pixels_per_point);
        let max = (self.max * pixels_per_point).min(clip.max.to_vec2() * pixels_per_point);
        // The clip ends half a pixel past what it holds: the rasterizer
        // draws a pixel whose centre is inside.
        let side = |lo: f32, hi: f32| {
            let start = lo.floor() as isize;
            let end =
                (hi.ceil() as isize).min(start.saturating_add((hi - lo + 0.5).ceil() as isize));
            [start, end]
        };
        let ([x0, x1], [y0, y1]) = (side(min.x, max.x), side(min.y, max.y));
        (x1 > x0 && y1 > y0).then_some(PxRect {
            min: [x0, y0],
            max: [x1, y1],
        })
    }

    /// What to rasterize for `shown` to show: with `moving`, some of what the
    /// clip hides too, since the next frames uncover it.
    pub fn window(&self, shown: PxRect, pixels_per_point: f32, moving: bool) -> PxRect {
        if !moving {
            return shown;
        }
        let (min, max) = (self.min * pixels_per_point, self.max * pixels_per_point);
        let whole = PxRect {
            min: [min.x.floor() as isize, min.y.floor() as isize],
            max: [max.x.ceil() as isize, max.y.ceil() as isize],
        };
        let ahead = shown
            .size()
            .map(|n| AHEAD.min(FINE.saturating_sub(n) as isize / 2));
        PxRect {
            min: [0, 1].map(|i| {
                (shown.min[i] - ahead[i])
                    .max(whole.min[i])
                    .min(shown.min[i])
            }),
            max: [0, 1].map(|i| {
                (shown.max[i] + ahead[i])
                    .min(whole.max[i])
                    .max(shown.max[i])
            }),
        }
    }
}

/// The pixels of a mesh, as they land on the canvas.
pub(crate) struct CachedPrimitive {
    pub buffer: Vec<[u8; 4]>,
    size: [usize; 2],
    /// Where `buffer` lands, on the canvas or partly out of it.
    at: PxRect,
    /// What shows of it.
    shown: PxRect,
    /// [`Outline::key`] of its mesh.
    pub key: u64,
    /// The vertices of its mesh in device pixels, from `buffer`'s corner,
    /// and their places in its texture.
    points: Vec<[Vec2; 2]>,
    /// What each square of `buffer` holds, by rows.
    cells: Vec<Cell>,
    pub z_order: usize,
    pub seen_this_frame: bool,
    /// Drawn or moved this frame.
    pub changed_this_frame: bool,
    /// The canvas tiles it paints on.
    pub occupied_tiles: Vec<[u16; 2]>,
}

impl CachedPrimitive {
    /// The mesh of `outline` on `window`, not rasterized yet: draw it on
    /// `buffer`, then [`Self::finish`].
    pub fn new(
        mesh: &Mesh,
        outline: &Outline,
        pixels_per_point: f32,
        window: PxRect,
        shown: PxRect,
        z_order: usize,
    ) -> Self {
        let corner = vec2(window.min[0] as f32, window.min[1] as f32);
        let points = mesh.vertices.iter();
        CachedPrimitive {
            buffer: vec![[0; 4]; window.area()],
            size: window.size(),
            at: window,
            shown,
            key: outline.key,
            points: points
                .map(|v| [v.pos.to_vec2() * pixels_per_point - corner, v.uv.to_vec2()])
                .collect(),
            cells: Vec::new(),
            z_order,
            seen_this_frame: true,
            changed_this_frame: true,
            occupied_tiles: Vec::new(),
        }
    }

    /// Reads what was rasterized on `buffer`.
    pub fn finish(&mut self, tiles: [usize; 2]) {
        let [width, _] = self.size;
        self.cells.clear();
        for rows in self.buffer.chunks(width * CELL) {
            for x in (0..width).step_by(CELL) {
                let (mut any, mut all) = (0, u32::MAX);
                for row in rows.chunks(width) {
                    for px in &row[x..(x + CELL).min(width)] {
                        let px = u32::from_le_bytes(*px);
                        any |= px;
                        all &= px;
                    }
                }
                self.cells.push(match (any, all >> 24) {
                    (0, _) => Cell::Empty,
                    _ if any == all => Cell::Flat(all.to_le_bytes()),
                    (_, 0xFF) => Cell::Opaque,
                    _ => Cell::Mixed,
                });
            }
        }
        self.occupy(tiles);
    }

    /// The whole pixels `mesh` moved by since it was rasterized, `None` when
    /// it is another one or fell between two pixels.
    pub fn shift_to(&self, mesh: &Mesh, pixels_per_point: f32) -> Option<[isize; 2]> {
        if mesh.vertices.len() != self.points.len() {
            return None;
        }
        let first = mesh.vertices[0].pos.to_vec2() * pixels_per_point - self.points[0][0];
        let shift = first.round();
        let same = |(v, [at, uv]): (&egui::epaint::Vertex, &[Vec2; 2])| {
            let off = (v.pos.to_vec2() * pixels_per_point - shift - *at).abs();
            let uv = (v.uv.to_vec2() - *uv).abs();
            off.max_elem() <= SAME && uv.max_elem() <= SAME_UV
        };
        let mut both = mesh.vertices.iter().zip(&self.points);
        both.all(same).then(|| {
            [
                shift.x as isize - self.at.min[0],
                shift.y as isize - self.at.min[1],
            ]
        })
    }

    /// Whether it holds the pixels of `shown` once moved by `shift`.
    pub fn holds(&self, shown: &PxRect, shift: [isize; 2]) -> bool {
        self.at.moved(shift).holds(shown)
    }

    /// Moves it by `shift`, `shown` of it showing. Whether that changes what
    /// it paints.
    pub fn place(&mut self, shown: PxRect, shift: [isize; 2], tiles: [usize; 2]) -> bool {
        let still = shift == [0; 2] && shown == self.shown;
        self.at = self.at.moved(shift);
        self.shown = shown;
        if !still {
            self.occupy(tiles);
        }
        !still
    }

    /// Lists the tiles that get a pixel of it.
    pub fn occupy(&mut self, tiles: [usize; 2]) {
        self.occupied_tiles.clear();
        let tile = TILE_SIZE as isize;
        let canvas = PxRect {
            min: [0; 2],
            max: tiles.map(|n| n as isize * tile),
        };
        let Some(on) = self.shown.shared(&canvas) else {
            return;
        };
        for y in on.min[1] / tile..(on.max[1] + tile - 1) / tile {
            for x in on.min[0] / tile..(on.max[0] + tile - 1) / tile {
                let square = PxRect {
                    min: [x * tile, y * tile],
                    max: [(x + 1) * tile, (y + 1) * tile],
                };
                if on.shared(&square).is_some_and(|part| self.paints(&part)) {
                    self.occupied_tiles.push([x as u16, y as u16]);
                }
            }
        }
    }

    /// The columns and rows of `buffer` that land on `part` of the canvas.
    fn local(&self, part: &PxRect) -> [Range<usize>; 2] {
        [0, 1].map(|i| {
            (part.min[i] - self.at.min[i]) as usize..(part.max[i] - self.at.min[i]) as usize
        })
    }

    /// Whether a pixel of it lands on `part`, which it holds.
    fn paints(&self, part: &PxRect) -> bool {
        let [xs, ys] = self.local(part);
        let width = self.size[0];
        let columns = width.div_ceil(CELL);
        cells_of(&ys).any(|(cy, rows)| {
            cells_of(&xs).any(|(cx, span)| {
                let whole = |r: &Range<usize>, n: usize| r.len() == CELL || r.end == n;
                match self.cells[cy * columns + cx] {
                    Cell::Empty => false,
                    Cell::Flat(_) => true,
                    _ if span.start % CELL == 0
                        && rows.start % CELL == 0
                        && whole(&span, width)
                        && whole(&rows, self.size[1]) =>
                    {
                        true
                    }
                    _ => rows.clone().any(|y| {
                        let row = &self.buffer[y * width + span.start..y * width + span.end];
                        row.iter().any(|px| *px != [0; 4])
                    }),
                }
            })
        })
    }

    /// Whether it hides all that lies under it on `area`.
    fn covers(&self, area: &PxRect) -> bool {
        if !self.shown.holds(area) {
            return false;
        }
        let [xs, ys] = self.local(area);
        let columns = self.size[0].div_ceil(CELL);
        cells_of(&ys)
            .all(|(cy, _)| cells_of(&xs).all(|(cx, _)| self.cells[cy * columns + cx].is_opaque()))
    }

    /// Blends what shows of it in `area` over `rows`, the canvas rows from
    /// `top` on, `width` pixels each.
    fn land(
        &self,
        simd_impl: impl SelectedImpl,
        rows: &mut [[u8; 4]],
        width: usize,
        top: usize,
        area: &PxRect,
    ) {
        let Some(part) = self.shown.shared(area) else {
            return;
        };
        let [xs, ys] = self.local(&part);
        let columns = self.size[0].div_ceil(CELL);
        let (left, first) = (part.min[0] as usize, part.min[1] as usize - top);
        for (cy, lines) in cells_of(&ys) {
            let row = &self.cells[cy * columns..(cy + 1) * columns];
            let mut spans = cells_of(&xs).peekable();
            while let Some((cx, mut span)) = spans.next() {
                let kind = row[cx];
                // The squares next to it that hold the same.
                while let Some((_, more)) = spans.next_if(|(next, _)| row[*next] == kind) {
                    span.end = more.end;
                }
                if kind == Cell::Empty {
                    continue;
                }
                for y in lines.clone() {
                    let src = &self.buffer[y * self.size[0] + span.start..][..span.len()];
                    let to = (first + y - ys.start) * width + left + span.start - xs.start;
                    let dst = &mut rows[to..to + span.len()];
                    match kind {
                        Cell::Flat(color) if color[3] == 0xFF => dst.fill(color),
                        Cell::Flat(color) => simd_impl.egui_blend_u8_slice_one_src(color, dst),
                        Cell::Opaque => dst.copy_from_slice(src),
                        _ => simd_impl.egui_blend_u8_slice(src, dst),
                    }
                }
            }
        }
    }

    /// Its pixels and where they show, as one number.
    pub fn fingerprint(&self) -> u64 {
        let mut h = ahash::AHasher::default();
        h.write_u64(self.key);
        for v in [self.at, self.shown] {
            for n in v.min.into_iter().chain(v.max) {
                h.write_isize(n);
            }
        }
        h.finish()
    }
}

/// The squares `span` runs over, each with its part of it.
fn cells_of(span: &Range<usize>) -> impl Iterator<Item = (usize, Range<usize>)> {
    let Range { start, end } = *span;
    (start / CELL..end.div_ceil(CELL))
        .map(move |c| (c, (c * CELL).max(start)..((c + 1) * CELL).min(end)))
}

/// Draws `prims`, in paint order, over transparent on the columns `xs` and
/// the canvas rows `ys` of `rows`, which starts at the canvas row `top`.
pub(crate) fn composite(
    simd_impl: AvailableImpl,
    prims: &[&CachedPrimitive],
    rows: &mut [[u8; 4]],
    width: usize,
    top: usize,
    xs: Range<usize>,
    ys: Range<usize>,
) {
    let area = PxRect {
        min: [xs.start as isize, ys.start as isize],
        max: [xs.end as isize, ys.end as isize],
    };
    if area.area() == 0 {
        return;
    }
    // What hides all the rest starts the frame.
    let base = prims.iter().rposition(|p| p.covers(&area));
    if base.is_none() {
        for y in ys {
            let row = (y - top) * width;
            rows[row + xs.start..row + xs.end].fill([0; 4]);
        }
    }
    dispatch_simd_impl!(simd_impl, |simd_impl| {
        for prim in &prims[base.unwrap_or(0)..] {
            prim.land(simd_impl, rows, width, top, &area);
        }
    });
}
