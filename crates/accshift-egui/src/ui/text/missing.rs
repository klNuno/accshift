//! Characters no face of the families has: Thai, Devanagari or Ethiopic in
//! an account name, say. egui asks its font provider for such a character
//! while it lays the text out. The answer may take a process (`fc-match`),
//! so the provider only notes the question; [`look_up`] asks the system on a
//! thread of its own and the face found closes every family from the next
//! frame. The text shows its boxes until then, and keeps them when nothing
//! installed draws the character. Each character is asked for once.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use egui::epaint::text::{FallbackRequest, FontInsert, FontProvider};
use egui::Context;
use skrifa::MetadataProvider as _;

use super::book::{self, bytes};
use super::faces::Entry;

/// One face per weight, all drawing the character they were found for.
pub(super) type Faces = Arc<[Entry]>;

/// Finds the installed faces that draw a character, none when there is none.
pub(super) type Find = fn(char) -> Vec<Entry>;

/// Searches of a session: past it, a character keeps its box.
pub(super) const MOST_ASKED: usize = 256;

/// The characters met without a face.
#[derive(Default)]
pub(super) struct Missing {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Every character ever asked for, answered or not.
    asked: HashSet<char>,
    /// The ones [`look_up`] has not taken yet.
    waiting: VecDeque<char>,
    /// A [`look_up`] thread is at work and takes what waits.
    looking: bool,
}

impl Missing {
    /// Queues a search for `c`; whether it did. Fonts give the private use
    /// characters no common meaning: any glyph found would be a wrong one.
    pub(super) fn ask(&self, c: char) -> bool {
        let private = matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..);
        self.state.lock().is_ok_and(|mut s| {
            let new = !private && s.asked.len() < MOST_ASKED && s.asked.insert(c);
            if new {
                s.waiting.push_back(c);
            }
            new
        })
    }

    /// Whether a search has to start: characters wait and none is running.
    fn start(&self) -> bool {
        self.state.lock().is_ok_and(|mut s| {
            let start = !s.looking && !s.waiting.is_empty();
            s.looking |= start;
            start
        })
    }

    /// The next character to ask for, handed out once and alone: a search that
    /// dies on it leaves the others. None ends the search: the next character
    /// starts another.
    fn take(&self) -> Option<char> {
        let mut s = self.state.lock().ok()?;
        let next = s.waiting.pop_front();
        s.looking = next.is_some();
        next
    }
}

/// Ends the search of a thread that died, or never started, before
/// [`Missing::take`] did: the next character starts another.
struct Search {
    missing: Arc<Missing>,
    ended: bool,
}

impl Search {
    fn take(&mut self) -> Option<char> {
        let next = self.missing.take();
        self.ended = next.is_none();
        next
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        if !self.ended {
            if let Ok(mut s) = self.missing.state.lock() {
                s.looking = false;
            }
        }
    }
}

/// Never answers in place: egui calls it on the UI thread, its context
/// locked.
impl FontProvider for Missing {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        self.ask(request.cluster.chars().next()?);
        None
    }
}

/// Looks for the faces of the waiting characters off the UI thread, hands
/// them to egui and asks for a frame. One search runs at a time and goes on
/// with the characters met meanwhile: a first frame full of Thai names asks
/// for its first letter, and the rest find that face.
pub(super) fn look_up(ctx: &Context, missing: &Arc<Missing>, find: Find) {
    if !missing.start() {
        return;
    }
    let ctx = ctx.clone();
    let mut search = Search {
        missing: missing.clone(),
        ended: false,
    };
    // Without a thread the characters stay boxes.
    let _ = std::thread::Builder::new()
        .name("font-fallback".into())
        .spawn(move || {
            let mut found: Vec<Faces> = Vec::new();
            while let Some(c) = search.take() {
                // A name's letters usually share one face.
                if found.iter().any(|faces| draw(faces, c)) {
                    continue;
                }
                let faces: Faces = find(c).into();
                if !faces.is_empty() {
                    // Not once at the end: the other searches may be slow.
                    book::add_found(&ctx, &faces);
                    found.push(faces);
                }
            }
        });
}

fn draw(faces: &[Entry], c: char) -> bool {
    faces.iter().all(|entry| draws(entry, c))
}

/// Whether `entry` has an outline for `c`: a colour bitmap face maps emoji
/// egui cannot draw from it.
pub(super) fn draws(entry: &Entry, c: char) -> bool {
    bytes(&entry.source)
        .and_then(|data| skrifa::FontRef::from_index(data, entry.index).ok())
        .is_some_and(|font| {
            font.charmap()
                .map(c)
                .filter(|glyph| *glyph != skrifa::GlyphId::NOTDEF)
                .is_some_and(|glyph| has_outline(&font, glyph))
        })
}

/// Whether `font` carries outline tables (`glyf`+`loca`, `CFF `, `CFF2`, or
/// `VARC`) for `glyph`. Checked via table tags rather than `outline_glyphs()`
/// so Windows does not link skrifa's outline decoders for a presence check.
fn has_outline(font: &skrifa::FontRef<'_>, glyph: skrifa::GlyphId) -> bool {
    use skrifa::raw::TableProvider as _;
    let has_table = |tag: &[u8; 4]| font.table_data(skrifa::Tag::new(tag)).is_some();
    let outlines = (has_table(b"glyf") && has_table(b"loca"))
        || has_table(b"CFF ")
        || has_table(b"CFF2")
        || has_table(b"VARC");
    outlines
        && font
            .maxp()
            .is_ok_and(|m| glyph.to_u32() < u32::from(m.num_glyphs()))
}

/// Asks fontconfig.
#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn find(c: char) -> Vec<Entry> {
    super::fontconfig::covering(c, &mut super::fontconfig::fc_match, &|entry| {
        draws(entry, c)
    })
}

/// The first family of the system's own that draws `c`.
#[cfg(not(all(unix, not(target_os = "macos"))))]
pub(super) fn find(c: char) -> Vec<Entry> {
    let catalog = super::faces::Catalog::system();
    FAMILIES
        .iter()
        .filter_map(|family| catalog.entries(family))
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| draws(entry, c))
                .cloned()
                .collect::<Vec<_>>()
        })
        .find(|entries| !entries.is_empty())
        .unwrap_or_default()
}

/// The families Windows and macOS ship for the scripts their UI face lacks:
/// Thai and Lao, the Indic scripts, Burmese, the African ones, Cherokee and
/// the Canadian syllabics, then the rarer ones.
#[cfg(not(all(unix, not(target_os = "macos"))))]
const FAMILIES: &[&str] = &[
    "segoe ui",
    "leelawadee ui",
    "nirmala ui",
    "myanmar text",
    "ebrima",
    "gadugi",
    "mv boli",
    "microsoft himalaya",
    "mongolian baiti",
    "javanese text",
    "microsoft yi baiti",
    "microsoft tai le",
    "microsoft new tai lue",
    "microsoft phagspa",
    "segoe ui symbol",
    "segoe ui historic",
    "simsun-extb",
    "arial unicode ms",
];

#[cfg(test)]
mod tests {
    use super::super::faces::{Entry, Source, VT323};
    use super::*;

    #[test]
    fn draws_checks_outline_tables_and_glyph_bounds() {
        let vt323 = Entry {
            source: Source::Bundled("VT323-Regular.ttf", VT323),
            index: 0,
            weight: 400,
        };
        assert!(draws(&vt323, 'A'));
        assert!(!draws(&vt323, '\u{10380}'));

        let font = skrifa::FontRef::new(VT323).unwrap();
        let max_gid = skrifa::raw::TableProvider::maxp(&font)
            .unwrap()
            .num_glyphs();
        assert!(!has_outline(
            &font,
            skrifa::GlyphId::new(u32::from(max_gid))
        ));

        // Minimal valid SFNT with `maxp` only (no glyf/loca/CFF/CFF2/VARC),
        // like a bitmap-only colour emoji face.
        let mut sfnt = Vec::new();
        sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        sfnt.extend_from_slice(&1u16.to_be_bytes());
        sfnt.extend_from_slice(&16u16.to_be_bytes());
        sfnt.extend_from_slice(&0u16.to_be_bytes());
        sfnt.extend_from_slice(&0u16.to_be_bytes());

        // Table record: maxp at offset 28, length 6.
        sfnt.extend_from_slice(b"maxp");
        sfnt.extend_from_slice(&0u32.to_be_bytes());
        sfnt.extend_from_slice(&28u32.to_be_bytes());
        sfnt.extend_from_slice(&6u32.to_be_bytes());

        // maxp v0.5: version 0x00005000, numGlyphs = 10.
        sfnt.extend_from_slice(&0x0000_5000u32.to_be_bytes());
        sfnt.extend_from_slice(&10u16.to_be_bytes());
        let bitmap_only = skrifa::FontRef::new(&sfnt).unwrap();
        assert!(!has_outline(&bitmap_only, skrifa::GlyphId::new(1)));
    }
}
