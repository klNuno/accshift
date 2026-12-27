//! DWM cloaking: a cloaked window is shown, active and drawn into, but not
//! composited on screen.
//!
//! The runner cloaks its window until the first frame is in it. Windows
//! drops a blit into a hidden window, so the window has to show before it is
//! drawn, and DWM may compose it in between: one empty frame, which a glass
//! theme's acrylic fills with light grey.

// An HWND is an opaque handle the system validates; nothing here
// dereferences it.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::{
    DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_CLOAK, DWMWA_CLOAKED,
};
use windows_sys::Win32::Graphics::Gdi::GdiFlush;

/// Cloaks or uncloaks a window of this process. False when DWM refused.
pub fn set(hwnd: HWND, on: bool) -> bool {
    let on = i32::from(on);
    // SAFETY: live HWND, 4-byte BOOL attribute.
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_CLOAK as u32, &on as *const i32 as *const _, 4) >= 0
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: live HWND, 4-byte DWORD out.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut u32 as *mut _,
            4,
        )
    };
    read >= 0 && cloaked != 0
}

/// Cloaks a window until [`lift`]. False when it already was: a bench or
/// probe window stays cloaked for its whole run.
pub fn drape(hwnd: HWND) -> bool {
    !is_cloaked(hwnd) && set(hwnd, true)
}

/// Uncloaks a window with what was just drawn into it. DWM picks a blit up
/// on its next composition: without the wait, at most one refresh, the
/// window can still appear empty. False when DWM refused, to try again.
pub fn lift(hwnd: HWND) -> bool {
    // SAFETY: neither call takes a pointer.
    unsafe {
        GdiFlush();
        DwmFlush();
    }
    set(hwnd, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    #[test]
    fn only_a_window_the_runner_draped_is_lifted() {
        // SAFETY: a hidden window of a system class, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                windows_sys::w!("STATIC"),
                windows_sys::w!(""),
                WS_POPUP,
                0,
                0,
                100,
                100,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        assert!(drape(hwnd));
        assert!(is_cloaked(hwnd));
        assert!(lift(hwnd));
        assert!(!is_cloaked(hwnd));

        // Cloaked by the bench or the probe before the runner looks.
        assert!(set(hwnd, true));
        assert!(!drape(hwnd));
        assert!(is_cloaked(hwnd));
        // SAFETY: the window made above.
        unsafe { DestroyWindow(hwnd) };
    }
}
