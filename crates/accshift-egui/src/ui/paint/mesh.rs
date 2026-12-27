use egui::epaint::{Vertex, WHITE_UV};
use egui::{pos2, Color32, Mesh, Painter, Rect, Shape, TextureId, Vec2};

use super::geometry::{
    lerp_color, premul, scale_color, segments_for, to_color32, BoxGeometry, RRect, MAX_SEGS,
};
use super::types::{Border, Sides};
use crate::theme::Rgba;

struct Builder {
    mesh: Mesh,
    inv_ppp: f32,
    /// Device-space origin and size mapped onto `uv_rect`.
    uv: Option<(Vec2, Vec2, Rect)>,
}

impl Builder {
    fn with_capacity(
        texture: TextureId,
        ppp: f32,
        uv: Option<(Vec2, Vec2, Rect)>,
        verts: usize,
        indices: usize,
    ) -> Self {
        let mut mesh = Mesh::with_texture(texture);
        mesh.vertices.reserve(verts);
        mesh.indices.reserve(indices);
        Self {
            mesh,
            inv_ppp: 1.0 / ppp,
            uv,
        }
    }

    fn ring_rrect(
        &mut self,
        rr: &RRect,
        segs: usize,
        mut colors: impl FnMut(usize) -> Color32,
    ) -> u32 {
        let base = self.mesh.vertices.len() as u32;
        let inv_ppp = self.inv_ppp;
        let verts = &mut self.mesh.vertices;
        if let Some((origin, size, uv_rect)) = self.uv {
            rr.contour_points(segs, |i, p| {
                let t = (p - origin) / size;
                let uv = pos2(
                    uv_rect.min.x + t.x * uv_rect.width(),
                    uv_rect.min.y + t.y * uv_rect.height(),
                );
                verts.push(Vertex {
                    pos: (p * inv_ppp).to_pos2(),
                    uv,
                    color: colors(i),
                });
            });
        } else {
            rr.contour_points(segs, |i, p| {
                verts.push(Vertex {
                    pos: (p * inv_ppp).to_pos2(),
                    uv: WHITE_UV,
                    color: colors(i),
                });
            });
        }
        base
    }

    /// Quads between two rings of `n` points each, skipping degenerate
    /// triangles (a square corner repeats its contour point, and the software
    /// renderer pairs a degenerate triangle with the one before it).
    fn stitch(&mut self, a: u32, b: u32, n: usize) {
        let v = &self.mesh.vertices;
        let idx = &mut self.mesh.indices;
        let n = n as u32;
        for i in 0..n {
            let j = if i + 1 == n { 0 } else { i + 1 };
            let (ai, aj, bi, bj) = (a + i, a + j, b + i, b + j);
            let pa = v[ai as usize].pos;
            let pb = v[aj as usize].pos;
            let pc = v[bj as usize].pos;
            let pd = v[bi as usize].pos;
            if pa != pb && pb != pc && pa != pc {
                idx.extend_from_slice(&[ai, aj, bj]);
            }
            if pa != pc && pc != pd && pa != pd {
                idx.extend_from_slice(&[ai, bj, bi]);
            }
        }
    }

    fn fan(&mut self, ring: u32, n: usize) {
        let v = &self.mesh.vertices;
        let idx = &mut self.mesh.indices;
        let p0 = v[ring as usize].pos;
        for i in 1..n as u32 - 1 {
            let b = ring + i;
            let c = b + 1;
            let pb = v[b as usize].pos;
            let pc = v[c as usize].pos;
            if p0 != pb && pb != pc && p0 != pc {
                idx.extend_from_slice(&[ring, b, c]);
            }
        }
    }

    fn add_to(self, painter: &Painter) {
        if !self.mesh.indices.is_empty() {
            painter.add(Shape::mesh(self.mesh));
        }
    }
}

/// An anti-aliased rounded rect filled with `color`, or with a texture
/// (`uv`: device origin and size of the texture, mapped onto a uv rect).
pub(super) fn fill_rrect(
    painter: &Painter,
    rr: &RRect,
    color: Color32,
    texture: TextureId,
    uv: Option<(Vec2, Vec2, Rect)>,
    ppp: f32,
) {
    if color == Color32::TRANSPARENT || rr.width() <= 0.0 || rr.height() <= 0.0 {
        return;
    }
    let segs = segments_for(rr.max_radius() + 0.5);
    let n = 4 * (segs + 1);
    // Thinner than a pixel: the ramp never reaches full coverage.
    let thin = rr.width().min(1.0) * rr.height().min(1.0);
    let full = scale_color(color, thin);
    let mut b = Builder::with_capacity(texture, ppp, uv, 2 * n, 9 * n - 6);
    let o = b.ring_rrect(&rr.inset(Sides::all(-0.5)), segs, |_| Color32::TRANSPARENT);
    let i = b.ring_rrect(&rr.inset(Sides::all(0.5)), segs, |_| full);
    b.stitch(o, i, n);
    b.fan(i, n);
    b.add_to(painter);
}

pub(super) fn paint_border(
    painter: &Painter,
    geo: &BoxGeometry,
    border: &Border,
    opacity: f32,
    ppp: f32,
) {
    let w = geo.widths;
    if w.top + w.right + w.bottom + w.left <= 0.0 {
        return;
    }
    let colors = Sides::new(
        to_color32(premul(border.color.top, opacity)),
        to_color32(premul(border.color.right, opacity)),
        to_color32(premul(border.color.bottom, opacity)),
        to_color32(premul(border.color.left, opacity)),
    );
    // Coverage across a band of width w seen through a one-pixel box filter:
    // 0 at -0.5, peak min(w, 1) from s1 to s2, 0 at w + 0.5.
    let s1 = w.map(|w| 0.5f32.min(w - 0.5));
    let s2 = w.map(|w| 0.5f32.max(w - 0.5));
    let s3 = w.map(|w| w + 0.5);
    let peak = Sides::new(
        scale_color(colors.top, w.top.min(1.0)),
        scale_color(colors.right, w.right.min(1.0)),
        scale_color(colors.bottom, w.bottom.min(1.0)),
        scale_color(colors.left, w.left.min(1.0)),
    );
    let rr = geo.border_box;
    let segs = segments_for(rr.max_radius() + 0.5);
    let n = 4 * (segs + 1);
    let mut b = Builder::with_capacity(TextureId::default(), ppp, None, 4 * n, 18 * n);
    let r0 = b.ring_rrect(&rr.inset(Sides::all(-0.5)), segs, |_| Color32::TRANSPARENT);
    let (r1, r2) = if peak.top == peak.right && peak.top == peak.bottom && peak.top == peak.left {
        let c = peak.top;
        (
            b.ring_rrect(&rr.inset(s1), segs, |_| c),
            b.ring_rrect(&rr.inset(s2), segs, |_| c),
        )
    } else {
        let mut peaks = [Color32::TRANSPARENT; 4 * (MAX_SEGS + 1)];
        RRect::write_side_values(segs, peak, lerp_color, &mut peaks[..n]);
        (
            b.ring_rrect(&rr.inset(s1), segs, |i| peaks[i]),
            b.ring_rrect(&rr.inset(s2), segs, |i| peaks[i]),
        )
    };
    let r3 = b.ring_rrect(&rr.inset(s3), segs, |_| Color32::TRANSPARENT);
    b.stitch(r0, r1, n);
    b.stitch(r1, r2, n);
    b.stitch(r2, r3, n);
    b.add_to(painter);
}

/// A solid band `width` device px wide just inside the rounded rect `outer`
/// (device px, circular radius in device px), anti-aliased like a border
/// but never snapped: a focus ring's strokes land on fractions.
pub fn paint_device_band(painter: &Painter, outer: Rect, radius: f32, width: f32, color: Rgba) {
    if width <= 0.0 || color.a <= 0.0 {
        return;
    }
    let ppp = painter.ctx().pixels_per_point();
    let border_box = RRect::new(
        outer.min.x,
        outer.min.y,
        outer.max.x,
        outer.max.y,
        [Vec2::splat(radius.max(0.0)); 4],
    );
    let widths = Sides::all(width);
    let geo = BoxGeometry {
        border_box,
        widths,
        padding_box: border_box.inset(widths),
    };
    paint_border(painter, &geo, &Border::all(width / ppp, color), 1.0, ppp);
}
