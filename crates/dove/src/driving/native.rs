//! What the driving windows need of Windows beyond the desktop dock's
//! helpers ([`crate::desktop_dock::platform`]): never taking the focus,
//! and the outline's window letting every click through to the window
//! under it (other apps' too), so the agent's clicks and the user's land
//! where they would without it.
//!
//! Like the dock's, every call here runs outside GPUI's updates (callers
//! defer them): a style change sends messages to GPUI's window procedure.

use gpui_kit::Window;

/// A window's `HWND`, as a number.
pub fn hwnd(window: &Window) -> Option<isize> {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        // Fully qualified: `Window::window_handle` is also an inherent method.
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// Clicks on the window never activate it: the window in front keeps the
/// focus (and the keys the agent sends).
pub fn never_activate(hwnd: isize) {
    #[cfg(windows)]
    imp::add_ex_style(hwnd, imp::NO_ACTIVATE);
    #[cfg(not(windows))]
    let _ = hwnd;
}

/// The window takes no input at all: clicks and the pointer go through to
/// whatever is under it, in any app, and `WindowFromPoint` passes it by.
///
/// Windows paints such a window only after every window of its thread under
/// it, so the vendored GPUI draws it on each vsync by a message of its own
/// instead of `WM_PAINT` (`dove patch (click-through frames)`): it moves as
/// smoothly however long the main window's frames take.
pub fn input_transparent(hwnd: isize) {
    #[cfg(windows)]
    imp::input_transparent(hwnd);
    #[cfg(not(windows))]
    let _ = hwnd;
}

#[cfg(windows)]
mod imp {
    use windows::Win32::{
        Foundation::{COLORREF, HWND},
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
        },
    };

    pub const NO_ACTIVATE: isize = WS_EX_NOACTIVATE.0 as isize;
    /// Layered and transparent: what makes Windows hit-test through a
    /// window for every app, not only its own thread's windows. Answering
    /// `WM_NCHITTEST` with `HTTRANSPARENT` (or `HTNOWHERE`) instead passes
    /// the pointer only to windows of the same thread: over another app's
    /// window the click and the hover are lost.
    pub const TRANSPARENT: isize = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) as isize;

    fn hwnd(hwnd: isize) -> HWND {
        HWND(hwnd as *mut _)
    }

    fn ex_style(window: isize) -> isize {
        unsafe { GetWindowLongPtrW(hwnd(window), GWL_EXSTYLE) }
    }

    pub fn add_ex_style(window: isize, bits: isize) {
        let style = ex_style(window);
        if style & bits != bits {
            unsafe { SetWindowLongPtrW(hwnd(window), GWL_EXSTYLE, style | bits) };
        }
    }

    pub fn input_transparent(window: isize) {
        add_ex_style(window, TRANSPARENT);
        // A layered window shows nothing until it has an opacity; fully
        // opaque leaves what GPUI composes (its own alpha) as it is.
        if let Err(error) = unsafe { SetLayeredWindowAttributes(hwnd(window), COLORREF(0), 255, LWA_ALPHA) } {
            log::warn!("driving overlay: SetLayeredWindowAttributes failed: {error}");
        }
    }
}
