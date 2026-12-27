use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use egui::epaint::text::{FontTweak, HintingTarget, SmoothHinting, TextOptions, VariationCoords};
use egui::{Context, FontData, FontDefinitions, FontFamily, Id};

#[cfg(windows)]
use super::dwrite;
use super::faces::{self, Catalog, Choice, FaceMetrics, Source};
use super::fallback::Fallback;
use super::missing::{self, Faces, Find, Missing};
use super::{gamma, SEMIBOLD, UI_STACK};
use crate::ui::css;

/// The size the `Proportional` and [`SEMIBOLD`] aliases are drawn at, for
/// their gasp behaviour: the UI's 13 px.
const ALIAS_PPEM: f32 = 13.0;

/// The faces loaded so far and the egui families made of them.
pub(super) struct Book {
    /// The CJK faces join the families (set once Han or kana shows up).
    pub(super) cjk: bool,
    /// Stack families closed by a [`Fallback`]'s faces, by stack,
    /// weight, ppem and kind.
    fallbacks: HashMap<(Arc<str>, u16, u16, Fallback), Option<FontFamily>>,
    /// egui fonts by name: a face and its gasp behaviour.
    #[cfg_attr(not(all(test, windows)), allow(dead_code))]
    pub(super) faces: HashMap<String, Arc<FontData>>,
    /// Metrics by face.
    metrics: HashMap<String, FaceMetrics>,
    /// egui family name to its face keys, in fallback order.
    pub(super) families: BTreeMap<String, Vec<String>>,
    /// By stack, weight and ppem.
    resolved: HashMap<(Arc<str>, u16, u16), Option<Resolved>>,
    /// Faces of egui's `Proportional` family (its own widgets).
    proportional: Vec<String>,
    /// Faces of the UI stack at 600 ([`SEMIBOLD`]).
    semibold: Vec<String>,
    /// The characters no face has, noted by egui's layout.
    missing: Arc<Missing>,
    /// How their faces are found.
    pub(super) find: Find,
    /// The faces found for them. They close every family.
    found: Vec<Faces>,
    /// What each family of `families` draws, for its `found` faces: its
    /// weight, and its size nearest to [`ALIAS_PPEM`].
    drawn_at: HashMap<String, (u16, u16)>,
    dirty: bool,
}

#[derive(Clone)]
pub(super) struct Resolved {
    pub(super) family: FontFamily,
    pub(super) metrics: FaceMetrics,
}

type SharedBook = Arc<Mutex<Book>>;

impl Book {
    fn new(cjk: bool) -> Self {
        Self {
            cjk,
            fallbacks: HashMap::new(),
            faces: HashMap::new(),
            metrics: HashMap::new(),
            families: BTreeMap::new(),
            resolved: HashMap::new(),
            proportional: Vec::new(),
            semibold: Vec::new(),
            missing: Arc::default(),
            find: missing::find,
            found: Vec::new(),
            drawn_at: HashMap::new(),
            dirty: false,
        }
    }
}

pub(super) fn book(ctx: &Context) -> SharedBook {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::unique("accshift.ui.text.book"), || {
            Arc::new(Mutex::new(Book::new(false)))
        })
        .clone()
    })
}

/// Face file bytes, mapped once per process and kept for its lifetime (egui
/// holds them as long as the fonts live).
pub(super) fn bytes(source: &Source) -> Option<&'static [u8]> {
    type Files = Mutex<HashMap<PathBuf, Option<&'static [u8]>>>;
    static FILES: OnceLock<Files> = OnceLock::new();
    match source {
        Source::Bundled(_, bytes) => Some(bytes),
        Source::File(path) => {
            let mut files = FILES.get_or_init(Default::default).lock().ok()?;
            *files.entry(path.clone()).or_insert_with(|| {
                let file = std::fs::File::open(path).ok()?;
                // SAFETY: the mapping is read only and lives as long as the
                // process. A font file is not rewritten in place while it is
                // in use: Windows refuses to truncate a mapped file, and font
                // packages elsewhere replace files by rename, which leaves
                // this mapping on the old one.
                let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
                crate::bench::mark_with(
                    "font_file",
                    &format!(
                        "\"name\":{:?},\"bytes\":{}",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        map.len()
                    ),
                );
                Some(&**Box::leak(Box::new(map)))
            })
        }
    }
}

impl Book {
    /// Loads a face as drawn at `ppem` device px: its egui font name and
    /// metrics. A face gets one egui font per `gasp` behaviour (vertical
    /// smoothing or not), so a family draws each size like DirectWrite.
    fn load(&mut self, choice: &Choice, ppem: f32) -> Option<(String, FaceMetrics)> {
        let base = choice.key();
        let data = bytes(&choice.entry.source)?;
        let metrics = match self.metrics.get(&base) {
            Some(m) => *m,
            None => {
                let m = FaceMetrics::read(data, choice.entry.index)?;
                self.metrics.insert(base.clone(), m);
                m
            }
        };
        // DirectWrite reads `gasp` itself: one egui font per face on Windows.
        let smooth = cfg!(windows) || metrics.symmetric_smoothing(ppem);
        let key = format!("{base}~{}", if smooth { "s" } else { "a" });
        if self.faces.contains_key(&key) {
            return Some((key, metrics));
        }
        let mut tweak = FontTweak {
            hinting: Some(true),
            subpixel_binning: Some(true),
            hinting_target: HintingTarget::Smooth(SmoothHinting {
                light: true,
                symmetric_rendering: smooth,
                preserve_linear_metrics: true,
            }),
            ..FontTweak::default()
        };
        if let Some(w) = choice.wght {
            tweak.coords = VariationCoords::new([(*b"wght", w)]);
        }
        let mut font = FontData::from_static(data);
        font.index = choice.entry.index;
        font.tweak = tweak;
        // WebView2's glyph bitmaps come from DirectWrite (`dwrite`); on
        // Windows every face rasterizes there, so epaint does not link
        // vello_cpu or skrifa's outline rasterizer.
        #[cfg(windows)]
        {
            font = font.face_rasterizer(dwrite::rasterizer(choice, data)?);
        }
        self.faces.insert(key.clone(), Arc::new(font));
        self.dirty = true;
        Some((key, metrics))
    }

    /// The family of `keys`, which also draws `weight` at `ppem`.
    fn family(&mut self, keys: Vec<String>, weight: u16, ppem: u16) -> FontFamily {
        let name = keys.join("|");
        let far = |ppem: u16| ppem.abs_diff(ALIAS_PPEM as u16);
        let at = self.drawn_at.entry(name.clone()).or_insert((weight, ppem));
        if far(ppem) < far(at.1) {
            at.1 = ppem;
        }
        if !self.families.contains_key(&name) {
            self.families.insert(name.clone(), keys);
            self.dirty = true;
        }
        FontFamily::Name(name.into())
    }

    fn resolve(&mut self, stack: &Arc<str>, weight: u16, ppem: f32) -> Option<Resolved> {
        let ppem = ppem.round().clamp(1.0, 4096.0);
        let cache_key = (stack.clone(), weight, ppem as u16);
        if let Some(r) = self.resolved.get(&cache_key) {
            return r.clone();
        }
        let catalog = Catalog::system();
        let mut keys: Vec<String> = Vec::new();
        let mut metrics = None;
        for name in css::split_top(stack, ',') {
            let Some(name) = faces::normalize(name) else {
                continue;
            };
            let cjk = faces::CJK_FAMILIES.contains(&name.as_str());
            // The first family present is the primary font; after it only
            // the CJK fallback faces matter (every UI face covers Latin and
            // Cyrillic). Checked before the catalog, which may have to ask
            // the system for a family.
            if metrics.is_some() && !(cjk && self.cjk) {
                continue;
            }
            if !catalog.has(&name) {
                continue;
            }
            let Some(choice) = catalog.pick(&name, weight, &mut |s| bytes(s)) else {
                continue;
            };
            let Some((key, m)) = self.load(&choice, ppem) else {
                continue;
            };
            metrics.get_or_insert(m);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        // Off Windows, egui's own fonts close every family.
        #[cfg(not(windows))]
        {
            let defaults = FontDefinitions::default();
            for name in defaults
                .families
                .get(&FontFamily::Proportional)
                .into_iter()
                .flatten()
            {
                if metrics.is_none() {
                    metrics = defaults
                        .font_data
                        .get(name)
                        .and_then(|d| FaceMetrics::read((*d.font).as_ref(), d.index));
                }
                keys.push(format!("egui:{name}"));
            }
        }
        let resolved = metrics.map(|metrics| Resolved {
            family: self.family(keys, weight, ppem as u16),
            metrics,
        });
        self.resolved.insert(cache_key, resolved.clone());
        resolved
    }

    /// The stack's family with `kind`'s faces after its own.
    fn resolve_fallback(
        &mut self,
        stack: &Arc<str>,
        weight: u16,
        ppem: f32,
        kind: Fallback,
    ) -> Option<FontFamily> {
        let primary = self.resolve(stack, weight, ppem)?;
        let ppem = ppem.round().clamp(1.0, 4096.0);
        let cache_key = (stack.clone(), weight, ppem as u16, kind);
        if let Some(f) = self.fallbacks.get(&cache_key) {
            return f.clone();
        }
        let FontFamily::Name(name) = &primary.family else {
            return None;
        };
        let mut keys = self.families.get(&**name).cloned().unwrap_or_default();
        let catalog = Catalog::system();
        for face in kind.faces() {
            if !catalog.has(face) {
                continue;
            }
            let loaded = catalog
                .pick(face, weight, &mut |s| bytes(s))
                .and_then(|choice| self.load(&choice, ppem));
            if let Some((key, _)) = loaded {
                if !keys.contains(&key) {
                    // Ahead of egui's own fonts, which only close the family.
                    let at = keys
                        .iter()
                        .position(|k| k.starts_with("egui:"))
                        .unwrap_or(keys.len());
                    keys.insert(at, key);
                }
            }
        }
        let family = Some(self.family(keys, weight, ppem as u16));
        self.fallbacks.insert(cache_key, family.clone());
        family
    }

    /// Resolves the UI stack at 400, 600 and 700 for every gasp behaviour of
    /// the UI sizes, so no size met later adds a family (new fonts rebuild
    /// the whole glyph atlas), then aliases it.
    fn warm(&mut self) {
        let ui: Arc<str> = Arc::from(UI_STACK);
        for weight in [400, 600, 700] {
            for ppem in 6..=40 {
                self.resolve(&ui, weight, ppem as f32);
            }
        }
        self.alias();
    }

    /// Points `Proportional` and [`SEMIBOLD`] at the UI stack's faces.
    fn alias(&mut self) {
        let ui: Arc<str> = Arc::from(UI_STACK);
        for (weight, slot) in [(400, 0), (600, 1)] {
            let keys = match self.resolve(&ui, weight, ALIAS_PPEM) {
                Some(Resolved {
                    family: FontFamily::Name(name),
                    ..
                }) => self.families.get(&*name).cloned().unwrap_or_default(),
                _ => Vec::new(),
            };
            if slot == 0 {
                self.proportional = keys;
            } else {
                self.semibold = keys;
            }
        }
    }

    /// The keys of the `found` faces at `weight` and `ppem`.
    fn found_keys(&mut self, (weight, ppem): (u16, u16)) -> Vec<String> {
        let found = self.found.clone();
        found
            .iter()
            .filter_map(|faces| {
                let choice = faces::pick(faces, weight, &mut |s| bytes(s))?;
                self.load(&choice, f32::from(ppem)).map(|(key, _)| key)
            })
            .collect()
    }

    /// Everything loaded, for egui. The `found` faces join the families here
    /// and not in their names: a text laid out this frame keeps its family.
    fn definitions(&mut self) -> FontDefinitions {
        let alias = |weight: u16| (weight, ALIAS_PPEM as u16);
        let mut closing: BTreeMap<(u16, u16), Vec<String>> = BTreeMap::new();
        if !self.found.is_empty() {
            let mut drawn: Vec<(u16, u16)> = self.drawn_at.values().copied().collect();
            drawn.extend([alias(400), alias(600)]);
            for at in drawn {
                if let std::collections::btree_map::Entry::Vacant(slot) = closing.entry(at) {
                    slot.insert(self.found_keys(at));
                }
            }
        }
        let close = |mut keys: Vec<String>, at: (u16, u16)| {
            for key in closing.get(&at).into_iter().flatten() {
                if !keys.contains(key) {
                    keys.push(key.clone());
                }
            }
            keys
        };
        self.dirty = false;
        let defaults = FontDefinitions::default();
        let mut defs = FontDefinitions::empty();
        for (key, data) in &self.faces {
            defs.font_data.insert(key.clone(), data.clone());
        }
        for (name, data) in &defaults.font_data {
            defs.font_data.insert(format!("egui:{name}"), data.clone());
        }
        for (name, keys) in &self.families {
            defs.families.insert(
                FontFamily::Name(name.as_str().into()),
                close(
                    keys.clone(),
                    self.drawn_at.get(name).copied().unwrap_or(alias(400)),
                ),
            );
        }
        let mut proportional = self.proportional.clone();
        if proportional.is_empty() {
            proportional = defaults
                .families
                .get(&FontFamily::Proportional)
                .into_iter()
                .flatten()
                .map(|n| format!("egui:{n}"))
                .collect();
        }
        let semibold = if self.semibold.is_empty() {
            proportional.clone()
        } else {
            self.semibold.clone()
        };
        let semibold = close(semibold, alias(600));
        let proportional = close(proportional, alias(400));
        defs.families
            .insert(FontFamily::Name(SEMIBOLD.into()), semibold);
        defs.families
            .insert(FontFamily::Monospace, proportional.clone());
        defs.families.insert(FontFamily::Proportional, proportional);
        defs
    }
}

/// Resolves a family stack at a weight, loading its faces; new faces are
/// handed to egui for the next frame.
pub(super) fn resolve(ctx: &Context, stack: &Arc<str>, weight: u16, ppem: f32) -> Option<Resolved> {
    let book = book(ctx);
    let mut b = book.lock().ok()?;
    let r = b.resolve(stack, weight, ppem);
    if b.dirty {
        ctx.set_fonts(b.definitions());
    }
    r
}

/// [`Book::resolve_fallback`], handing new faces to egui for the next frame.
pub(super) fn resolve_fallback(
    ctx: &Context,
    stack: &Arc<str>,
    weight: u16,
    ppem: f32,
    kind: Fallback,
) -> Option<FontFamily> {
    let book = book(ctx);
    let mut b = book.lock().ok()?;
    let r = b.resolve_fallback(stack, weight, ppem, kind);
    if b.dirty {
        ctx.set_fonts(b.definitions());
    }
    r
}

/// Looks for the faces of the characters the last layout had none for.
pub(super) fn find_missing(ctx: &Context) {
    let book = book(ctx);
    let Ok(b) = book.lock() else {
        return;
    };
    missing::look_up(ctx, &b.missing, b.find);
}

/// Closes every family with `faces`, from the next frame.
pub(super) fn add_found(ctx: &Context, faces: &Faces) {
    let book = book(ctx);
    let Ok(mut b) = book.lock() else {
        return;
    };
    if !b.found.contains(faces) {
        b.found.push(faces.clone());
        ctx.set_fonts(b.definitions());
        ctx.request_repaint();
    }
}

/// Han or kana showed up: the CJK fallback faces join every family, the UI
/// sizes warmed again like [`install`] does. Whether the families changed
/// (they apply from the next frame).
pub(super) fn need_cjk(ctx: &Context) -> bool {
    let book = book(ctx);
    let Ok(mut b) = book.lock() else {
        return false;
    };
    if b.cjk {
        return false;
    }
    b.cjk = true;
    b.resolved.clear();
    b.fallbacks.clear();
    b.warm();
    ctx.set_fonts(b.definitions());
    true
}

/// The locale flag the book was built for, the book and its definitions.
type WarmedBook = (bool, Book, FontDefinitions);

/// Pre-warmed UI font book and definitions built on the launch warm-up thread
/// while the event loop and window are created.
static WARMED: Mutex<Option<mpsc::Receiver<WarmedBook>>> = Mutex::new(None);

/// Work prepared on the main thread so the shared launch warm-up thread can
/// parse the UI font stack ahead of [`install`].
pub struct WarmUp {
    cjk: Box<dyn FnOnce() -> bool + Send>,
    tx: mpsc::Sender<WarmedBook>,
}

/// Follow-up work that warms the DirectWrite factory and UI font faces after
/// [`WarmUp::run`] has already handed the font book off to [`install`].
pub struct DWriteWarmUp {
    #[cfg(windows)]
    choices: Vec<Choice>,
}

/// Registers a one-shot font warm-up channel for [`install`] with locale flag
/// `cjk`, asked on the thread that runs [`WarmUp::run`]: macOS starts a
/// process to answer it.
pub fn prepare_warm_up(cjk: impl FnOnce() -> bool + Send + 'static) -> WarmUp {
    let (tx, rx) = mpsc::channel();
    if let Ok(mut slot) = WARMED.lock() {
        *slot = Some(rx);
    }
    WarmUp {
        cjk: Box::new(cjk),
        tx,
    }
}

impl WarmUp {
    /// Builds the UI font book and `FontDefinitions`, handing them off to
    /// [`install`] before returning the DirectWrite warm-up handle.
    pub fn run(self) -> DWriteWarmUp {
        let cjk = (self.cjk)();
        let mut book = Book::new(cjk);
        book.warm();
        let defs = book.definitions();
        let _ = self.tx.send((cjk, book, defs));
        DWriteWarmUp {
            #[cfg(windows)]
            choices: ui_choices(cjk),
        }
    }
}

impl DWriteWarmUp {
    /// Opens the shared DirectWrite factory and UI font faces off the UI
    /// thread so the first glyph rasterization pays neither cost.
    pub fn run(self) {
        #[cfg(windows)]
        for choice in &self.choices {
            dwrite::warm_face(choice);
        }
    }
}

#[cfg(windows)]
fn ui_choices(cjk: bool) -> Vec<Choice> {
    let catalog = Catalog::system();
    let mut out = Vec::new();
    for weight in [400, 600, 700] {
        let mut primary = false;
        for name in css::split_top(UI_STACK, ',') {
            let Some(name) = faces::normalize(name) else {
                continue;
            };
            let is_cjk = faces::CJK_FAMILIES.contains(&name.as_str());
            if primary && !(is_cjk && cjk) {
                continue;
            }
            if !catalog.has(&name) {
                continue;
            }
            let Some(choice) = catalog.pick(&name, weight, &mut |s| bytes(s)) else {
                continue;
            };
            primary = true;
            out.push(choice);
        }
    }
    out
}

/// Installs the faces of the UI stack at 400, 600 and 700 (what the first
/// frame draws) and the text options. Call before the first frame: fonts set
/// during a frame only apply from the next one. `cjk` loads the CJK fallback
/// faces up front (Chinese locale); otherwise they load on the first Han or
/// kana character.
pub fn install(ctx: &Context, cjk: bool) {
    let started = std::time::Instant::now();
    let prewarmed = WARMED
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
        .and_then(|rx| rx.recv().ok())
        .filter(|(warmed_cjk, ..)| *warmed_cjk == cjk);
    let book = book(ctx);
    if let Ok(mut b) = book.lock() {
        let defs = match prewarmed {
            Some((_, warmed, defs)) => {
                *b = warmed;
                defs
            }
            None => {
                b.cjk = cjk;
                b.resolved.clear();
                b.fallbacks.clear();
                b.warm();
                b.definitions()
            }
        };
        ctx.set_fonts(defs);
        ctx.set_font_providers(vec![b.missing.clone()]);
    }
    let options = text_options();
    ctx.all_styles_mut(|s| s.visuals.text_options = options);
    crate::bench::mark_with(
        "fonts",
        &format!("\"ms\":{:.3}", started.elapsed().as_secs_f64() * 1000.0),
    );
}

/// Text options as measured against WebView2 (typography scenes, PSNR):
///
/// - on Windows every face carries the DirectWrite rasterizer of
///   `dwrite`, so glyphs never reach skrifa (55 to 68 dB against WebView2,
///   from 29 to 35 dB); the hinting below is only for Linux and macOS:
///   skrifa runs the faces' TrueType instructions, light, with the
///   vertical smoothing of each face's `gasp` table at the drawn size;
/// - sub-pixel binning on: Skia positions glyphs on quarter pixels too (off:
///   -2.3 dB), CJK included when DirectWrite rasterizes;
/// - the atlas keeps raw coverage and the renderer applies
///   [`coverage_tables`] (the sRGB curve of Chromium on Windows).
pub fn text_options() -> TextOptions {
    TextOptions {
        font_hinting: true,
        subpixel_binning: true,
        color_transfer_function: egui::epaint::FontColorTransferFunction::Off,
        ..TextOptions::default()
    }
}

/// The per-luminance-class coverage tables for the software backend
/// (`EguiSoftwareRender::with_glyph_coverage`). Computed once so the launch
/// warm-up thread can build them before renderer creation.
pub fn coverage_tables() -> [[u8; 256]; gamma::CLASSES] {
    static TABLES: OnceLock<[[u8; 256]; gamma::CLASSES]> = OnceLock::new();
    *TABLES.get_or_init(|| gamma::CHROMIUM.tables())
}
