//! SVG rasterization for mock avatars (harness and tests only).
//!
//! Shipped builds never decode SVG avatars: real accounts come from Steam
//! (JPEG) and Roblox (PNG), and persona covers are bitmap data URLs.

use egui::{ColorImage, Vec2};
use resvg::{
    tiny_skia::Pixmap,
    usvg::{Options, Resolvers, Transform, Tree},
};

pub fn raster(svg: &[u8], px: u32) -> Result<ColorImage, String> {
    let rtree = Tree::from_data(svg, &Options::default(), &Resolvers::default())
        .map_err(|err| err.to_string())?;
    let source_size = Vec2::new(rtree.size().width(), rtree.size().height());
    let mut size = source_size * (px as f32 / source_size.x);
    if size.y > px as f32 {
        size *= px as f32 / size.y;
    }
    let scaled_size = size.round();
    let (w, h) = (scaled_size.x as u32, scaled_size.y as u32);
    let mut pixmap =
        Pixmap::new(w, h).ok_or_else(|| format!("Failed to create SVG Pixmap of size {w}x{h}"))?;
    resvg::render(
        &rtree,
        Transform::from_scale(w as f32 / source_size.x, h as f32 / source_size.y),
        &mut pixmap.as_mut(),
    );
    Ok(
        ColorImage::from_rgba_premultiplied([w as _, h as _], pixmap.data())
            .with_source_size(source_size),
    )
}
