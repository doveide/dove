//! The window-system side of the desktop dock (Windows only; elsewhere the
//! dock is not offered and these do nothing).
//!
//! GPUI opens the dock as a transparent `PopUp` window: borderless, without
//! a taskbar entry (`WS_EX_TOOLWINDOW`), above other windows
//! (`WS_EX_TOPMOST`). What GPUI has no API for is done here on the window's
//! `HWND`:
//!
//! - moving and sizing its client area in physical pixels on any monitor
//!   ([`set_rect`]);
//! - a window region of rounded rectangles and the hover card's pointer
//!   ([`set_region`]), so only the cards take the mouse (the window is
//!   larger, to leave the cards room to open and their shadows room);
//! - not taking focus when clicked (a `WM_MOUSEACTIVATE` subclass), except
//!   where the user is about to type ([`set_click_activates`]);
//! - staying on top or not, hiding and showing without activation;
//! - the monitors, the pointer, whether a full-screen app is in front, and
//!   a Windows notification for when it is ([`notify`]).
//!
//! The subclass is installed with comctl32's `SetWindowSubclass`, so
//! GPUI's window procedure keeps receiving every other message.

use gpui_kit::Window;

use super::snap::{Monitor, Rect};

/// A shape of the window region, in the window's logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    RoundRect { rect: Rect, radius: f32 },
    Polygon(Vec<(f32, f32)>),
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
pub use fallback::*;

#[cfg(not(windows))]
mod fallback {
    use super::*;

    pub fn supported() -> bool {
        false
    }
    pub fn monitors() -> Vec<Monitor> {
        Vec::new()
    }
    pub fn cursor() -> Option<(f32, f32)> {
        None
    }
    /// A window's native handle (none here).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Native;

    pub fn native(_: &Window) -> Option<Native> {
        None
    }
    pub fn set_rect(_: Native, _: Rect) {}
    pub fn set_region(_: Native, _: &[Shape], _: f32) {}
    pub fn set_topmost(_: Native, _: bool) {}
    pub fn show(_: Native, _: bool) {}
    pub fn install_dock(_: Native) {}
    pub fn install_click_through(_: Native) {}
    pub fn clear_backdrop(_: Native) {}
    pub fn set_click_activates(_: bool) {}
    pub fn fullscreen_app() -> bool {
        false
    }
    pub fn notify(_: Native, _: &str, _: &str) {}
    pub fn clear_notification(_: Native) {}
}

#[cfg(windows)]
mod imp {
    use std::cell::Cell;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, CombineRgn, CreatePolygonRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject,
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HGDIOBJ, HMONITOR, HRGN, MONITORINFO, MONITORINFOEXW, RGN_OR,
        SetWindowRgn, WINDING,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::Shell::{
        DefSubclassProc, NIF_ICON, NIF_INFO, NIF_TIP, NIIF_RESPECT_QUIET_TIME, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, RemoveWindowSubclass,
        SHQueryUserNotificationState, SetWindowSubclass, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetClientRect, GetCursorPos, GetWindowRect, HICON, HTTRANSPARENT, HWND_NOTOPMOST,
        HWND_TOPMOST, MA_NOACTIVATE, MONITORINFOF_PRIMARY, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_NCHITTEST,
    };
    use windows::core::BOOL;

    use super::*;

    const DOCK_SUBCLASS: usize = 0x646f_636b; // "dock"
    const OVERLAY_SUBCLASS: usize = 0x6775_6964; // "guid"
    /// The notification-area icon that carries Windows notifications.
    const NOTIFY_ID: u32 = 0x646f;

    thread_local! {
        /// Whether a click on the dock may activate it: only over the steer
        /// field, so typing reaches it.
        static CLICK_ACTIVATES: Cell<bool> = const { Cell::new(false) };
        /// Whether the notification icon is added.
        static NOTIFY_ADDED: Cell<bool> = const { Cell::new(false) };
    }

    /// A window's `HWND`. Every call that takes one runs outside GPUI's
    /// updates (the callers defer them): the window procedure they trigger
    /// calls back into GPUI.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Native(HWND);

    pub fn native(window: &Window) -> Option<Native> {
        // Fully qualified: `Window::window_handle` is also an inherent method.
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(Native(HWND(win32.hwnd.get() as *mut _))),
            _ => None,
        }
    }

    pub fn supported() -> bool {
        true
    }

    fn rect_of(rect: &RECT) -> Rect {
        Rect::new(
            rect.left as f32,
            rect.top as f32,
            (rect.right - rect.left) as f32,
            (rect.bottom - rect.top) as f32,
        )
    }

    unsafe extern "system" fn collect_monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let monitors = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            return true.into();
        }
        let (mut dpi_x, mut dpi_y) = (96, 96);
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
            dpi_x = 96;
        }
        let len = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
        monitors.push(Monitor {
            id: String::from_utf16_lossy(&info.szDevice[..len]),
            bounds: rect_of(&info.monitorInfo.rcMonitor),
            work: rect_of(&info.monitorInfo.rcWork),
            scale: dpi_x as f32 / 96.,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
        true.into()
    }

    /// Every connected monitor, the primary one first. Under automation with
    /// `DOVE_AUTOMATION_SCREEN`, that rectangle is the only monitor (at the
    /// primary's scale), so a test's dock stays off the real desktop as its
    /// driving windows do.
    pub fn monitors() -> Vec<Monitor> {
        let mut monitors: Vec<Monitor> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(collect_monitor),
                LPARAM(&mut monitors as *mut Vec<Monitor> as isize),
            );
        }
        monitors.sort_by_key(|monitor| !monitor.primary);
        if let Some(work) = crate::driving::place::automation_screen() {
            let scale = monitors.first().map_or(1., |monitor| monitor.scale);
            return vec![Monitor { id: "automation".to_owned(), bounds: work, work, scale, primary: true }];
        }
        monitors
    }

    /// The pointer, in physical screen pixels.
    pub fn cursor() -> Option<(f32, f32)> {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.ok()?;
        Some((point.x as f32, point.y as f32))
    }

    /// How far the window's rectangle reaches past its client area on each
    /// side (left, top, right, bottom): what is left of the frame of a
    /// borderless GPUI window.
    fn insets(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
        let mut frame = RECT::default();
        let mut client = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            GetWindowRect(hwnd, &mut frame).ok()?;
            GetClientRect(hwnd, &mut client).ok()?;
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return None;
            }
        }
        let left = origin.x - frame.left;
        let top = origin.y - frame.top;
        let right = frame.right - (origin.x + client.right);
        let bottom = frame.bottom - (origin.y + client.bottom);
        Some((left, top, right, bottom))
    }

    /// Move and size the window so its client area (what GPUI draws) is
    /// `rect` (physical pixels), without activating it or changing its
    /// place among other windows. Moving onto a monitor of another scale
    /// makes GPUI resize the window for that scale (`WM_DPICHANGED`); the
    /// size is put back right after.
    pub fn set_rect(native: Native, rect: Rect) {
        let Native(hwnd) = native;
        let rect = rect.round();
        let apply = || unsafe {
            let (left, top, right, bottom) = insets(hwnd).unwrap_or_default();
            SetWindowPos(
                hwnd,
                None,
                rect.x as i32 - left,
                rect.y as i32 - top,
                rect.w as i32 + left + right,
                rect.h as i32 + top + bottom,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        if let Err(err) = apply() {
            log::warn!("desktop dock: moving the window failed: {err}");
            return;
        }
        if client_rect(native).is_some_and(|now| now != rect) {
            let _ = apply();
        }
        log::debug!("desktop dock: client {:?} for {rect:?}", client_rect(native));
    }

    /// The client area's rectangle on screen, physical pixels.
    fn client_rect(Native(hwnd): Native) -> Option<Rect> {
        let mut client = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            GetClientRect(hwnd, &mut client).ok()?;
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return None;
            }
        }
        Some(Rect::new(origin.x as f32, origin.y as f32, client.right as f32, client.bottom as f32))
    }

    /// Limit where the window takes the mouse to `shapes` (the cards),
    /// given in the window's logical pixels at `scale`; everywhere else
    /// clicks reach the windows below. No shapes: none at all.
    pub fn set_region(Native(hwnd): Native, shapes: &[Shape], scale: f32) {
        unsafe {
            // Region coordinates start at the window's corner; GPUI's
            // borderless windows have their client area there, but measure.
            let mut frame = RECT::default();
            let mut origin = POINT::default();
            let (dx, dy) = if GetWindowRect(hwnd, &mut frame).is_ok() && ClientToScreen(hwnd, &mut origin).as_bool() {
                ((origin.x - frame.left) as f32, (origin.y - frame.top) as f32)
            } else {
                (0., 0.)
            };
            let to_px = |value: f32| (value * scale).round() as i32;
            let region = CreateRectRgn(0, 0, 0, 0);
            for shape in shapes {
                let part: HRGN = match shape {
                    Shape::RoundRect { rect, radius } => {
                        let diameter = to_px(radius * 2.);
                        CreateRoundRectRgn(
                            to_px(rect.x) + dx as i32,
                            to_px(rect.y) + dy as i32,
                            to_px(rect.right()) + dx as i32 + 1,
                            to_px(rect.bottom()) + dy as i32 + 1,
                            diameter,
                            diameter,
                        )
                    }
                    Shape::Polygon(points) => {
                        let points: Vec<POINT> = points
                            .iter()
                            .map(|(x, y)| POINT {
                                x: to_px(*x) + dx as i32,
                                y: to_px(*y) + dy as i32,
                            })
                            .collect();
                        CreatePolygonRgn(&points, WINDING)
                    }
                };
                CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
                let _ = DeleteObject(HGDIOBJ(part.0));
            }
            // The system owns the region from here on.
            if SetWindowRgn(hwnd, Some(region), true) == 0 {
                log::warn!("desktop dock: SetWindowRgn failed");
                let _ = DeleteObject(HGDIOBJ(region.0));
            } else {
                log::debug!("desktop dock: region of {} shapes at {scale}", shapes.len());
            }
        }
    }

    /// Keep the window above other windows (`true`) or among them.
    pub fn set_topmost(Native(hwnd): Native, topmost: bool) {
        let after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        let _ = unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }

    /// Show the window without activating it, or hide it.
    pub fn show(Native(hwnd): Native, visible: bool) {
        let _ = unsafe { ShowWindow(hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
    }

    /// Let a click on the dock activate it (over the steer field) or not.
    pub fn set_click_activates(activates: bool) {
        CLICK_ACTIVATES.set(activates);
    }

    unsafe extern "system" fn dock_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_MOUSEACTIVATE if !CLICK_ACTIVATES.get() => LRESULT(MA_NOACTIVATE as isize),
                WM_NCDESTROY => {
                    let _ = RemoveWindowSubclass(hwnd, Some(dock_proc), id);
                    DefSubclassProc(hwnd, msg, wparam, lparam)
                }
                _ => DefSubclassProc(hwnd, msg, wparam, lparam),
            }
        }
    }

    unsafe extern "system" fn overlay_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                WM_NCDESTROY => {
                    let _ = RemoveWindowSubclass(hwnd, Some(overlay_proc), id);
                    DefSubclassProc(hwnd, msg, wparam, lparam)
                }
                _ => DefSubclassProc(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// Clicks on the dock leave the focus where it is, unless
    /// [`set_click_activates`] says otherwise.
    pub fn install_dock(Native(hwnd): Native) {
        if !unsafe { SetWindowSubclass(hwnd, Some(dock_proc), DOCK_SUBCLASS, 0) }.as_bool() {
            log::warn!("desktop dock: SetWindowSubclass failed; clicks will activate it");
        }
    }

    /// The snap guides never take the mouse or the focus.
    pub fn install_click_through(Native(hwnd): Native) {
        let _ = unsafe { SetWindowSubclass(hwnd, Some(overlay_proc), OVERLAY_SUBCLASS, 0) };
    }

    /// `ACCENT_POLICY` for `SetWindowCompositionAttribute`.
    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient: u32,
        animation: u32,
    }

    /// `WINDOWCOMPOSITIONATTRIBDATA`.
    #[repr(C)]
    struct CompositionData {
        attribute: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }

    /// `WCA_ACCENT_POLICY`.
    const ACCENT_POLICY: u32 = 0x13;

    /// Turn off the system backdrop GPUI gives a transparent window (a
    /// "transparent gradient" accent that still tints what is behind), so
    /// only what GPUI draws shows: the cards and their shadows.
    pub fn clear_backdrop(Native(hwnd): Native) {
        windows::core::link!("user32.dll" "system" fn SetWindowCompositionAttribute(hwnd: HWND, data: *mut CompositionData) -> BOOL);
        let mut accent = AccentPolicy {
            state: 0,
            flags: 0,
            gradient: 0,
            animation: 0,
        };
        let mut data = CompositionData {
            attribute: ACCENT_POLICY,
            data: &mut accent as *mut AccentPolicy as *mut _,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        if !unsafe { SetWindowCompositionAttribute(hwnd, &mut data) }.as_bool() {
            log::warn!("desktop dock: clearing the window backdrop failed");
        }
    }

    /// A full-screen app, game or presentation is in front: the dock steps
    /// back behind it.
    pub fn fullscreen_app() -> bool {
        matches!(
            unsafe { SHQueryUserNotificationState() },
            Ok(state) if state == QUNS_BUSY || state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE
        )
    }

    fn copy_wide(target: &mut [u16], text: &str) {
        let mut len = 0;
        for (slot, unit) in target.iter_mut().zip(text.encode_utf16()) {
            *slot = unit;
            len += 1;
        }
        let end = len.min(target.len() - 1);
        target[end] = 0;
    }

    /// Post `title` and `body` to the Windows notification centre, from a
    /// notification-area icon owned by `window` (added on first use, removed
    /// by [`clear_notification`]).
    pub fn notify(Native(hwnd): Native, title: &str, body: &str) {
        unsafe {
            let icon = match GetClassLongPtrW(hwnd, GCLP_HICONSM) {
                0 => GetClassLongPtrW(hwnd, GCLP_HICON),
                icon => icon,
            };
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: NOTIFY_ID,
                uFlags: NIF_ICON | NIF_TIP | NIF_INFO,
                hIcon: HICON(icon as *mut _),
                dwInfoFlags: NIIF_USER | NIIF_RESPECT_QUIET_TIME,
                ..Default::default()
            };
            copy_wide(&mut data.szTip, "Dove");
            copy_wide(&mut data.szInfoTitle, title);
            copy_wide(&mut data.szInfo, body);
            let message = if NOTIFY_ADDED.get() { NIM_MODIFY } else { NIM_ADD };
            if Shell_NotifyIconW(message, &data).as_bool() {
                NOTIFY_ADDED.set(true);
            } else {
                log::warn!("desktop dock: Shell_NotifyIconW failed");
            }
        }
    }

    /// Remove the notification-area icon [`notify`] added.
    pub fn clear_notification(Native(hwnd): Native) {
        if !NOTIFY_ADDED.get() {
            return;
        }
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: NOTIFY_ID,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        NOTIFY_ADDED.set(false);
    }
}
