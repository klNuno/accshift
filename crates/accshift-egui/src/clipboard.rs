//! Reading and writing the text clipboard.
//!
//! `request_text` answers `ViewportCommand::RequestPaste` with an `Event::Paste`
//! on the next frame, and sends nothing when the clipboard holds no text. A
//! scene run stages its own text instead so scenes never touch the machine's
//! clipboard.
//!
//! On Windows, `egui-winit` builds without `arboard` and this module owns
//! clipboard shortcut translation, `OutputCommand::CopyText` writes, and
//! `CF_UNICODETEXT` reads directly through `user32.dll` and `kernel32.dll`.

use egui::{Context, Event, Id, Key, Modifiers, OutputCommand, ViewportCommand};

const STAGED: &str = "accshift-clipboard/staged";
const ASKED: &str = "accshift-clipboard/asked";

/// Asks for the clipboard's text; it comes back as an `Event::Paste`.
pub fn request_text(ctx: &Context) {
    if ctx.data(|d| d.get_temp::<String>(Id::unique(STAGED)).is_some()) {
        ctx.data_mut(|d| d.insert_temp(Id::unique(ASKED), true));
    } else {
        ctx.send_viewport_cmd(ViewportCommand::RequestPaste);
    }
}

/// This frame's pasted text, if any.
pub fn pasted(ctx: &Context) -> Option<String> {
    ctx.input(|i| {
        i.events.iter().rev().find_map(|e| match e {
            Event::Paste(text) => Some(text.clone()),
            _ => None,
        })
    })
}

/// Scene runs, every frame: the text the scene's clipboard holds, and the
/// answer to a request made last frame.
pub fn stage(ctx: &Context, text: &str, events: &mut Vec<Event>) {
    let asked = ctx.data_mut(|d| {
        d.insert_temp(Id::unique(STAGED), text.to_owned());
        d.remove_temp::<bool>(Id::unique(ASKED)).unwrap_or(false)
    });
    if asked && !text.is_empty() {
        events.push(Event::Paste(text.to_owned()));
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_cut_shortcut(modifiers: Modifiers, key: Key) -> bool {
    key == Key::Cut
        || (modifiers.command_only() && key == Key::X)
        || (modifiers.shift && key == Key::Delete)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_copy_shortcut(modifiers: Modifiers, key: Key) -> bool {
    key == Key::Copy
        || (modifiers.command_only() && key == Key::C)
        || (modifiers.ctrl && key == Key::Insert)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_paste_shortcut(modifiers: Modifiers, key: Key) -> bool {
    key == Key::Paste
        || (modifiers.command_only() && key == Key::V)
        || (modifiers.shift && key == Key::Insert)
}

/// Rewrites Windows clipboard key presses pushed by `egui-winit` into `Cut`,
/// `Copy`, or `Paste` events when `egui-winit`'s built-in shortcuts are off.
///
/// `from` is the event count before `on_window_event`; only the slice pushed
/// by that call is inspected or truncated.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn translate_shortcuts(
    events: &mut Vec<Event>,
    from: usize,
    read_clipboard: impl FnOnce() -> Option<String>,
) {
    let matched = events[from..].iter().find_map(|event| match *event {
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            if is_cut_shortcut(modifiers, key) {
                Some(Shortcut::Cut)
            } else if is_copy_shortcut(modifiers, key) {
                Some(Shortcut::Copy)
            } else if is_paste_shortcut(modifiers, key) {
                Some(Shortcut::Paste)
            } else {
                None
            }
        }
        _ => None,
    });
    let Some(shortcut) = matched else { return };
    events.truncate(from);
    match shortcut {
        Shortcut::Cut => events.push(Event::Cut),
        Shortcut::Copy => events.push(Event::Copy),
        Shortcut::Paste => {
            if let Some(text) = read_clipboard() {
                let text = text.replace("\r\n", "\n");
                if !text.is_empty() {
                    events.push(Event::Paste(text));
                }
            }
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
enum Shortcut {
    Cut,
    Copy,
    Paste,
}

/// Handles `OutputCommand::CopyText` before `egui-winit` sees it so Windows
/// writes go straight to the Win32 clipboard instead of `egui-winit`'s local
/// fallback buffer.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn take_copy_commands(commands: &mut Vec<OutputCommand>, mut write: impl FnMut(&str)) {
    commands.retain(|cmd| match cmd {
        OutputCommand::CopyText(text) => {
            write(text);
            false
        }
        _ => true,
    });
}

#[cfg_attr(not(windows), allow(dead_code))]
fn encode_utf16_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn decode_utf16_nul(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

#[cfg(windows)]
mod win32 {
    use std::ptr::{copy_nonoverlapping, null_mut};
    use std::thread::sleep;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows_sys::Win32::Security::{ImpersonateAnonymousToken, RevertToSelf};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
    use windows_sys::Win32::System::Threading::GetCurrentThread;

    use super::{decode_utf16_nul, encode_utf16_nul};

    // Another process (clipboard managers, RDP, editors) can briefly own the
    // clipboard; retrying matches arboard and Chromium.
    const OPEN_ATTEMPTS: usize = 5;
    const OPEN_RETRY_DELAY: Duration = Duration::from_millis(5);

    struct ClipboardGuard;

    impl ClipboardGuard {
        fn open() -> Option<Self> {
            for attempt in 0..OPEN_ATTEMPTS {
                // SAFETY: null HWND opens the clipboard for the current task
                // without associating it with a specific window.
                if unsafe { OpenClipboard(null_mut()) } != 0 {
                    return Some(Self);
                }
                if attempt + 1 < OPEN_ATTEMPTS {
                    sleep(OPEN_RETRY_DELAY);
                }
            }
            None
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // Closing hands this thread's token to other windows: an anonymous
            // one, as Chromium does (crbug.com/441834).
            // SAFETY: this guard is only constructed after OpenClipboard
            // succeeded; the thread takes its own token back at once.
            unsafe {
                let anonymous = ImpersonateAnonymousToken(GetCurrentThread()) != 0;
                CloseClipboard();
                if anonymous {
                    RevertToSelf();
                }
            }
        }
    }

    struct GlobalLockGuard(HGLOBAL);

    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            // SAFETY: constructed only after GlobalLock returned a non-null pointer.
            unsafe {
                GlobalUnlock(self.0);
            }
        }
    }

    /// Reads `CF_UNICODETEXT` from the Windows clipboard.
    pub(crate) fn read_text() -> Option<String> {
        let _clip = ClipboardGuard::open()?;
        let format = u32::from(CF_UNICODETEXT);
        // SAFETY: clipboard is open for the duration of `_clip`.
        if unsafe { IsClipboardFormatAvailable(format) } == 0 {
            return None;
        }
        // SAFETY: format is available and clipboard stays open while locked.
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is a valid clipboard global memory handle while open.
        let size_bytes = unsafe { GlobalSize(handle) };
        let max_units = size_bytes / std::mem::size_of::<u16>();
        if max_units == 0 {
            return Some(String::new());
        }
        // SAFETY: locking a valid clipboard handle returns a pointer to at
        // least `size_bytes` bytes until `GlobalUnlock`.
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return None;
        }
        let _lock = GlobalLockGuard(handle);
        let units = if ptr.cast::<u16>().is_aligned() {
            // SAFETY: `ptr` is non-null, aligned for `u16`, and valid for
            // `max_units` elements while locked.
            let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), max_units) };
            decode_utf16_nul(slice)
        } else {
            let mut buf = vec![0u16; max_units];
            // SAFETY: `ptr` is valid for `max_units * 2` bytes while locked.
            unsafe {
                copy_nonoverlapping(
                    ptr.cast::<u8>(),
                    buf.as_mut_ptr().cast::<u8>(),
                    max_units * std::mem::size_of::<u16>(),
                );
            }
            decode_utf16_nul(&buf)
        };
        Some(units)
    }

    /// Writes `text` to the Windows clipboard as `CF_UNICODETEXT`.
    pub(crate) fn write_text(text: &str) -> bool {
        let units = encode_utf16_nul(text);
        let Some(bytes) = units.len().checked_mul(std::mem::size_of::<u16>()) else {
            return false;
        };
        // SAFETY: `GMEM_MOVEABLE` allocates movable global memory for
        // `SetClipboardData`.
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
        if hmem.is_null() {
            return false;
        }
        // SAFETY: `hmem` is a freshly allocated handle of `bytes` bytes.
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            // SAFETY: `SetClipboardData` was not called, so we still own `hmem`.
            unsafe {
                GlobalFree(hmem);
            }
            return false;
        }
        // SAFETY: `ptr` is valid for `units.len()` `u16` values (non-overlapping).
        unsafe {
            copy_nonoverlapping(units.as_ptr(), ptr.cast::<u16>(), units.len());
            GlobalUnlock(hmem);
        }
        // The text is ready before the old contents go. SAFETY: `hmem` is
        // unlocked and holds NUL-terminated UTF-16; Windows owns it once
        // `SetClipboardData` returns non-null.
        let written = ClipboardGuard::open().is_some_and(|_clip| unsafe {
            EmptyClipboard() != 0 && !SetClipboardData(u32::from(CF_UNICODETEXT), hmem).is_null()
        });
        if !written {
            // SAFETY: Windows did not take `hmem`, so we still own it.
            unsafe {
                GlobalFree(hmem);
            }
        }
        written
    }
}

#[cfg(windows)]
pub(crate) use win32::{read_text, write_text};

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(key: Key, modifiers: Modifiers, pressed: bool) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn utf16_round_trips_ascii_unicode_and_emoji() {
        for sample in [
            "",
            "hello",
            "caf\u{00e9}",
            "\u{4e16}\u{754c}",
            "a\r\nb",
            "\u{1f680}",
        ] {
            let encoded = encode_utf16_nul(sample);
            assert_eq!(encoded.last(), Some(&0));
            assert_eq!(decode_utf16_nul(&encoded), sample);
        }
    }

    #[test]
    fn utf16_decode_stops_at_first_nul_and_handles_missing_nul() {
        let with_tail = [b'o' as u16, b'k' as u16, 0, b'x' as u16];
        assert_eq!(decode_utf16_nul(&with_tail), "ok");
        let no_nul = [b'h' as u16, b'i' as u16];
        assert_eq!(decode_utf16_nul(&no_nul), "hi");
        let unpaired = [0xD800u16, 0];
        assert_eq!(decode_utf16_nul(&unpaired), "\u{FFFD}");
    }

    #[test]
    fn translates_all_windows_copy_cut_paste_shortcuts() {
        let ctrl = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::NONE
        };
        let shift = Modifiers::SHIFT;

        for (key, mods, expected) in [
            (Key::C, ctrl, Event::Copy),
            (Key::Insert, ctrl, Event::Copy),
            (Key::Copy, Modifiers::NONE, Event::Copy),
            (Key::X, ctrl, Event::Cut),
            (Key::Delete, shift, Event::Cut),
            (Key::Cut, Modifiers::NONE, Event::Cut),
        ] {
            let mut events = vec![Event::Text("before".into()), key_event(key, mods, true)];
            translate_shortcuts(&mut events, 1, || unreachable!("should not read clipboard"));
            assert_eq!(events, vec![Event::Text("before".into()), expected]);
        }

        for (key, mods) in [
            (Key::V, ctrl),
            (Key::Insert, shift),
            (Key::Paste, Modifiers::NONE),
        ] {
            let mut events = vec![key_event(key, mods, true), Event::Text("stray".into())];
            translate_shortcuts(&mut events, 0, || Some("line1\r\nline2".into()));
            assert_eq!(events, vec![Event::Paste("line1\nline2".into())]);
        }
    }

    #[test]
    fn empty_or_missing_clipboard_paste_drops_key_without_event() {
        for clip in [None, Some(String::new())] {
            let mut events = vec![key_event(Key::V, Modifiers::COMMAND, true)];
            translate_shortcuts(&mut events, 0, || clip);
            assert!(events.is_empty());
        }
    }

    #[test]
    fn key_release_and_non_shortcuts_are_preserved() {
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        for event in [
            key_event(Key::C, Modifiers::COMMAND, false),
            key_event(Key::V, ctrl_shift, true),
            key_event(Key::A, Modifiers::COMMAND, true),
            key_event(Key::Delete, Modifiers::NONE, true),
        ] {
            let mut events = vec![event.clone()];
            translate_shortcuts(&mut events, 0, || unreachable!());
            assert_eq!(events, vec![event]);
        }
    }

    #[test]
    fn take_copy_commands_drains_copy_text_and_keeps_others() {
        let mut commands = vec![
            OutputCommand::CopyText("first".into()),
            OutputCommand::OpenUrl(egui::OpenUrl::same_tab("https://example.com")),
            OutputCommand::CopyText("second".into()),
        ];
        let mut written = Vec::new();
        take_copy_commands(&mut commands, |text| written.push(text.to_owned()));
        assert_eq!(written, vec!["first", "second"]);
        assert_eq!(commands.len(), 1);
        assert!(matches!(commands[0], OutputCommand::OpenUrl(_)));
    }

    #[cfg(windows)]
    #[test]
    fn win32_clipboard_round_trip_in_ci() {
        // Never overwrite a developer's real clipboard during local runs.
        if std::env::var_os("CI").is_none() {
            return;
        }
        for sample in [
            "accshift clipboard check",
            "line 1\nline 2",
            "caf\u{00e9} \u{4e16}\u{754c} \u{1f680}",
            "",
        ] {
            assert!(write_text(sample), "write_text failed for {sample:?}");
            assert_eq!(read_text().as_deref(), Some(sample));
        }
    }
}
