//! Vector icons, rasterized directly with tiny-skia where Chromium puts them.
//!
//! Chromium pixel-snaps the box of an inline `<svg>` root: its origin is
//! rounded to the nearest device pixel, then the vector drawing is laid on
//! that grid. A 12 px caption icon centred at y = 11.5 CSS px lands on row 12
//! at 100 % and stays crisp; drawing it at the fractional position would blur
//! every 1 px stroke over two rows. Each icon is rasterized once per device
//! size and placed on the device grid. Textures live in the egui context
//! memory, keyed by icon identity and device size, so components stay plain
//! functions.
//!
//! A CSS transform moves the snapped icon afterwards: a `translateY(-1px)`
//! at 150 % leaves it on a half pixel, and Skia draws the path there.
//! [`paint_shifted`] rasterizes at that sub-pixel offset (1/16 px steps).
//! Under a [`crate::ui::components::TransformScope`] (a scale), the icon is
//! rasterized at its transformed size where the transform puts it, as Skia
//! draws the path in device space.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{
    pos2, vec2, Color32, ColorImage, Context, Id, Painter, Pos2, Rect, TextureHandle,
    TextureOptions, Vec2,
};

use crate::icons::{Icon, Op, PathData};
use crate::theme::Rgba;
use crate::ui::paint::{self, Corners, Transform};
use crate::ui::snap;

/// Icon identity, device size in 1/64 px, sub-pixel offset in 1/16 px. For a
/// picture: PNG pointer, side in device px, 1 for greys, 0.
type Key = (usize, u32, u8, u8);

/// The corner radius of a picture, for a side of 1: an app icon's.
const PICTURE_RADIUS: f32 = 0.225;
/// The opacity of a picture in greys, next to the muted marks.
const GREY_ALPHA: f32 = 0.7;

#[derive(Clone, Default)]
struct Cache(Arc<std::sync::Mutex<HashMap<Key, TextureHandle>>>);

fn cache(ctx: &Context) -> Cache {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Cache>(Id::unique("accshift::icon-cache"))
            .clone()
    })
}

/// The texture of `key`, made by `make` the first time.
fn texture(ctx: &Context, key: Key, make: impl FnOnce() -> ColorImage) -> TextureHandle {
    let cache = cache(ctx);
    let mut map = cache.0.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key)
        .or_insert_with(|| {
            // LINEAR on the exact device grid samples texel centres, so it
            // reads every texel once. The vendored software renderer's
            // NEAREST takes `floor(u * w - 0.5)`, which skips or repeats a
            // texel there on float noise.
            ctx.load_texture(format!("icon-{key:?}"), make(), TextureOptions::LINEAR)
        })
        .clone()
}

/// Where Chromium paints an SVG root whose layout box starts at `min`
/// (points): the nearest device pixel, rounded half up in layout units like
/// any box ([`snap::point`]), back in points.
pub fn snapped_origin(min: Pos2, ppp: f32) -> Pos2 {
    snap::point(min, ppp)
}

/// The icon `icon` (white `currentColor`) drawn into `rect` (points) in
/// `color`, scaled from its `viewBox` like an `<svg width height>` element.
/// `scale` multiplies the drawing around the rect centre (`transform:
/// scale()` on the icon).
pub fn paint(painter: &Painter, icon: Icon, rect: Rect, color: Rgba, scale: f32) {
    let ppp = painter.ctx().pixels_per_point();
    let rect = scaled(rect, scale);
    let local = Rect::from_min_size(snapped_origin(rect.min, ppp), rect.size());
    paint_mapped(painter, icon, local, color);
}

/// [`paint`] for an icon under a transform: `rect` is its untransformed box,
/// snapped like any SVG root, then scaled by `scale` around its centre and
/// moved by `shift` (points) without snapping again.
pub fn paint_shifted(
    painter: &Painter,
    icon: Icon,
    rect: Rect,
    color: Rgba,
    scale: f32,
    shift: Vec2,
) {
    let ppp = painter.ctx().pixels_per_point();
    let local = Rect::from_min_size(snapped_origin(rect.min, ppp), rect.size());
    paint_mapped(painter, icon, scaled(local, scale).translate(shift), color);
}

/// Draws `icon` over `rect` (points, placed), mapped by the scope's
/// transform if one is open: the shape goes in untransformed, and the scope
/// maps it onto the box it was rasterized for.
fn paint_mapped(painter: &Painter, icon: Icon, rect: Rect, color: Rgba) {
    let ppp = painter.ctx().pixels_per_point();
    let t = crate::ui::text::transform(painter.ctx())
        .filter(|t| *t != egui::emath::TSTransform::IDENTITY);
    let mapped = t.map_or(rect, |t| t.mul_rect(rect));
    paint_device(
        painter,
        icon,
        mapped.width() * ppp,
        mapped.min * ppp,
        color,
        t,
    );
}

fn scaled(rect: Rect, scale: f32) -> Rect {
    if (scale - 1.0).abs() > 1e-4 {
        Rect::from_center_size(rect.center(), rect.size() * scale)
    } else {
        rect
    }
}

/// Draws `icon` at `size` device px with its top left corner at `origin`
/// (device px, fractions kept to 1/16 px).
fn paint_device(
    painter: &Painter,
    icon: Icon,
    size: f32,
    origin: Pos2,
    color: Rgba,
    t: Option<egui::emath::TSTransform>,
) {
    if color.a <= 0.0 {
        return;
    }
    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    // In 1/16 px: the whole part places the texture, the rest is drawn.
    let q = (origin.to_vec2() * 16.0).round();
    let base = pos2((q.x / 16.0).floor(), (q.y / 16.0).floor());
    let fx = (q.x - base.x * 16.0) as u8;
    let fy = (q.y - base.y * 16.0) as u8;
    let key: Key = (icon.cache_key(), (size * 64.0).round() as u32, fx, fy);
    let texture = texture(ctx, key, || {
        raster(icon, size, vec2(f32::from(fx), f32::from(fy)) / 16.0)
    });
    let [w, h] = texture.size();
    let dest = Rect::from_min_size(base / ppp, vec2(w as f32 / ppp, h as f32 / ppp));
    let dest = t.map_or(dest, |t| t.inverse().mul_rect(dest));
    painter.image(
        texture.id(),
        dest,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        color.to_color32(),
    );
}

fn build_path(data: &PathData) -> Option<tiny_skia::Path> {
    let mut pb = tiny_skia::PathBuilder::with_capacity(data.verbs.len(), data.coords.len() / 2);
    let mut c = 0;
    for &verb in data.verbs {
        match verb {
            0 => {
                pb.move_to(data.coords[c], data.coords[c + 1]);
                c += 2;
            }
            1 => {
                pb.line_to(data.coords[c], data.coords[c + 1]);
                c += 2;
            }
            2 => {
                pb.quad_to(
                    data.coords[c],
                    data.coords[c + 1],
                    data.coords[c + 2],
                    data.coords[c + 3],
                );
                c += 4;
            }
            3 => {
                pb.cubic_to(
                    data.coords[c],
                    data.coords[c + 1],
                    data.coords[c + 2],
                    data.coords[c + 3],
                    data.coords[c + 4],
                    data.coords[c + 5],
                );
                c += 6;
            }
            4 => pb.close(),
            _ => return None,
        }
    }
    pb.finish()
}

fn fit_to_rect(r: tiny_skia::IntRect, bounds: tiny_skia::IntRect) -> Option<tiny_skia::IntRect> {
    let left = r.left().max(bounds.left());
    let top = r.top().max(bounds.top());
    let right = r.right().min(bounds.right());
    let bottom = r.bottom().min(bounds.bottom());
    tiny_skia::IntRect::from_ltrb(left, top, right, bottom)
}

fn replay_ops(
    ops: &[Op],
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
    max_bbox: tiny_skia::IntRect,
) {
    for op in ops {
        match op {
            Op::Group {
                transform: local,
                ops,
            } => {
                replay_ops(ops, transform.pre_concat(*local), pixmap, max_bbox);
            }
            Op::Layer {
                transform: local,
                bbox,
                opacity,
                blend_mode,
                ops,
            } => {
                let ts = transform.pre_concat(*local);
                let Some(rect) = tiny_skia::Rect::from_ltrb(bbox[0], bbox[1], bbox[2], bbox[3])
                    .and_then(|r| r.transform(ts))
                else {
                    continue;
                };
                let Some(ibbox) = tiny_skia::IntRect::from_xywh(
                    rect.x().floor() as i32 - 2,
                    rect.y().floor() as i32 - 2,
                    rect.width().ceil() as u32 + 4,
                    rect.height().ceil() as u32 + 4,
                )
                .and_then(|r| fit_to_rect(r, max_bbox)) else {
                    continue;
                };
                let shift_ts = {
                    let mut dx = rect.x();
                    let mut dy = rect.y();
                    dx -= rect.x() - ibbox.x() as f32;
                    dy -= rect.y() - ibbox.y() as f32;
                    tiny_skia::Transform::from_translate(-dx, -dy)
                };
                let sub_ts = shift_ts.pre_concat(ts);
                let Some(mut sub) = tiny_skia::Pixmap::new(ibbox.width(), ibbox.height()) else {
                    continue;
                };
                replay_ops(ops, sub_ts, &mut sub.as_mut(), max_bbox);
                let paint = tiny_skia::PixmapPaint {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    quality: tiny_skia::FilterQuality::Nearest,
                };
                pixmap.draw_pixmap(
                    ibbox.x(),
                    ibbox.y(),
                    sub.as_ref(),
                    &paint,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
            Op::Fill {
                path,
                color: [r, g, b, a],
                rule,
                anti_alias,
            } => {
                let Some(path) = build_path(path) else {
                    continue;
                };
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(*r, *g, *b, *a);
                paint.anti_alias = *anti_alias;
                paint.blend_mode = tiny_skia::BlendMode::SourceOver;
                pixmap.fill_path(&path, &paint, *rule, transform, None);
            }
            Op::Stroke {
                path,
                color: [r, g, b, a],
                style,
                anti_alias,
            } => {
                let Some(path) = build_path(path) else {
                    continue;
                };
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(*r, *g, *b, *a);
                paint.anti_alias = *anti_alias;
                paint.blend_mode = tiny_skia::BlendMode::SourceOver;
                let mut stroke = tiny_skia::Stroke {
                    width: style.width,
                    miter_limit: style.miter_limit,
                    line_cap: style.line_cap,
                    line_join: style.line_join,
                    dash: None,
                };
                if let Some((list, offset)) = style.dash {
                    stroke.dash = tiny_skia::StrokeDash::new(list.to_vec(), offset);
                }
                pixmap.stroke_path(&path, &paint, &stroke, transform, None);
            }
        }
    }
}

/// `icon` scaled to `size` device pixels and moved by `offset` (under one
/// pixel), in a canvas rounded up to whole pixels.
pub(crate) fn raster(icon: Icon, size: f32, offset: Vec2) -> ColorImage {
    let empty = || ColorImage::filled([1, 1], Color32::TRANSPARENT);
    let [vw, vh] = icon.data.view;
    let w = (size + offset.x).ceil().max(1.0) as u32;
    let h = (size + offset.y).ceil().max(1.0) as u32;
    let Some(mut pixmap) = tiny_skia::Pixmap::new(w, h) else {
        return empty();
    };
    let Some(max_bbox) =
        tiny_skia::IntRect::from_xywh(-(w as i32) * 2, -(h as i32) * 2, w * 5, h * 5)
    else {
        return empty();
    };
    let sx = size / vw;
    let sy = size / vh;
    let transform = tiny_skia::Transform::from_row(sx, 0.0, 0.0, sy, offset.x, offset.y);
    replay_ops(icon.data.ops, transform, &mut pixmap.as_mut(), max_bbox);
    // tiny-skia pixels are premultiplied RGBA, like egui's.
    let pixels = pixmap
        .pixels()
        .iter()
        .map(|p| Color32::from_rgba_premultiplied(p.red(), p.green(), p.blue(), p.alpha()))
        .collect();
    ColorImage::new([w as usize, h as usize], pixels)
}

/// The square PNG `png` in the square `rect` (points), its corners rounded
/// like an app icon's: in greys at `lit` 0, in its own colours at 1. The box
/// is snapped, then moved by `shift` exactly, like the boxes around it.
pub fn paint_picture(painter: &Painter, png: &'static [u8], rect: Rect, lit: f32, shift: Vec2) {
    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let (rect, side) = picture_box(rect, ppp);
    let layer = |grey: bool, alpha: f32| {
        let key: Key = (png.as_ptr() as usize, side, u8::from(grey), 0);
        let texture = texture(ctx, key, || picture(png, side, grey));
        paint::paint_image_transformed(
            painter,
            texture.id(),
            rect,
            Transform::translate(shift),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Corners::all(rect.width() * PICTURE_RADIUS),
            Rgba::hex(0xffffff, alpha).to_color32(),
        );
    };
    if lit < 1.0 {
        layer(true, GREY_ALPHA);
    }
    if lit > 0.0 {
        layer(false, lit.min(1.0));
    }
}

/// Where a picture goes, in points, and its side in device pixels. One side
/// for both axes: edges rounded one by one can make a box a pixel taller than
/// wide, which would squash the texture.
fn picture_box(rect: Rect, ppp: f32) -> (Rect, u32) {
    let side = snap::round_device(rect.width() * ppp).max(1.0);
    let min = snap::point(rect.min, ppp);
    (
        Rect::from_min_size(min, Vec2::splat(side / ppp)),
        side as u32,
    )
}

/// `png` scaled to `side` device pixels, in greys or in its own colours.
fn picture(png: &[u8], side: u32, grey: bool) -> ColorImage {
    use image::{imageops, ImageFormat};
    let Ok(decoded) = image::load_from_memory_with_format(png, ImageFormat::Png) else {
        return ColorImage::filled([1, 1], Color32::TRANSPARENT);
    };
    let decoded = if grey { decoded.grayscale() } else { decoded };
    let filter = imageops::FilterType::Lanczos3;
    let scaled = imageops::resize(&decoded.to_rgba8(), side, side, filter);
    ColorImage::from_rgba_unmultiplied([side as usize, side as usize], &scaled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resvg_raster(tree: &resvg::usvg::Tree, size: f32, offset: Vec2) -> ColorImage {
        let view = tree.size();
        let w = (size + offset.x).ceil().max(1.0) as u32;
        let h = (size + offset.y).ceil().max(1.0) as u32;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).unwrap();
        let sx = size / view.width();
        let sy = size / view.height();
        let transform = resvg::tiny_skia::Transform::from_row(sx, 0.0, 0.0, sy, offset.x, offset.y);
        resvg::render(tree, transform, &mut pixmap.as_mut());
        let pixels = pixmap
            .pixels()
            .iter()
            .map(|p| Color32::from_rgba_premultiplied(p.red(), p.green(), p.blue(), p.alpha()))
            .collect();
        ColorImage::new([w as usize, h as usize], pixels)
    }

    #[test]
    fn replay_matches_resvg_pixel_for_pixel_for_every_icon() {
        let sizes = [12.0_f32, 16.0, 18.0, 20.0, 24.0, 36.0, 48.0];
        let scales = [1.0_f32, 1.25, 1.5, 2.0];
        let mut px_sizes: Vec<f32> = Vec::new();
        for &base in &sizes {
            for &scale in &scales {
                let px = base * scale;
                if !px_sizes.iter().any(|p| p.to_bits() == px.to_bits()) {
                    px_sizes.push(px);
                }
            }
        }
        let offsets = [
            vec2(0.0, 0.0),
            vec2(1.0 / 16.0, 0.0),
            vec2(0.0, 8.0 / 16.0),
            vec2(5.0 / 16.0, 11.0 / 16.0),
            vec2(15.0 / 16.0, 15.0 / 16.0),
        ];
        assert!(
            crate::icons::ALL_TEST_SVGS.len() >= 70,
            "expected all UI, chevron, logo, and platform icons"
        );
        let opt = resvg::usvg::Options::default();
        for &(name, icon, svg) in crate::icons::ALL_TEST_SVGS {
            let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap();
            for &px in &px_sizes {
                for &offset in &offsets {
                    let actual = raster(icon, px, offset);
                    let expected = resvg_raster(&tree, px, offset);
                    assert_eq!(
                        actual.size, expected.size,
                        "{name} @ {px} px offset {offset:?}: size mismatch"
                    );
                    assert_eq!(
                        actual.pixels, expected.pixels,
                        "{name} @ {px} px offset {offset:?}: pixel mismatch"
                    );
                }
            }
        }
    }

    #[test]
    fn a_picture_stays_square_on_the_device_grid() {
        // A one-account persona cover at 100 %: its edges round to 65x64.
        let laid = Rect::from_min_size(pos2(250.47, 104.14), Vec2::splat(64.05));
        assert_eq!(snap::rect(laid, 1.0).size(), vec2(65.0, 64.0));
        let (rect, side) = picture_box(laid, 1.0);
        assert_eq!((rect.min, side), (pos2(250.0, 104.0), 64));
        assert_eq!(rect.size(), vec2(64.0, 64.0));
    }

    #[test]
    fn a_picture_fills_its_square_and_greys_out() {
        use crate::ui::components::platform_icons::{Logo, PLATFORMS};
        let mut seen = 0;
        for (id, logo) in PLATFORMS {
            let Logo::Picture(png) = logo else { continue };
            seen += 1;
            let decoded = image::load_from_memory(png).unwrap();
            assert_eq!(decoded.width(), decoded.height(), "{id}");
            let colour = picture(png, 44, false);
            assert_eq!(colour.size, [44, 44]);
            assert!(colour.pixels.iter().all(|p| p.a() == 255), "{id}");
            let is_grey = |p: &Color32| p.r() == p.g() && p.g() == p.b();
            assert!(!colour.pixels.iter().all(is_grey), "{id}");
            assert!(picture(png, 44, true).pixels.iter().all(is_grey), "{id}");
        }
        assert_eq!(seen, 4);
    }

    #[test]
    fn svg_roots_snap_to_the_device_grid() {
        // The maximize glyph centred in a 35 px caption button: y = 11.5.
        assert_eq!(snapped_origin(pos2(785.0, 11.5), 1.0), pos2(785.0, 12.0));
        // At 150 %: 11.5 CSS px is 17.25 device px, row 17.
        let at = snapped_origin(pos2(785.0, 11.5), 1.5);
        assert!((at.y * 1.5 - 17.0).abs() < 1e-4);
        // A 1 px stroke on a half-pixel line of a 12 px icon covers two rows
        // by half: the raster itself is exact.
        let img = raster(crate::icons::MINIMIZE, 12.0, Vec2::ZERO);
        let row = |y: usize| img.pixels[y * img.size[0] + 6].a();
        assert!(row(5) > 100 && row(6) > 100 && row(4) < 8 && row(7) < 8);
        // Half a pixel down, the stroke lands on row 6 alone, in a canvas
        // one row taller.
        let img = raster(crate::icons::MINIMIZE, 12.0, vec2(0.0, 0.5));
        assert_eq!(img.size, [12, 13]);
        let row = |y: usize| img.pixels[y * img.size[0] + 6].a();
        assert!(row(6) > 240 && row(5) < 8 && row(7) < 8);
    }

    #[test]
    fn layer_replay_matches_resvg() {
        // Exercises Op::Layer (isolated group with opacity) even when no
        // shipped icon uses one today.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
            <g opacity="0.5">
                <rect x="2" y="2" width="14" height="14" fill="#ffffff"/>
                <rect x="8" y="8" width="14" height="14" fill="#ffffff"/>
            </g>
        </svg>"##;
        let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).unwrap();
        static RECT1: PathData = PathData {
            verbs: &[0, 1, 1, 1, 4],
            coords: &[2.0, 2.0, 16.0, 2.0, 16.0, 16.0, 2.0, 16.0],
        };
        static RECT2: PathData = PathData {
            verbs: &[0, 1, 1, 1, 4],
            coords: &[8.0, 8.0, 22.0, 8.0, 22.0, 22.0, 8.0, 22.0],
        };
        static LAYER_OPS: [Op; 2] = [
            Op::Fill {
                path: &RECT1,
                color: [255, 255, 255, 255],
                rule: tiny_skia::FillRule::Winding,
                anti_alias: true,
            },
            Op::Fill {
                path: &RECT2,
                color: [255, 255, 255, 255],
                rule: tiny_skia::FillRule::Winding,
                anti_alias: true,
            },
        ];
        static ROOT_OPS: [Op; 1] = [Op::Layer {
            transform: tiny_skia::Transform {
                sx: 1.0,
                kx: 0.0,
                ky: 0.0,
                sy: 1.0,
                tx: 0.0,
                ty: 0.0,
            },
            bbox: [2.0, 2.0, 22.0, 22.0],
            opacity: 0.5,
            blend_mode: tiny_skia::BlendMode::SourceOver,
            ops: &LAYER_OPS,
        }];
        static DATA: crate::icons::IconData = crate::icons::IconData {
            view: [24.0, 24.0],
            ops: &ROOT_OPS,
        };
        let icon = Icon { data: &DATA };
        for px in [12.0_f32, 18.0, 24.0, 36.0] {
            for offset in [vec2(0.0, 0.0), vec2(5.0 / 16.0, 11.0 / 16.0)] {
                let actual = raster(icon, px, offset);
                let expected = resvg_raster(&tree, px, offset);
                assert_eq!(actual.size, expected.size);
                assert_eq!(actual.pixels, expected.pixels);
            }
        }
    }

    #[test]
    #[ignore]
    fn first_frame_icon_parse_cost() {
        use accshift_app::mock::MockBackend;
        use std::hint::black_box;
        use std::time::Instant;

        let by_key: HashMap<usize, (&'static str, Icon, &'static str)> =
            crate::icons::ALL_TEST_SVGS
                .iter()
                .map(|&(name, icon, svg)| (icon.cache_key(), (name, icon, svg)))
                .collect();

        for (label, fixture_str, ppp) in [
            (
                "demo@100%",
                include_str!("../../../parity/data/demo.json"),
                1.0_f32,
            ),
            (
                "demo@150%",
                include_str!("../../../parity/data/demo.json"),
                1.5_f32,
            ),
            (
                "dev@100%",
                include_str!("../../../parity/data/dev.json"),
                1.0_f32,
            ),
        ] {
            let ctx = Context::default();
            ctx.set_pixels_per_point(ppp);
            let mock = Arc::new(MockBackend::from_json(fixture_str, None).unwrap());
            let clock = crate::app::clock::Clock::pinned(mock.now());
            let mut app = crate::AppModel::with_backend(&ctx, mock.clone(), Some(mock), clock);
            app.wait_boot(&ctx).unwrap();
            let mut shell = crate::Shell::new(crate::Screen::App(Box::new(app)), None);
            let raw = egui::RawInput {
                focused: true,
                time: Some(1.0),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 680.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| shell.screen.ui(ui));
            out.textures_delta.clear();

            let entries: Vec<(&'static str, Icon, &'static str, f32, Vec2)> = {
                let c = cache(&ctx);
                let map = c.0.lock().unwrap();
                let mut list = Vec::new();
                for &(id, size_q64, fx, fy) in map.keys() {
                    if let Some(&(name, icon, svg)) = by_key.get(&id) {
                        list.push((
                            name,
                            icon,
                            svg,
                            size_q64 as f32 / 64.0,
                            vec2(f32::from(fx), f32::from(fy)) / 16.0,
                        ));
                    }
                }
                list.sort_by_key(|e| (e.0, e.3.to_bits()));
                list
            };

            let names: Vec<String> = entries
                .iter()
                .map(|e| format!("{}@{:.1}px", e.0, e.3))
                .collect();
            let opt = resvg::usvg::Options::default();

            // Warmup.
            for &(_, icon, svg, px, off) in &entries {
                let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &opt).unwrap();
                black_box(resvg_raster(&tree, px, off));
                black_box(raster(icon, px, off));
            }

            let iters = 200_u32;
            let t0 = Instant::now();
            for _ in 0..iters {
                for &(_, _, svg, px, off) in &entries {
                    let tree =
                        resvg::usvg::Tree::from_data(black_box(svg.as_bytes()), &opt).unwrap();
                    black_box(resvg_raster(&tree, px, off));
                }
            }
            let before_us = t0.elapsed().as_secs_f64() * 1e6 / f64::from(iters);

            let t1 = Instant::now();
            for _ in 0..iters {
                for &(_, _, svg, _, _) in &entries {
                    let tree =
                        resvg::usvg::Tree::from_data(black_box(svg.as_bytes()), &opt).unwrap();
                    black_box(tree);
                }
            }
            let parse_only_us = t1.elapsed().as_secs_f64() * 1e6 / f64::from(iters);

            let t2 = Instant::now();
            for _ in 0..iters {
                for &(_, icon, _, px, off) in &entries {
                    black_box(raster(black_box(icon), px, off));
                }
            }
            let after_us = t2.elapsed().as_secs_f64() * 1e6 / f64::from(iters);

            println!(
                "FIRST_FRAME {label}: count={} before={before_us:.1}us (parse={parse_only_us:.1}us) after={after_us:.1}us saved={:.1}us ({:.1}%) icons=[{}]",
                entries.len(),
                before_us - after_us,
                (1.0 - after_us / before_us) * 100.0,
                names.join(", "),
            );
        }
    }
}
