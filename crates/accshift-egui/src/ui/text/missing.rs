//! Characters no face of the families has: Thai, Devanagari or Ethiopic in
//! an account name, say. egui asks its font provider for such a character
//! while it lays the text out. The answer may take a process (`fc-match`),
//! so the provider only notes the question; [`look_up`] asks the system on a
//! thread of its own and the face found closes every family from the next
//! frame. The text shows its boxes until then, and keeps them when nothing
//! installed draws the character. Each character is asked for once.

use std::collections::HashSet;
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
    waiting: Vec<char>,
}

impl Missing {
    /// The characters to ask for now, each handed out once.
    pub(super) fn take(&self) -> Vec<char> {
        self.state
            .lock()
            .map(|mut s| std::mem::take(&mut s.waiting))
            .unwrap_or_default()
    }
}

/// Never answers in place: egui calls it on the UI thread, its context
/// locked.
impl FontProvider for Missing {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        let mut state = self.state.lock().ok()?;
        if state.asked.insert(c) {
            state.waiting.push(c);
        }
        None
    }
}

/// Looks for the faces of `chars` off the UI thread, then hands them to egui
/// and asks for a frame.
pub(super) fn look_up(ctx: &Context, chars: Vec<char>, find: Find) {
    let ctx = ctx.clone();
    // Without a thread the characters stay boxes.
    let _ = std::thread::Builder::new()
        .name("font-fallback".into())
        .spawn(move || {
            let mut found: Vec<Faces> = Vec::new();
            for c in chars {
                // A name's letters usually share one face.
                if found.iter().any(|faces| draw(faces, c)) {
                    continue;
                }
                let faces = find(c);
                if !faces.is_empty() {
                    found.push(faces.into());
                }
            }
            book::add_found(&ctx, found);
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
                .is_some_and(|glyph| font.outline_glyphs().get(glyph).is_some())
        })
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
