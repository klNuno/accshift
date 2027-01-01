//! Compile-time SVG parser for all shipped icons.
//!
//! Turns every static SVG icon in the app into static tiny-skia replay tables
//! (`OUT_DIR/icons_gen.rs`) so the shipped binary does not link `usvg`,
//! `resvg`, or any XML/CSS parser. Any SVG feature the replay format cannot
//! express fails the build with the icon's name.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use usvg::tiny_skia_path::PathVerb;

/// FNV-1a 64-bit hash, matching `platform_icons::fnv1a`.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn svg(view: &str, attrs: &str, body: &str) -> String {
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view}\" {attrs}>{body}</svg>")
}

fn svg14(body: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"14\" height=\"14\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"white\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{body}</svg>"
    )
}

fn fill_path(d: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"white\"><path d=\"{d}\"/></svg>"
    )
}

fn ui_icons() -> Vec<(&'static str, String)> {
    let stroke2 = "fill=\"none\" stroke=\"white\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"";
    vec![
        (
            "REFRESH",
            svg(
                "0 0 24 24",
                stroke2,
                "<path d=\"M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8\"/><path d=\"M21 3v5h-5\"/>",
            ),
        ),
        (
            "PLUS",
            svg(
                "0 0 24 24",
                stroke2,
                "<line x1=\"12\" y1=\"5\" x2=\"12\" y2=\"19\"/><line x1=\"5\" y1=\"12\" x2=\"19\" y2=\"12\"/>",
            ),
        ),
        (
            "SETTINGS",
            svg(
                "0 0 24 24",
                stroke2,
                "<path d=\"M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z\"/><circle cx=\"12\" cy=\"12\" r=\"3\"/>",
            ),
        ),
        (
            "BULK_EDIT",
            svg(
                "0 0 24 24",
                stroke2,
                "<path d=\"M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7\"/><path d=\"M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z\"/>",
            ),
        ),
        (
            "MINIMIZE",
            svg(
                "0 0 12 12",
                "",
                "<rect x=\"1\" y=\"5.5\" width=\"10\" height=\"1\" fill=\"white\"/>",
            ),
        ),
        (
            "MAXIMIZE",
            svg(
                "0 0 12 12",
                "",
                "<rect x=\"1.6\" y=\"1.6\" width=\"8.8\" height=\"8.8\" fill=\"none\" stroke=\"white\" stroke-width=\"1.2\"/>",
            ),
        ),
        (
            "RESTORE",
            svg(
                "0 0 12 12",
                "",
                "<rect x=\"1.6\" y=\"3.4\" width=\"7\" height=\"7\" fill=\"none\" stroke=\"white\" stroke-width=\"1.2\"/><path d=\"M3.4 3.4V1.6h7v7H8.6\" fill=\"none\" stroke=\"white\" stroke-width=\"1.2\"/>",
            ),
        ),
        (
            "CLOSE",
            svg(
                "0 0 12 12",
                "",
                "<path d=\"M1 1l10 10M11 1L1 11\" stroke=\"white\" stroke-width=\"1.2\"/>",
            ),
        ),
        (
            "GRID",
            svg(
                "0 0 24 24",
                "fill=\"white\"",
                "<rect x=\"3\" y=\"3\" width=\"7\" height=\"7\" rx=\"1.5\"/><rect x=\"14\" y=\"3\" width=\"7\" height=\"7\" rx=\"1.5\"/><rect x=\"3\" y=\"14\" width=\"7\" height=\"7\" rx=\"1.5\"/><rect x=\"14\" y=\"14\" width=\"7\" height=\"7\" rx=\"1.5\"/>",
            ),
        ),
        (
            "LIST",
            svg(
                "0 0 24 24",
                "fill=\"white\"",
                "<rect x=\"3\" y=\"4\" width=\"18\" height=\"3\" rx=\"1\"/><rect x=\"3\" y=\"10.5\" width=\"18\" height=\"3\" rx=\"1\"/><rect x=\"3\" y=\"17\" width=\"18\" height=\"3\" rx=\"1\"/>",
            ),
        ),
        (
            "FOLDER",
            svg(
                "0 0 24 24",
                "fill=\"none\" stroke=\"white\" stroke-width=\"1.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\"",
                "<path d=\"M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z\"/>",
            ),
        ),
        (
            "SECTION_FOLDER",
            svg(
                "0 0 24 24",
                "fill=\"none\" stroke=\"white\" stroke-width=\"1.6\" stroke-linecap=\"round\" stroke-linejoin=\"round\"",
                "<path d=\"M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z\"/>",
            ),
        ),
        (
            "BACK",
            svg(
                "0 0 24 24",
                stroke2,
                "<path d=\"M19 12H5\"/><path d=\"M12 19l-7-7 7-7\"/>",
            ),
        ),
        (
            "UNASSIGN",
            svg(
                "0 0 24 24",
                "fill=\"none\" stroke=\"white\" stroke-width=\"2\" stroke-linecap=\"round\"",
                "<path d=\"M18 6 6 18M6 6l12 12\"/>",
            ),
        ),
        (
            "PLAY",
            svg("0 0 24 24", "fill=\"white\"", "<path d=\"M8 5v14l11-7z\"/>"),
        ),
        (
            "PERSONAS",
            svg(
                "0 0 24 24",
                "fill=\"white\"",
                "<path d=\"M16 11c1.66 0 2.99-1.34 2.99-3S17.66 5 16 5c-1.66 0-3 1.34-3 3s1.34 3 3 3zm-8 0c1.66 0 2.99-1.34 2.99-3S9.66 5 8 5C6.34 5 5 6.34 5 8s1.34 3 3 3zm0 2c-2.33 0-7 1.17-7 3.5V19h14v-2.5c0-2.33-4.67-3.5-7-3.5zm8 0c-.29 0-.62.02-.97.05 1.16.84 1.97 1.97 1.97 3.45V19h6v-2.5c0-2.33-4.67-3.5-7-3.5z\"/>",
            ),
        ),
        (
            "TOAST_INFO",
            svg(
                "0 0 24 24",
                stroke2,
                "<circle cx=\"12\" cy=\"12\" r=\"10\"/><line x1=\"12\" y1=\"16\" x2=\"12\" y2=\"12\"/><line x1=\"12\" y1=\"8\" x2=\"12.01\" y2=\"8\"/>",
            ),
        ),
        (
            "TOAST_SUCCESS",
            svg("0 0 24 24", stroke2, "<path d=\"M20 6L9 17l-5-5\"/>"),
        ),
        (
            "TOAST_ERROR",
            svg(
                "0 0 24 24",
                stroke2,
                "<circle cx=\"12\" cy=\"12\" r=\"10\"/><line x1=\"15\" y1=\"9\" x2=\"9\" y2=\"15\"/><line x1=\"9\" y1=\"9\" x2=\"15\" y2=\"15\"/>",
            ),
        ),
        (
            "TOAST_CLOSE",
            svg(
                "0 0 24 24",
                "fill=\"none\" stroke=\"white\" stroke-width=\"2.5\" stroke-linecap=\"round\"",
                "<line x1=\"18\" y1=\"6\" x2=\"6\" y2=\"18\"/><line x1=\"6\" y1=\"6\" x2=\"18\" y2=\"18\"/>",
            ),
        ),
        (
            "SETTINGS_GENERAL",
            svg14("<path d=\"M4 21v-7 M4 10V3 M12 21v-9 M12 8V3 M20 21v-5 M20 12V3 M1 14h6 M9 8h6 M17 16h6\"/>"),
        ),
        (
            "SETTINGS_PLATFORMS",
            svg14("<path d=\"M3 3h7v7H3z M14 3h7v7h-7z M14 14h7v7h-7z M3 14h7v7H3z\"/>"),
        ),
        (
            "SETTINGS_PRIVACY",
            svg14("<path d=\"M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z\"/>"),
        ),
        (
            "SETTINGS_SHORTCUTS",
            svg14("<rect x=\"2\" y=\"4\" width=\"20\" height=\"16\" rx=\"2\"/><path d=\"M6 8h.01 M10 8h.01 M14 8h.01 M18 8h.01 M8 12h.01 M12 12h.01 M16 12h.01 M7 16h10\"/>"),
        ),
        (
            "SETTINGS_HELP",
            svg14("<circle cx=\"12\" cy=\"12\" r=\"10\"/><path d=\"M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3\"/><line x1=\"12\" y1=\"17\" x2=\"12.01\" y2=\"17\"/>"),
        ),
        (
            "SETTINGS_LOGS",
            svg14("<path d=\"M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z\"/>"),
        ),
        (
            "SETTINGS_CLOSE",
            svg14("<line x1=\"18\" y1=\"6\" x2=\"6\" y2=\"18\"/><line x1=\"6\" y1=\"6\" x2=\"18\" y2=\"18\"/>"),
        ),
        (
            "SEARCH",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"12\" height=\"12\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"white\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><circle cx=\"11\" cy=\"11\" r=\"8\"/><line x1=\"21\" y1=\"21\" x2=\"16.65\" y2=\"16.65\"/></svg>".to_string(),
        ),
        (
            "BADGE",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"11\" height=\"11\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"#fff\" stroke-width=\"2.4\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><rect x=\"3\" y=\"8\" width=\"18\" height=\"12\" rx=\"2\"/><path d=\"M8 8V6a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2\"/><path d=\"M3 13h18\"/></svg>".to_string(),
        ),
    ]
}

/// Extracts `("id", mark!("d"))` pairs from `platform_icons.rs`, matching
/// `integrations/streamdeck/scripts/sync-icons.mjs`.
fn parse_platform_marks(source: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let needle = "mark!(\"";
    let mut rest = source;
    while let Some(pos) = rest.find(needle) {
        let before = &rest[..pos];
        let after = &rest[pos + needle.len()..];
        let end = after
            .find("\")")
            .expect("unterminated mark!(\"...\") in platform_icons.rs");
        let d = &after[..end];
        // Walk back to the preceding `("id", ` tuple element.
        if let Some(id_end) = before.rfind("\",") {
            if before[id_end + 2..].trim().is_empty() {
                if let Some(id_start) = before[..id_end].rfind("(\"") {
                    let id = &before[id_start + 2..id_end];
                    if !id.is_empty()
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    {
                        out.push((id.to_string(), d.to_string()));
                    }
                }
            }
        }
        rest = &after[end + 2..];
    }
    assert!(
        !out.is_empty(),
        "no platform mark!(...) entries found in platform_icons.rs"
    );
    out
}

fn fmt_f32(v: f32) -> String {
    format!("f32::from_bits(0x{:08x})", v.to_bits())
}

fn fmt_transform(t: usvg::Transform) -> String {
    format!(
        "tiny_skia::Transform {{ sx: {}, kx: {}, ky: {}, sy: {}, tx: {}, ty: {} }}",
        fmt_f32(t.sx),
        fmt_f32(t.kx),
        fmt_f32(t.ky),
        fmt_f32(t.sy),
        fmt_f32(t.tx),
        fmt_f32(t.ty),
    )
}

fn fmt_blend_mode(mode: usvg::BlendMode) -> &'static str {
    match mode {
        usvg::BlendMode::Normal => "tiny_skia::BlendMode::SourceOver",
        usvg::BlendMode::Multiply => "tiny_skia::BlendMode::Multiply",
        usvg::BlendMode::Screen => "tiny_skia::BlendMode::Screen",
        usvg::BlendMode::Overlay => "tiny_skia::BlendMode::Overlay",
        usvg::BlendMode::Darken => "tiny_skia::BlendMode::Darken",
        usvg::BlendMode::Lighten => "tiny_skia::BlendMode::Lighten",
        usvg::BlendMode::ColorDodge => "tiny_skia::BlendMode::ColorDodge",
        usvg::BlendMode::ColorBurn => "tiny_skia::BlendMode::ColorBurn",
        usvg::BlendMode::HardLight => "tiny_skia::BlendMode::HardLight",
        usvg::BlendMode::SoftLight => "tiny_skia::BlendMode::SoftLight",
        usvg::BlendMode::Difference => "tiny_skia::BlendMode::Difference",
        usvg::BlendMode::Exclusion => "tiny_skia::BlendMode::Exclusion",
        usvg::BlendMode::Hue => "tiny_skia::BlendMode::Hue",
        usvg::BlendMode::Saturation => "tiny_skia::BlendMode::Saturation",
        usvg::BlendMode::Color => "tiny_skia::BlendMode::Color",
        usvg::BlendMode::Luminosity => "tiny_skia::BlendMode::Luminosity",
        usvg::BlendMode::PlusLighter => "tiny_skia::BlendMode::Plus",
    }
}

struct Emitter {
    statics: String,
    paths: HashMap<(Vec<u8>, Vec<u32>), String>,
    next_id: usize,
}

impl Emitter {
    fn new() -> Self {
        Self {
            statics: String::new(),
            paths: HashMap::new(),
            next_id: 0,
        }
    }

    fn alloc_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn intern_path(&mut self, path: &usvg::tiny_skia_path::Path) -> String {
        let verbs: Vec<u8> = path
            .verbs()
            .iter()
            .map(|v| match v {
                PathVerb::Move => 0,
                PathVerb::Line => 1,
                PathVerb::Quad => 2,
                PathVerb::Cubic => 3,
                PathVerb::Close => 4,
            })
            .collect();
        let mut coords = Vec::with_capacity(path.points().len() * 2);
        for p in path.points() {
            coords.push(p.x.to_bits());
            coords.push(p.y.to_bits());
        }
        let key = (verbs, coords);
        if let Some(name) = self.paths.get(&key) {
            return name.clone();
        }
        let id = self.alloc_id();
        let name = format!("PATH_{id}");
        let verbs_str = key
            .0
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let coords_str = key
            .1
            .iter()
            .map(|bits| format!("f32::from_bits(0x{bits:08x})"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            self.statics,
            "static {name}: PathData = PathData {{ verbs: &[{verbs_str}], coords: &[{coords_str}] }};"
        )
        .unwrap();
        self.paths.insert(key, name.clone());
        name
    }

    fn emit_dash(&mut self, dash: &[f32]) -> String {
        let id = self.alloc_id();
        let name = format!("DASH_{id}");
        let vals = dash
            .iter()
            .map(|v| fmt_f32(*v))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(self.statics, "static {name}: &[f32] = &[{vals}];").unwrap();
        name
    }

    fn emit_group_children(&mut self, icon_name: &str, group: &usvg::Group) -> Vec<String> {
        let mut ops = Vec::new();
        for node in group.children() {
            match node {
                usvg::Node::Group(g) => {
                    assert!(
                        g.filters().is_empty(),
                        "icon `{icon_name}` uses unsupported SVG filters"
                    );
                    assert!(
                        g.clip_path().is_none(),
                        "icon `{icon_name}` uses unsupported SVG clip-path"
                    );
                    assert!(
                        g.mask().is_none(),
                        "icon `{icon_name}` uses unsupported SVG mask"
                    );
                    let child_ops = self.emit_group_children(icon_name, g);
                    if child_ops.is_empty() {
                        continue;
                    }
                    if g.should_isolate() {
                        let ops_name = self.emit_ops_slice(&child_ops);
                        let Some(bb) = g.layer_bounding_box() else {
                            continue;
                        };
                        ops.push(format!(
                            "Op::Layer {{ transform: {}, bbox: [{}, {}, {}, {}], opacity: {}, blend_mode: {}, ops: {ops_name} }}",
                            fmt_transform(g.transform()),
                            fmt_f32(bb.left()),
                            fmt_f32(bb.top()),
                            fmt_f32(bb.right()),
                            fmt_f32(bb.bottom()),
                            fmt_f32(g.opacity().get()),
                            fmt_blend_mode(g.blend_mode()),
                        ));
                    } else if !g.transform().is_identity() {
                        let ops_name = self.emit_ops_slice(&child_ops);
                        ops.push(format!(
                            "Op::Group {{ transform: {}, ops: {ops_name} }}",
                            fmt_transform(g.transform()),
                        ));
                    } else {
                        ops.extend(child_ops);
                    }
                }
                usvg::Node::Path(p) => {
                    if !p.is_visible() {
                        continue;
                    }
                    let bounds = p.data().bounds();
                    let fill_op = p.fill().and_then(|fill| {
                        // Matches resvg::path::fill_path: zero-area bbox lines are skipped.
                        if bounds.width() == 0.0 || bounds.height() == 0.0 {
                            return None;
                        }
                        let color = match fill.paint() {
                            usvg::Paint::Color(c) => {
                                [c.red, c.green, c.blue, fill.opacity().to_u8()]
                            }
                            _ => panic!(
                                "icon `{icon_name}` uses unsupported fill paint (gradient or pattern)"
                            ),
                        };
                        let rule = match fill.rule() {
                            usvg::FillRule::NonZero => "tiny_skia::FillRule::Winding",
                            usvg::FillRule::EvenOdd => "tiny_skia::FillRule::EvenOdd",
                        };
                        Some((color, rule))
                    });
                    let stroke_op = p.stroke().map(|stroke| {
                        let color = match stroke.paint() {
                            usvg::Paint::Color(c) => {
                                [c.red, c.green, c.blue, stroke.opacity().to_u8()]
                            }
                            _ => panic!(
                                "icon `{icon_name}` uses unsupported stroke paint (gradient or pattern)"
                            ),
                        };
                        let line_cap = match stroke.linecap() {
                            usvg::LineCap::Butt => "tiny_skia::LineCap::Butt",
                            usvg::LineCap::Round => "tiny_skia::LineCap::Round",
                            usvg::LineCap::Square => "tiny_skia::LineCap::Square",
                        };
                        let line_join = match stroke.linejoin() {
                            usvg::LineJoin::Miter => "tiny_skia::LineJoin::Miter",
                            usvg::LineJoin::MiterClip => "tiny_skia::LineJoin::MiterClip",
                            usvg::LineJoin::Round => "tiny_skia::LineJoin::Round",
                            usvg::LineJoin::Bevel => "tiny_skia::LineJoin::Bevel",
                        };
                        let dash = stroke.dasharray().map(|list| {
                            let arr = self.emit_dash(list);
                            format!("Some(({arr}, {}))", fmt_f32(stroke.dashoffset()))
                        });
                        (
                            color,
                            stroke.width().get(),
                            stroke.miterlimit().get(),
                            line_cap,
                            line_join,
                            dash.unwrap_or_else(|| "None".to_string()),
                        )
                    });
                    if fill_op.is_none() && stroke_op.is_none() {
                        continue;
                    }
                    let path_ref = self.intern_path(p.data());
                    let aa = p.rendering_mode().use_shape_antialiasing();
                    let make_fill = |(c, rule): ([u8; 4], &str)| {
                        format!(
                            "Op::Fill {{ path: &{path_ref}, color: [{}, {}, {}, {}], rule: {rule}, anti_alias: {aa} }}",
                            c[0], c[1], c[2], c[3],
                        )
                    };
                    let make_stroke = |(c, w, miter, cap, join, dash): (
                        [u8; 4],
                        f32,
                        f32,
                        &str,
                        &str,
                        String,
                    )| {
                        format!(
                            "Op::Stroke {{ path: &{path_ref}, color: [{}, {}, {}, {}], style: StrokeStyle {{ width: {}, miter_limit: {}, line_cap: {cap}, line_join: {join}, dash: {dash} }}, anti_alias: {aa} }}",
                            c[0],
                            c[1],
                            c[2],
                            c[3],
                            fmt_f32(w),
                            fmt_f32(miter),
                        )
                    };
                    if p.paint_order() == usvg::PaintOrder::FillAndStroke {
                        if let Some(f) = fill_op {
                            ops.push(make_fill(f));
                        }
                        if let Some(s) = stroke_op {
                            ops.push(make_stroke(s));
                        }
                    } else {
                        if let Some(s) = stroke_op {
                            ops.push(make_stroke(s));
                        }
                        if let Some(f) = fill_op {
                            ops.push(make_fill(f));
                        }
                    }
                }
                usvg::Node::Image(_) => {
                    panic!("icon `{icon_name}` uses unsupported raster image node");
                }
                usvg::Node::Text(_) => {
                    panic!("icon `{icon_name}` uses unsupported text node");
                }
            }
        }
        ops
    }

    fn emit_ops_slice(&mut self, ops: &[String]) -> String {
        let id = self.alloc_id();
        let name = format!("OPS_{id}");
        writeln!(self.statics, "static {name}: &[Op] = &[").unwrap();
        for op in ops {
            writeln!(self.statics, "    {op},").unwrap();
        }
        writeln!(self.statics, "];").unwrap();
        name
    }

    fn emit_icon(&mut self, icon_name: &str, svg_bytes: &[u8]) -> String {
        let tree = usvg::Tree::from_data(
            svg_bytes,
            &usvg::Options::default(),
            &usvg::Resolvers::default(),
        )
        .unwrap_or_else(|e| panic!("failed to parse icon `{icon_name}`: {e}"));
        let root = tree.root();
        assert!(
            root.transform().is_identity(),
            "icon `{icon_name}` has non-identity root transform"
        );
        assert!(
            !root.should_isolate(),
            "icon `{icon_name}` has isolated root group"
        );
        assert!(
            root.filters().is_empty() && root.clip_path().is_none() && root.mask().is_none(),
            "icon `{icon_name}` uses unsupported root filter/clip/mask"
        );
        let ops = self.emit_group_children(icon_name, root);
        let ops_name = self.emit_ops_slice(&ops);
        let id = self.alloc_id();
        let data_name = format!("DATA_{id}");
        let view = tree.size();
        writeln!(
            self.statics,
            "static {data_name}: IconData = IconData {{ view: [{}, {}], ops: {ops_name} }};",
            fmt_f32(view.width()),
            fmt_f32(view.height()),
        )
        .unwrap();
        data_name
    }
}

pub fn generate() {
    println!("cargo:rerun-if-changed=build_icons.rs");
    let logo_path = Path::new("assets/logo.svg");
    let platform_path = Path::new("src/ui/components/platform_icons.rs");
    println!("cargo:rerun-if-changed={}", logo_path.display());
    println!("cargo:rerun-if-changed={}", platform_path.display());

    let mut emitter = Emitter::new();
    let mut consts = String::new();
    let mut test_entries: Vec<(String, String, String)> = Vec::new();

    for (name, raw_svg) in ui_icons() {
        let data = emitter.emit_icon(name, raw_svg.as_bytes());
        writeln!(consts, "pub const {name}: Icon = Icon {{ data: &{data} }};").unwrap();
        test_entries.push((name.to_string(), name.to_string(), format!("{raw_svg:?}")));
    }

    // Section header chevron, pre-rotated in 6-degree steps from 0 to 180.
    let mut chevron_items = Vec::with_capacity(31);
    for idx in 0..=30 {
        let step = idx * 6;
        let raw_svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"white\" stroke-width=\"2.4\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><g transform=\"rotate({step} 12 12)\"><polyline points=\"6 9 12 15 18 9\"/></g></svg>"
        );
        let label = format!("CHEVRON_{step}");
        let data = emitter.emit_icon(&label, raw_svg.as_bytes());
        chevron_items.push(format!("Icon {{ data: &{data} }}"));
        test_entries.push((label, format!("CHEVRON[{idx}]"), format!("{raw_svg:?}")));
    }
    writeln!(consts, "pub const CHEVRON: [Icon; 31] = [").unwrap();
    for item in &chevron_items {
        writeln!(consts, "    {item},").unwrap();
    }
    writeln!(consts, "];").unwrap();

    // Onboarding hero logo (`assets/logo.svg`).
    let logo_bytes = std::fs::read(logo_path).expect("read assets/logo.svg");
    let logo_data = emitter.emit_icon("LOGO", &logo_bytes);
    writeln!(
        consts,
        "pub const LOGO: Icon = Icon {{ data: &{logo_data} }};"
    )
    .unwrap();
    test_entries.push((
        "LOGO".to_string(),
        "LOGO".to_string(),
        "include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/assets/logo.svg\"))".to_string(),
    ));

    // Platform marks parsed directly from `platform_icons.rs`.
    let platform_src = std::fs::read_to_string(platform_path).expect("read platform_icons.rs");
    let marks = parse_platform_marks(&platform_src);
    let mut seen_hashes = HashMap::new();
    let mut match_arms = String::new();
    for (id, d) in &marks {
        let hash = fnv1a(d.as_bytes());
        match seen_hashes.insert(hash, d) {
            // Two platforms may share one mark.
            Some(prev) if prev == d => continue,
            Some(_) => panic!("the mark of `{id}` hashes like another one"),
            None => {}
        }
        let raw_svg = fill_path(d);
        let label = format!("platform:{id}");
        let data = emitter.emit_icon(&label, raw_svg.as_bytes());
        writeln!(
            match_arms,
            "        0x{hash:016x} => Icon {{ data: &{data} }},"
        )
        .unwrap();
        test_entries.push((
            label,
            format!("Icon {{ data: &{data} }}"),
            format!("{raw_svg:?}"),
        ));
    }

    let mut out = String::new();
    out.push_str("// Generated by build_icons.rs. Do not edit by hand.\n\n");
    out.push_str(&emitter.statics);
    out.push('\n');
    out.push_str(&consts);
    out.push('\n');
    writeln!(
        out,
        "pub(crate) const fn platform_mark(hash: u64) -> Icon {{"
    )
    .unwrap();
    writeln!(out, "    match hash {{").unwrap();
    out.push_str(&match_arms);
    writeln!(out, "        _ => panic!(\"unknown platform mark hash\"),").unwrap();
    writeln!(out, "    }}").unwrap();
    writeln!(out, "}}").unwrap();

    out.push_str("\n#[cfg(test)]\npub(crate) const ALL_TEST_SVGS: &[(&str, Icon, &str)] = &[\n");
    for (label, icon_expr, svg_expr) in &test_entries {
        writeln!(out, "    ({label:?}, {icon_expr}, {svg_expr}),").unwrap();
    }
    out.push_str("];\n");

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let dest = Path::new(&out_dir).join("icons_gen.rs");
    std::fs::write(&dest, out).expect("write icons_gen.rs");
}
