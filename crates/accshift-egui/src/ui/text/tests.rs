#[cfg(windows)]
use egui::FontFamily;
use egui::{pos2, vec2, Color32, Context, Rect};

use super::book::book;
#[cfg(windows)]
use super::book::{resolve, resolve_fallback};
use super::faces::FaceMetrics;
use super::fallback::{fallback_kinds, needs_cjk_faces, Fallback};
use super::fontconfig;
use super::layout::{char_offsets, trim, MAX_CACHE_ENTRIES};
use super::style::text_field_device;
use super::*;

// The widths are Segoe UI's, a face only Windows ships.
#[cfg(windows)]
#[test]
fn tabular_nums_give_blinks_widths() {
    // Widths from a probe of `font-variant-numeric: tabular-nums` in
    // WebView2, 9px 600 in the UI stack: the figures share one advance.
    let ctx = Context::default();
    install(&ctx, false);
    let plain = TextStyle::new(9.0, 600);
    let tabular = plain.clone().tabular_nums();
    let mut got = Vec::new();
    for t in 0..2 {
        let input = egui::RawInput {
            time: Some(f64::from(t)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            got = [
                (&plain, "3120/5000", 42.328_125),
                (&plain, "1111", 14.484_375),
                (&tabular, "3120/5000", 43.703_125),
                (&tabular, "4999/5000", 43.703_125),
                (&tabular, "1111", 20.0),
                (&tabular, "0000", 20.0),
            ]
            .iter()
            .map(|(style, s, want)| (*s, measure(ui.ctx(), s, style), *want))
            .collect();
        });
        out.textures_delta.clear();
    }
    for (s, w, want) in got {
        let w = w.expect("faces loaded on the second frame");
        assert!((w - want).abs() < 0.02, "{s}: {w} against {want}");
    }
}

#[test]
fn text_fields_match_blinks_intrinsic_width() {
    // A `size` 20 field in Segoe UI ("x" 940, "0" 1171, glyph box 5267
    // per 2048 em), measured on WebView2 per device font size.
    for (ppem, want) in [
        (12.0, 145.0),
        (13.0, 147.0),
        (14.0, 159.0),
        (15.0, 172.0),
        (16.0, 181.0),
        (17.0, 196.0),
        (18.0, 203.0),
        (19.0, 220.0),
        (20.0, 226.0),
        (21.0, 244.0),
        (24.0, 272.0),
    ] {
        let em = |u: f32| u / 2048.0 * ppem;
        let got = text_field_device(em(940.0), em(1171.0), em(5267.0));
        assert_eq!(got, want, "{ppem} px");
    }
}

fn segoe() -> FaceMetrics {
    FaceMetrics {
        units_per_em: 2048.0,
        ascent: 2210.0,
        descent: 514.0,
        line_gap: 0.0,
        glyph_box: 5267.0,
        x_height: 1062.0,
        gasp: Default::default(),
        gasp_len: 0,
    }
}

#[test]
fn line_boxes_match_the_probe() {
    // From typography-{100,125,150}/probe.json, WebView2 at a real device
    // scale factor: (scale, size, line-height, baseline in device px).
    for (scale, size, lh, baseline) in [
        (1.0, 8.0, LineHeight::Number(1.0), 7.0),
        (1.0, 9.0, LineHeight::Number(1.5), 10.0),
        (1.0, 9.0, LineHeight::Number(1.2), 9.0),
        (1.0, 9.0, LineHeight::Number(1.0), 8.0),
        (1.0, 10.0, LineHeight::Px(13.0), 10.0),
        (1.0, 11.0, LineHeight::Number(1.45), 12.0),
        (1.0, 12.0, LineHeight::Number(1.5), 14.0),
        (1.0, 12.0, LineHeight::Number(1.55), 14.0),
        (1.0, 12.5, LineHeight::Number(1.6), 15.0),
        (1.0, 14.0, LineHeight::Number(1.0), 12.0),
        (1.0, 16.0, LineHeight::Number(1.5), 18.0),
        (1.25, 8.0, LineHeight::Number(1.0), 9.0),
        (1.25, 9.0, LineHeight::Number(1.2), 11.0),
        (1.25, 10.0, LineHeight::Px(13.0), 13.0),
        (1.25, 11.0, LineHeight::Number(1.45), 15.0),
        (1.25, 12.0, LineHeight::Number(1.0), 13.0),
        (1.25, 16.0, LineHeight::Number(1.5), 23.0),
        (1.5, 8.0, LineHeight::Number(1.0), 11.0),
        (1.5, 9.0, LineHeight::Number(1.5), 16.0),
        (1.5, 9.0, LineHeight::Number(1.2), 14.0),
        (1.5, 10.0, LineHeight::Px(13.0), 15.0),
        (1.5, 11.0, LineHeight::Number(1.45), 18.0),
        (1.5, 12.0, LineHeight::Number(1.5), 20.0),
    ] {
        let lb = LineBox::new(&segoe(), size, lh, scale);
        assert_eq!(lb.baseline * scale, baseline, "{size}px {lh:?} at {scale}");
    }
    assert_eq!(
        LineBox::new(&segoe(), 12.0, LineHeight::Normal, 1.0).height,
        16.0
    );
}

/// Runs `frames` frames, `f` drawing in each; what the last returned.
fn frames<T>(ctx: &Context, frames: u32, mut f: impl FnMut(&Context) -> T) -> T {
    let mut last = None;
    for t in 0..frames {
        let input = egui::RawInput {
            time: Some(f64::from(t)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| last = Some(f(ui.ctx())));
        out.textures_delta.clear();
    }
    last.expect("at least one frame")
}

fn family_count(ctx: &Context) -> usize {
    book(ctx).lock().unwrap().families.len()
}

fn at(x: f32) -> Rect {
    Rect::from_min_size(pos2(x, 0.0), vec2(f32::INFINITY, 0.0))
}

#[test]
fn kana_loads_the_cjk_faces() {
    let ctx = Context::default();
    install(&ctx, false);
    let first = frames(&ctx, 1, |ctx| {
        layout(
            ctx,
            "\u{3042}\u{3044}\u{3046}",
            &TextStyle::new(13.0, 400),
            at(0.0),
        )
    });
    assert!(first.is_none(), "no tofu frame while the faces bind");
    assert!(book(&ctx).lock().unwrap().cjk);
    let second = frames(&ctx, 1, |ctx| {
        layout(ctx, "\u{30AB}\u{30BF}", &TextStyle::new(13.0, 400), at(0.0))
    });
    assert!(second.is_some());
}

#[test]
fn chinese_install_lays_han_out_without_new_families() {
    let ctx = Context::default();
    install(&ctx, true);
    let before = family_count(&ctx);
    let laid = frames(&ctx, 1, |ctx| {
        [13.0, 22.0].iter().all(|&size| {
            [400, 600, 700].iter().all(|&weight| {
                layout(
                    ctx,
                    "\u{8D26}\u{53F7}",
                    &TextStyle::new(size, weight),
                    at(0.0),
                )
                .is_some()
            })
        })
    });
    assert!(laid, "Han text lays out on the first frame");
    assert_eq!(family_count(&ctx), before, "no family added mid frame");
}

#[test]
fn han_on_demand_keeps_the_warmed_sizes() {
    let ctx = Context::default();
    install(&ctx, false);
    let han = "\u{8BBE}\u{7F6E}";
    frames(&ctx, 1, |ctx| {
        layout(ctx, han, &TextStyle::new(13.0, 400), at(0.0))
    });
    let warmed = family_count(&ctx);
    let laid = frames(&ctx, 1, |ctx| {
        [9.0, 13.0, 22.0, 30.0].iter().all(|&size| {
            [400, 600, 700]
                .iter()
                .all(|&weight| layout(ctx, han, &TextStyle::new(size, weight), at(0.0)).is_some())
        })
    });
    assert!(laid, "every UI size is bound the frame after");
    assert_eq!(family_count(&ctx), warmed, "no size adds a family");
}

#[test]
fn emoji_sequences_and_hangul_get_their_own_runs() {
    use Fallback::*;
    assert_eq!(
        fallback_kinds("a\u{1F600}\u{200D}\u{1F525}\u{FE0F}\u{AC00}\u{3042}\u{2192}"),
        vec![None, Emoji, Emoji, Emoji, Emoji, Hangul, None, Math]
    );
    assert_eq!(fallback_kinds("\u{FE0F}a"), vec![None, None]);
    assert!(needs_cjk_faces('\u{3042}') && needs_cjk_faces('\u{30AB}'));
    assert!(needs_cjk_faces('\u{20000}') && needs_cjk_faces('\u{8D26}'));
    assert!(!needs_cjk_faces('\u{AC00}') && !needs_cjk_faces('a'));
}

/// On Linux the sans fontconfig answers may hold no arrow, dingbat or
/// Hangul (Noto Sans, Ubuntu's default, has none of them) and egui's own
/// fonts have no arrow either: each of those kinds names a face
/// fontconfig is asked for.
#[test]
fn symbol_kinds_name_a_face_fontconfig_finds() {
    for kind in [Fallback::Math, Fallback::Symbol, Fallback::Hangul] {
        let asked = kind
            .faces()
            .iter()
            .any(|face| fontconfig::QUERIES.iter().any(|q| q.names.contains(face)));
        assert!(asked, "{kind:?} has no face on Linux");
    }
}

/// Whether a face of `family` maps `c`, and DirectWrite draws it.
#[cfg(windows)]
fn covers(ctx: &Context, family: &FontFamily, c: char) -> bool {
    use skrifa::MetadataProvider as _;
    let FontFamily::Name(name) = family else {
        return false;
    };
    let book = book(ctx);
    let b = book.lock().unwrap();
    b.families.get(&**name).into_iter().flatten().any(|key| {
        b.faces.get(key).is_some_and(|d| {
            let font = skrifa::FontRef::from_index((*d.font).as_ref(), d.index).unwrap();
            font.charmap().map(c).is_some_and(|glyph| {
                let request = egui::epaint::text::FaceGlyphRequest {
                    glyph_id: glyph.to_u32() as u16,
                    ppem: 13.0,
                    x_offset: 0.0,
                };
                let rasterizer = d.face_rasterizer.as_ref().unwrap();
                rasterizer
                    .0
                    .rasterize(&request)
                    .is_some_and(|image| image.coverage.iter().any(|&c| c > 0))
            })
        })
    })
}

#[cfg(windows)]
#[test]
fn emoji_hangul_and_kana_have_a_face_on_windows() {
    let ctx = Context::default();
    install(&ctx, false);
    let style = TextStyle::new(13.0, 400);
    let laid = frames(&ctx, 4, |ctx| {
        layout(ctx, "a\u{1F600}\u{AC00}\u{3042}", &style, at(0.0)).is_some()
    });
    assert!(laid);
    let ppem = 13.0 * ctx.pixels_per_point();
    let primary = resolve(&ctx, &style.family, 400, ppem).unwrap().family;
    for (c, kind) in [
        ('a', Fallback::None),
        ('\u{3042}', Fallback::None),
        ('\u{1F600}', Fallback::Emoji),
        ('\u{AC00}', Fallback::Hangul),
    ] {
        let family = match kind {
            Fallback::None => primary.clone(),
            kind => resolve_fallback(&ctx, &style.family, 400, ppem, kind).unwrap(),
        };
        assert!(covers(&ctx, &family, c), "U+{:04X} has no face", c as u32);
    }
}

/// Lays `text` out frame after frame, up to 10 s, until every character
/// has a face; whether they do.
#[cfg(any(windows, target_os = "macos"))]
fn drawn_in_time(ctx: &Context, text: &str) -> bool {
    let style = TextStyle::new(13.0, 500);
    let font = |ctx: &Context| {
        let family = super::book::resolve(ctx, &style.family, 500, 13.0)?.family;
        Some(egui::FontId::new(13.0, family))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let drawn = frames(ctx, 1, |ctx| {
            layout(ctx, text, &style, at(0.0)).is_some()
                && font(ctx).is_some_and(|id| ctx.fonts_mut(|f| f.has_glyphs(&id, text)))
        });
        if drawn || std::time::Instant::now() > deadline {
            return drawn;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Neither Segoe UI nor San Francisco has these scripts, and every Windows
/// and macOS ships a face that does.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn names_in_any_script_get_a_face() {
    let ctx = Context::default();
    install(&ctx, false);
    for name in [
        "\u{E2A}\u{E21}\u{E0A}\u{E32}\u{E22}",
        "\u{905}\u{930}\u{94D}\u{91C}\u{941}\u{928}",
        "\u{645}\u{631}\u{64A}\u{645}",
    ] {
        assert!(drawn_in_time(&ctx, name), "{name:?} has no face");
    }
}

/// U+10380, a cuneiform letter no UI face, bundled face or egui font has.
const NO_FACE: &str = "\u{10380}";

/// What a search answers in these tests.
fn found_face() -> super::faces::Entry {
    super::faces::Entry {
        source: super::faces::Source::Bundled("Found.ttf", super::faces::VT323),
        index: 0,
        weight: 400,
    }
}

/// Whether every family ends with [`found_face`].
fn closed_by_found(ctx: &Context) -> bool {
    ctx.fonts(|f| {
        f.definitions()
            .families
            .values()
            .all(|keys| keys.last().is_some_and(|key| key.starts_with("Found.ttf")))
    })
}

/// Installs the fonts with `find` instead of the system's answer and draws
/// [`NO_FACE`] at three weights until `done`, for 10 s at most.
fn draw_no_face(find: super::missing::Find, done: impl Fn(&Context) -> bool) -> Context {
    let ctx = Context::default();
    install(&ctx, false);
    let styles = [400, 500, 700].map(|weight| TextStyle::new(13.0, weight));
    // Where 500 is a face of its own (San Francisco), its family is only
    // there from the second frame.
    frames(&ctx, 2, |ctx| {
        for style in &styles {
            layout(ctx, "covered", style, at(0.0));
        }
    });
    book(&ctx).lock().unwrap().find = find;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done(&ctx) && std::time::Instant::now() < deadline {
        frames(&ctx, 1, |ctx| {
            for style in &styles {
                let laid = layout(ctx, NO_FACE, style, at(0.0));
                assert!(
                    laid.is_some(),
                    "the text shows while its face is looked for"
                );
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    ctx
}

#[test]
fn a_character_without_a_face_is_asked_for_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let ctx = draw_no_face(
        |c| {
            assert!(std::thread::current().name() == Some("font-fallback"));
            // A desktop without a Japanese face gets asked for the kana too.
            if NO_FACE.contains(c) {
                ASKED.fetch_add(1, Ordering::SeqCst);
            }
            Vec::new()
        },
        |_| ASKED.load(Ordering::SeqCst) > 0,
    );
    // The CJK faces rebuild every font: the answer outlives them.
    frames(&ctx, 6, |ctx| {
        for text in [NO_FACE, "\u{3042}", "covered"] {
            layout(ctx, text, &TextStyle::new(13.0, 600), at(0.0));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    });
    assert_eq!(ASKED.load(Ordering::SeqCst), 1);
}

/// A first frame shows many names at once: each must not start processes of
/// its own.
#[test]
fn one_search_runs_at_a_time() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static RUNNING: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    static DONE: AtomicUsize = AtomicUsize::new(0);
    let ctx = Context::default();
    install(&ctx, false);
    book(&ctx).lock().unwrap().find = |_| {
        MOST.fetch_max(RUNNING.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(20));
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        DONE.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    };
    let names: Vec<String> = ('\u{10380}'..'\u{10388}').map(String::from).collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while DONE.load(Ordering::SeqCst) < names.len() && std::time::Instant::now() < deadline {
        frames(&ctx, 1, |ctx| {
            for name in &names {
                layout(ctx, name, &TextStyle::new(13.0, 600), at(0.0));
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(DONE.load(Ordering::SeqCst), names.len());
    assert_eq!(MOST.load(Ordering::SeqCst), 1, "searches at the same time");
}

/// A frame full of names in several scripts: the first face found draws its
/// own at once, without waiting for the other searches.
#[test]
fn a_face_joins_while_other_searches_run() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static JOINED: AtomicBool = AtomicBool::new(false);
    static LATE: AtomicBool = AtomicBool::new(false);
    let ctx = Context::default();
    install(&ctx, false);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    book(&ctx).lock().unwrap().find = |c| {
        if c == '\u{10380}' {
            return vec![found_face()];
        }
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !JOINED.load(Ordering::SeqCst) {
            if std::time::Instant::now() > limit {
                LATE.store(true, Ordering::SeqCst);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Vec::new()
    };
    while !JOINED.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        let joined = frames(&ctx, 1, |ctx| {
            layout(
                ctx,
                "\u{10380}\u{16A0}\u{10330}",
                &TextStyle::new(13.0, 500),
                at(0.0),
            );
            closed_by_found(ctx)
        });
        JOINED.fetch_or(joined, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(JOINED.load(Ordering::SeqCst), "the face never joined");
    assert!(
        !LATE.load(Ordering::SeqCst),
        "it waited for the other search"
    );
}

/// A name can hold anything: characters no font agrees on are not searched,
/// and neither is an endless list of them.
#[test]
fn searches_are_bounded() {
    use super::missing::{Missing, MOST_ASKED};
    let missing = Missing::default();
    assert!(!missing.ask('\u{E000}'), "private use");
    assert!(!missing.ask('\u{F0000}'), "private use, plane 15");
    let asked = (0x10380..0x12380)
        .filter_map(char::from_u32)
        .filter(|c| missing.ask(*c))
        .count();
    assert_eq!(asked, MOST_ASKED);
}

/// A search that dies takes neither the characters that wait with it nor the
/// next search away.
#[test]
fn a_search_that_dies_lets_the_next_one_start() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static AGAIN: AtomicBool = AtomicBool::new(false);
    let ctx = Context::default();
    install(&ctx, false);
    book(&ctx).lock().unwrap().find = |c| {
        assert!(c != '\u{10380}', "a font file that cannot be read");
        AGAIN.store(true, Ordering::SeqCst);
        Vec::new()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !AGAIN.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        frames(&ctx, 1, |ctx| {
            layout(
                ctx,
                "\u{10380}\u{10381}",
                &TextStyle::new(13.0, 500),
                at(0.0),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        AGAIN.load(Ordering::SeqCst),
        "no search after the failed one"
    );
}

#[test]
fn a_found_face_closes_every_family_under_its_name() {
    // Every layout of these frames is drawn: no family changes its name.
    let ctx = draw_no_face(
        |_| vec![found_face()],
        |ctx| ctx.cumulative_pass_nr() > 0 && closed_by_found(ctx),
    );
    assert!(closed_by_found(&ctx));
}

/// egui shapes a right to left word itself and lists its glyphs from the
/// left: the galley of a scaled card must come from the text, not from them.
#[test]
fn a_transform_keeps_a_right_to_left_word() {
    let ctx = Context::default();
    install(&ctx, false);
    let style = TextStyle::new(13.0, 400);
    let drawn = |ctx: &Context| -> Vec<char> {
        let laid = layout(ctx, "\u{645}\u{631}\u{64A}\u{645}", &style, at(0.0)).unwrap();
        let glyphs = laid.galley.rows.iter().flat_map(|r| &r.row.glyphs);
        glyphs.map(|g| g.chr).collect()
    };
    let (plain, scaled) = frames(&ctx, 2, |ctx| {
        let plain = drawn(ctx);
        let half = egui::emath::TSTransform::from_scaling(0.5);
        set_transform(ctx, Some(half));
        let scaled = drawn(ctx);
        set_transform(ctx, None);
        (plain, scaled)
    });
    assert_eq!(plain, scaled);
}

/// Each row's glyphs, as a character and an advance: a mark drawn before its
/// letter, or a word drawn from the right, changes them.
#[cfg(any(windows, target_os = "macos"))]
fn drawn_rows(laid: &TextLayout) -> Vec<Vec<(char, f32)>> {
    let rows = laid.galley.rows.iter();
    rows.map(|r| {
        r.row
            .glyphs
            .iter()
            .map(|g| (g.chr, g.advance_width))
            .collect()
    })
    .collect()
}

#[cfg(any(windows, target_os = "macos"))]
fn same_glyphs(got: &[(char, f32)], want: &[(char, f32)]) -> bool {
    got.len() == want.len()
        && got
            .iter()
            .zip(want)
            .all(|(g, w)| g.0 == w.0 && (g.1 - w.1).abs() < 0.01)
}

/// The glyphs of an Indic or Arabic name are not its characters in order: a
/// line that wraps or is cut must show the ones the whole name has, scaled
/// or not.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_wrapped_or_cut_name_keeps_its_glyphs() {
    let ctx = Context::default();
    install(&ctx, false);
    let whole = TextStyle::new(13.0, 500);
    let mut wrapped = whole.clone();
    wrapped.nowrap = false;
    let mut cut = whole.clone();
    cut.nowrap = true;
    cut.ellipsis = true;
    let narrow = Rect::from_min_size(pos2(0.3, 0.0), vec2(44.0, 0.0));
    for name in [
        "\u{905}\u{930}\u{94D}\u{91C}\u{941}\u{928} \u{915}\u{93F}\u{930}\u{923} \u{938}\u{93F}\u{902}\u{939}",
        "\u{645}\u{62D}\u{645}\u{62F} \u{627}\u{644}\u{623}\u{645}\u{64A}\u{646}",
        "Jean Dupont Martin",
    ] {
        assert!(drawn_in_time(&ctx, name), "{name:?} has no face");
        for scale in [1.0, 0.75] {
            let [whole, wrapped, cut] = frames(&ctx, 1, |ctx| {
                let scaled = egui::emath::TSTransform::from_scaling(scale);
                set_transform(ctx, Some(scaled));
                let rows = [(&whole, at(0.0)), (&wrapped, narrow), (&cut, narrow)]
                    .map(|(style, rect)| drawn_rows(&layout(ctx, name, style, rect).unwrap()));
                set_transform(ctx, None);
                rows
            });
            assert!(wrapped.len() > 1, "{name:?} fits on a line");
            assert!(
                same_glyphs(&wrapped.concat(), &whole[0]),
                "{name:?} wrapped at {scale}: {wrapped:?} against {whole:?}"
            );
            let (dots, kept) = cut[0].split_last().unwrap();
            assert_eq!(dots.0, '\u{2026}');
            assert!(
                !kept.is_empty() && same_glyphs(kept, &whole[0][..kept.len()]),
                "{name:?} cut at {scale}: {cut:?} against {whole:?}"
            );
        }
    }
}

#[test]
fn caret_offsets_pair_glyphs_and_characters() {
    // One glyph per character.
    assert_eq!(
        char_offsets("ab", &[('a', 0.0), ('b', 5.0)], 9.0),
        vec![0.0, 5.0, 9.0]
    );
    // A dropped combining mark sits where the next glyph starts.
    assert_eq!(
        char_offsets("e\u{1AB0}x", &[('e', 0.0), ('x', 6.0)], 11.0),
        vec![0.0, 6.0, 6.0, 11.0]
    );
    // Two glyphs for one character, and a case mapping.
    assert_eq!(
        char_offsets("ka", &[('k', 0.0), ('k', 2.0), ('A', 5.0)], 9.0),
        vec![0.0, 5.0, 9.0]
    );
    assert_eq!(
        char_offsets("\u{DF}b", &[('S', 0.0), ('S', 4.0), ('B', 8.0)], 12.0),
        vec![0.0, 8.0, 12.0]
    );
}

#[test]
fn caret_offsets_of_a_large_paste_are_linear() {
    // Upper case turns every sharp s into "SS": more glyphs than
    // characters, the case that measured every prefix.
    let ctx = Context::default();
    install(&ctx, false);
    let style = TextStyle::new(13.0, 400).transform(TextTransform::Uppercase);
    let text = "a\u{DF}".repeat(1500);
    let n = text.chars().count();
    frames(&ctx, 2, |ctx| measure(ctx, "a", &style));
    let started = std::time::Instant::now();
    let got = frames(&ctx, 1, |ctx| offsets(ctx, &text, &style)).expect("laid out");
    let took = started.elapsed();
    assert_eq!(got.len(), n + 1);
    assert!(got.windows(2).all(|w| w[0] <= w[1]), "offsets only grow");
    assert!(took.as_secs_f32() < 5.0, "{took:?} for {n} characters");
}

#[test]
fn css_styles() {
    let s = TextStyle::from_css(
        "left: 3px; font-size: 9px; font-weight: 700; line-height: 1.2; letter-spacing: 0.08em; text-transform: uppercase; color: #7c7c88",
    )
    .unwrap();
    assert_eq!(s.size, 9.0);
    assert_eq!(s.weight, 700);
    assert_eq!(s.line_height, LineHeight::Number(1.2));
    assert!((s.letter_spacing - 0.72).abs() < 1e-6);
    assert_eq!(s.transform, TextTransform::Uppercase);
    assert_eq!(s.color, Color32::from_rgb(0x7c, 0x7c, 0x88));
    assert_eq!(s.transformed("Startup"), "STARTUP");
}

#[test]
fn layout_cache_invalidates_on_font_and_style_changes() {
    let ctx = Context::default();
    install(&ctx, false);
    let style = TextStyle::new(13.0, 400).color(Color32::WHITE);
    let r0 = Rect::from_min_size(pos2(10.0, 20.25), vec2(200.0, 20.0));
    let first = frames(&ctx, 2, |ctx| layout(ctx, "AccShift", &style, r0)).expect("laid out");
    let second = frames(&ctx, 1, |ctx| layout(ctx, "AccShift", &style, r0)).expect("cached");
    assert!(
        std::sync::Arc::ptr_eq(&first.galley, &second.galley),
        "unchanged layout should hit the cache"
    );

    // Shifting y by an integer at ppp = 1.0 reuses the galley with updated pos.y.
    let scrolled_pos = Rect::from_min_size(pos2(10.0, 84.25), vec2(200.0, 20.0));
    let scrolled_neg = Rect::from_min_size(pos2(10.0, -43.75), vec2(200.0, 20.0));
    let a = frames(&ctx, 1, |ctx| layout(ctx, "AccShift", &style, scrolled_pos)).unwrap();
    let b = frames(&ctx, 1, |ctx| layout(ctx, "AccShift", &style, scrolled_neg)).unwrap();
    assert!(std::sync::Arc::ptr_eq(&first.galley, &a.galley));
    assert!(std::sync::Arc::ptr_eq(&first.galley, &b.galley));
    assert_eq!(a.pos.y, 84.0);
    assert_eq!(b.pos.y, -44.0);

    // Changing colour or size must miss and return updated output.
    let red = style.clone().color(Color32::from_rgb(200, 40, 40));
    let laid_red = frames(&ctx, 1, |ctx| layout(ctx, "AccShift", &red, r0)).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&first.galley, &laid_red.galley));
    assert_eq!(
        laid_red.galley.rows[0].row.visuals.mesh.vertices[0].color,
        Color32::from_rgb(200, 40, 40)
    );

    // Changing FontDefinitions must invalidate cached layouts.
    let mut defs = ctx.fonts(|f| f.definitions().clone());
    defs.families
        .insert(egui::FontFamily::Name("cache-test-sentinel".into()), vec![]);
    ctx.set_fonts(defs);
    let after_fonts = frames(&ctx, 1, |ctx| layout(ctx, "AccShift", &style, r0)).unwrap();
    assert!(
        !std::sync::Arc::ptr_eq(&first.galley, &after_fonts.galley),
        "font definition change must invalidate cached galleys"
    );
}

#[test]
fn a_cached_text_holds_the_fonts_until_the_end_of_its_pass() {
    let ctx = Context::default();
    install(&ctx, false);
    let style = TextStyle::new(13.0, 400).color(Color32::WHITE);
    let new_family = egui::FontFamily::Name("cache-test-sentinel".into());
    let bound = |ctx: &Context| ctx.fonts(|f| f.definitions().families.contains_key(&new_family));
    let mut defs = frames(&ctx, 2, |ctx| {
        layout(ctx, "AccShift", &style, at(0.0)).expect("laid out");
        ctx.fonts(|f| f.definitions().clone())
    });
    defs.families.insert(new_family.clone(), vec![]);
    let (before, during) = frames(&ctx, 1, |ctx| {
        layout(ctx, "AccShift", &style, at(0.0)).expect("cached");
        let before = ctx.fonts(|f| f.galley_generation());
        ctx.set_fonts(defs.clone());
        assert!(!bound(ctx), "the text drawn above would lose its glyphs");
        (before, ctx.fonts(|f| f.galley_generation()))
    });
    assert_eq!(before, during);
    assert!(
        frames(&ctx, 1, bound),
        "the new fonts apply in the next pass"
    );
}

#[test]
fn a_full_atlas_drops_the_cached_texts() {
    let ctx = Context::default();
    install(&ctx, false);
    let style = TextStyle::new(13.0, 400).color(Color32::WHITE);
    let laid = |ctx: &Context| layout(ctx, "AccShift", &style, at(0.0)).expect("laid out");
    let first = frames(&ctx, 2, laid);
    // Text laid out by egui itself fills the atlas, unseen by the cache.
    frames(&ctx, 1, |ctx| {
        laid(ctx);
        ctx.fonts_mut(|f| {
            let mut size = 100.0;
            while f.font_atlas_fill_ratio() <= 0.8 {
                let font = egui::FontId::proportional(size);
                f.layout_no_wrap("ABCDEFGHKMNOPQRSUVWXYZ".into(), font, Color32::WHITE);
                size += 1.0;
                assert!(size < 1000.0, "the atlas never fills");
            }
        });
    });
    let after = frames(&ctx, 1, laid);
    assert!(
        !std::sync::Arc::ptr_eq(&first.galley, &after.galley),
        "a cleared atlas must drop the cached galleys"
    );
}

#[test]
fn a_full_cache_keeps_the_texts_of_the_pass_before() {
    // A list scrolled at 150 %: each pass lays its rows out at new positions.
    let mut entries = std::collections::HashMap::new();
    let old = MAX_CACHE_ENTRIES as u64;
    entries.extend((0..old).map(|key| (key, 9)));
    entries.extend((old..old + 50).map(|key| (key, 10)));
    trim(&mut entries, 11, |last_pass| *last_pass);
    assert_eq!(entries.len(), 50);
    assert!(entries.values().all(|last_pass| *last_pass == 10));
}
