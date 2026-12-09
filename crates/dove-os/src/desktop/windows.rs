//! The desktop on Windows: Win32 for windows, capture, input and the
//! clipboard, UI Automation (in the MTA, kept alive for the process) for
//! elements, `RegisterHotKey` for the stop key.
//!
//! Every call runs per-monitor DPI aware, so window bounds, cursor
//! positions and captures are all physical screen pixels.

use std::{
    collections::HashMap,
    sync::{LazyLock, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use ::windows::{
    Win32::{
        Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC,
                DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, GetObjectW, HBITMAP, HDC,
                HGDIOBJ, HMONITOR, MONITORINFO, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject,
            },
        },
        Security::{
            GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize},
            DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Threading::{
                AttachThreadInput, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
                PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::*,
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetWindowDpiAwarenessContext,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, IsWindowEnabled, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
                KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOD_NOREPEAT, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
                MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
                MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, RegisterHotKey,
                SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_ESCAPE, VkKeyScanW,
            },
            WindowsAndMessaging::{
                DC_HASDEFID, DM_GETDEFID, EnumChildWindows, EnumWindows, GA_ROOT, GCLP_HICON, GW_OWNER, GWL_EXSTYLE, GWL_STYLE,
                GetAncestor, GetClassLongPtrW, GetClassNameW, GetCursorPos, GetDlgCtrlID, GetForegroundWindow, GetIconInfo, GetMessageW,
                GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, HICON, ICON_BIG,
                ICON_SMALL2, ICONINFO, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, MSG, PM_NOREMOVE, PW_RENDERFULLCONTENT,
                PeekMessageW, PostThreadMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SMTO_BLOCK, SW_RESTORE, SendMessageTimeoutW, SetCursorPos, SetForegroundWindow,
                ShowWindow, SwitchToThisWindow, WM_APP, WM_GETICON, WM_GETTEXT, WM_HOTKEY, WM_NULL, WS_CAPTION, WS_EX_TOOLWINDOW,
                WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WindowFromPoint,
            },
        },
    },
    core::{BOOL, Interface, PWSTR},
};

use super::{
    Control, Controls, Image, Key, Monitor, MouseButton, Node, Part, Patience, Rect, TopWindow, VK_CONTROL, VK_MENU, VK_RETURN, VK_SHIFT,
    VK_TAB, Window, WindowId, part,
};
use crate::{Error, Result};

pub(super) fn check() -> Result<()> {
    Ok(())
}

/// A DPI awareness on this thread for a call: per-monitor, so that sizes
/// are the screen's pixels.
struct DpiScope(DPI_AWARENESS_CONTEXT);

impl DpiScope {
    fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }

    /// The awareness of window `h` itself: sizes as its program counts
    /// them.
    fn of(h: HWND) -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(h)) })
    }
}

impl Drop for DpiScope {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

/// This thread in the MTA for a call.
struct ComScope(bool);

impl ComScope {
    fn enter() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn os(text: impl Into<String>) -> Error {
    Error::Os(text.into())
}

// ---- windows and monitors ----

fn hwnd(id: WindowId) -> HWND {
    HWND(id as *mut _)
}

fn text_of(read: impl FnOnce(&mut [u16]) -> i32) -> String {
    let mut buffer = [0u16; 512];
    let len = read(&mut buffer).clamp(0, 512) as usize;
    String::from_utf16_lossy(&buffer[..len])
}

fn title(h: HWND) -> String {
    text_of(|buffer| unsafe { GetWindowTextW(h, buffer) })
}

fn class(h: HWND) -> String {
    text_of(|buffer| unsafe { GetClassNameW(h, buffer) })
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
    pid
}

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &raw mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or_default().to_owned()
    }
}

fn rect(r: RECT) -> Rect {
    Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

/// The visible frame (without the invisible resize borders).
fn visible_frame(h: HWND) -> Rect {
    let mut r = RECT::default();
    let size = size_of::<RECT>() as u32;
    unsafe {
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size).is_err() {
            let _ = GetWindowRect(h, &raw mut r);
        }
    }
    rect(r)
}

fn cloaked(h: HWND) -> bool {
    let mut value = 0u32;
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut value).cast(), 4) }.is_ok() && value != 0
}

pub(super) fn exists(id: WindowId) -> bool {
    unsafe { IsWindow(Some(hwnd(id))) }.as_bool()
}

pub(super) fn frame(id: WindowId) -> Option<Rect> {
    let _dpi = DpiScope::enter();
    let h = hwnd(id);
    unsafe {
        if !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
    }
    Some(visible_frame(h)).filter(|frame| !frame.is_empty())
}

/// Largest icon side read.
const ICON_MAX: i32 = 64;

/// `bitmap` as top-down BGRA, untouched.
unsafe fn bgra(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let rows = unsafe { GetDIBits(dc, bitmap, 0, height as u32, Some(pixels.as_mut_ptr().cast()), &raw mut info, DIB_RGB_COLORS) };
    (rows == height).then_some(pixels)
}

pub(super) fn icon(id: WindowId) -> Option<Image> {
    let h = hwnd(id);
    unsafe {
        let ask = |kind: u32| {
            let mut icon = 0usize;
            let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK;
            SendMessageTimeoutW(h, WM_GETICON, WPARAM(kind as usize), LPARAM(0), flags, 200, Some(&raw mut icon));
            icon
        };
        let icon = [ask(ICON_BIG), ask(ICON_SMALL2), GetClassLongPtrW(h, GCLP_HICON)].into_iter().find(|icon| *icon != 0)?;
        let mut info = ICONINFO::default();
        GetIconInfo(HICON(icon as *mut _), &raw mut info).ok()?;
        let (color, mask) = (info.hbmColor, info.hbmMask);
        let mut size = BITMAP::default();
        let measured = !color.is_invalid() && GetObjectW(HGDIOBJ(color.0), size_of::<BITMAP>() as i32, Some((&raw mut size).cast())) != 0;
        let (w, ht) = (size.bmWidth, size.bmHeight);
        let screen = GetDC(None);
        let pixels = if measured && w > 0 && ht > 0 && w <= ICON_MAX && ht <= ICON_MAX {
            bgra(screen, color, w, ht).map(|mut pixels| {
                // Icons without alpha: opaque where the mask is black.
                if pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
                    let mask = bgra(screen, mask, w, ht);
                    for (ix, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let transparent = mask.as_ref().is_some_and(|mask| mask[ix * 4] != 0);
                        pixel[3] = if transparent { 0 } else { 255 };
                    }
                }
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                pixels
            })
        } else {
            None
        };
        ReleaseDC(None, screen);
        if !color.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
        if !mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
        Some(Image { width: w as u32, height: ht as u32, rgba: pixels? })
    }
}

/// Every top-level window's handle, front to back.
fn top_level() -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(h);
        BOOL(1)
    }
    let mut handles: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM((&raw mut handles) as isize));
    }
    handles
}

pub(super) fn windows() -> Result<Vec<Window>> {
    let _dpi = DpiScope::enter();
    let handles = top_level();
    let foreground = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    let me = unsafe { GetCurrentProcessId() };
    let mut names: HashMap<u32, String> = HashMap::new();
    Ok(handles
        .into_iter()
        .map(|h| {
            let pid = pid_of(h);
            let process = names.entry(pid).or_insert_with(|| process_name(pid)).clone();
            Window {
                id: h.0 as isize,
                title: title(h),
                dove: pid == me || super::is_dove(&process),
                process,
                pid,
                bounds: visible_frame(h),
                visible: unsafe { IsWindowVisible(h) }.as_bool() && !cloaked(h),
                minimized: unsafe { IsIconic(h) }.as_bool(),
                foreground: h == foreground,
            }
        })
        .collect())
}

pub(super) fn monitors() -> Result<Vec<Monitor>> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
            list.push(Monitor { rect: rect(info.rcMonitor), primary: info.dwFlags & 1 != 0 });
        }
        BOOL(1)
    }
    let _dpi = DpiScope::enter();
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM((&raw mut list) as isize));
    }
    list.sort_by_key(|monitor| (!monitor.primary, monitor.rect.x, monitor.rect.y));
    Ok(list)
}

/// `at` is the window, or a popup of it (a menu, a dropdown, a window it
/// owns): what a click on the window's UI can open.
fn belongs(at: HWND, window: &Window) -> bool {
    if at.0.is_null() {
        return false;
    }
    let root = unsafe { GetAncestor(at, GA_ROOT) };
    let target = hwnd(window.id);
    if root == target {
        return true;
    }
    let mut owner = root;
    for _ in 0..10 {
        match unsafe { GetWindow(owner, GW_OWNER) } {
            Ok(next) if !next.0.is_null() => {
                if next == target {
                    return true;
                }
                owner = next;
            }
            _ => break,
        }
    }
    let style = unsafe { GetWindowLongW(root, GWL_STYLE) } as u32;
    pid_of(root) == window.pid && (class(root) == "#32768" || style & WS_CAPTION.0 != WS_CAPTION.0)
}

pub(super) fn foreground_is(window: &Window) -> Result<()> {
    let foreground = unsafe { GetForegroundWindow() };
    if belongs(foreground, window) {
        return Ok(());
    }
    let root = unsafe { GetAncestor(foreground, GA_ROOT) };
    Err(os(format!("The focus is on \"{}\", not {}", title(root), window.describe())))
}

fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn focus(window: &Window) -> Result<()> {
    let _dpi = DpiScope::enter();
    let h = hwnd(window.id);
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if foreground_is(window).is_ok() {
            return Ok(());
        }
        let _ = SetForegroundWindow(h);
        if wait_for(Duration::from_millis(300), || foreground_is(window).is_ok()) {
            return Ok(());
        }
        // Windows lets the process that sent the last input take the
        // foreground: send an empty mouse move, then join the foreground
        // thread's input for the switch.
        send(&[mouse(0, 0, MOUSEEVENTF_MOVE)])?;
        let _ = SetForegroundWindow(h);
        if !wait_for(Duration::from_millis(200), || foreground_is(window).is_ok()) {
            let theirs = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let mine = GetCurrentThreadId();
            let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
            let _ = SetForegroundWindow(h);
            if attached {
                let _ = AttachThreadInput(mine, theirs, false);
            }
        }
        // What Alt+Tab does, allowed more often than SetForegroundWindow.
        if !wait_for(Duration::from_millis(200), || foreground_is(window).is_ok()) {
            SwitchToThisWindow(h, true);
        }
    }
    if wait_for(Duration::from_millis(500), || foreground_is(window).is_ok()) {
        Ok(())
    } else {
        foreground_is(window).map_err(|error| {
            os(format!(
                "Windows didn't let me bring {} to the front (the user may be working in another window). {error}. \
                 Name an `element` to click into it first, or ask the user to bring it forward.",
                window.describe()
            ))
        })
    }
}

fn window_at(point: (i32, i32)) -> HWND {
    unsafe { WindowFromPoint(POINT { x: point.0, y: point.1 }) }
}

pub(super) fn reaches(window: &Window, point: (i32, i32)) -> bool {
    let _dpi = DpiScope::enter();
    belongs(window_at(point), window)
}

pub(super) fn point_on(window: &Window, point: (i32, i32)) -> Result<()> {
    let _dpi = DpiScope::enter();
    if belongs(window_at(point), window) {
        return Ok(());
    }
    let _ = focus(window);
    let hit = window_at(point);
    if belongs(hit, window) {
        return Ok(());
    }
    if hit.0.is_null() {
        return Err(os(format!(
            "That point of {} is off-screen; move the window on screen or act on an element with a pattern.",
            window.describe()
        )));
    }
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    Err(os(format!(
        "That point is covered by \"{}\" ({}), not {}; nothing was done.",
        title(root),
        process_name(pid_of(root)),
        window.describe()
    )))
}

// ---- capture ----

/// `bitmap` (`width`×`height`, selected into no DC) as top-down RGBA,
/// opaque.
unsafe fn bits(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    let mut pixels = unsafe { bgra(dc, bitmap, width, height) }?;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    Some(pixels)
}

/// The pixels of `area` (screen pixels) of window `h`, whose window rect
/// is `outer`, as the window prints itself: also where it is covered or
/// off-screen. `None` when it doesn't print.
fn print(h: HWND, outer: Rect, area: Rect) -> Option<Image> {
    if outer.is_empty() || area.is_empty() {
        return None;
    }
    let pixels = unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, outer.w, outer.h);
        let previous = SelectObject(memory, bitmap.into());
        let printed = PrintWindow(h, memory, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        SelectObject(memory, previous);
        let pixels = if printed { bits(memory, bitmap, outer.w, outer.h) } else { None };
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        pixels?
    };
    let (ox, oy) = ((area.x - outer.x).max(0) as usize, (area.y - outer.y).max(0) as usize);
    let w = (area.w as usize).min(outer.w as usize - ox.min(outer.w as usize));
    let h = (area.h as usize).min(outer.h as usize - oy.min(outer.h as usize));
    let mut cropped = Vec::with_capacity(w * h * 4);
    for row in oy..oy + h {
        let start = (row * outer.w as usize + ox) * 4;
        cropped.extend_from_slice(&pixels[start..start + w * 4]);
    }
    // A composed surface PrintWindow couldn't render is black.
    (w > 0 && h > 0 && !cropped.as_chunks::<4>().0.iter().all(|p| p[..3] == [0, 0, 0])).then_some(Image {
        width: w as u32,
        height: h as u32,
        rgba: cropped,
    })
}

pub(super) fn capture_screen(area: Rect) -> Result<Image> {
    if area.is_empty() {
        return Err(os("Nothing to capture: the area is empty."));
    }
    let _dpi = DpiScope::enter();
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, area.w, area.h);
        let previous = SelectObject(memory, bitmap.into());
        let copied = BitBlt(memory, 0, 0, area.w, area.h, Some(screen), area.x, area.y, ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0));
        SelectObject(memory, previous);
        let pixels = copied.ok().and_then(|()| bits(memory, bitmap, area.w, area.h));
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        pixels.map(|rgba| Image { width: area.w as u32, height: area.h as u32, rgba }).ok_or_else(|| os("Can't read the screen."))
    }
}

pub(super) fn capture_window(window: &Window, area: Rect) -> Result<Image> {
    if area.is_empty() {
        return Err(os("Nothing to capture: the area is empty."));
    }
    let _dpi = DpiScope::enter();
    let h = hwnd(window.id);
    let mut outer = RECT::default();
    unsafe { GetWindowRect(h, &raw mut outer) }.map_err(|error| os(format!("Can't measure the window: {error}")))?;
    match print(h, rect(outer), area) {
        Some(printed) => Ok(printed),
        None => capture_screen(area),
    }
}

pub(super) fn print_window(id: WindowId) -> Option<Image> {
    let h = hwnd(id);
    let outer = |h| {
        let mut outer = RECT::default();
        unsafe { GetWindowRect(h, &raw mut outer) }.ok().map(|()| rect(outer)).filter(|outer| !outer.is_empty())
    };
    // On screen: the window, and the frame drawn of it (a border for
    // resizing isn't).
    let (screen, visible) = {
        let _dpi = DpiScope::enter();
        (outer(h)?, visible_frame(h))
    };
    // A window that isn't DPI aware prints itself at its own size, not
    // at the size the screen shows it scaled to.
    let _dpi = DpiScope::of(h);
    let own = outer(h)?;
    let scale = f64::from(own.w) / f64::from(screen.w);
    let scaled = |pixels: i32| (f64::from(pixels) * scale).round() as i32;
    let area = Rect {
        x: own.x + scaled(visible.x - screen.x),
        y: own.y + scaled(visible.y - screen.y),
        w: scaled(visible.w),
        h: scaled(visible.h),
    };
    print(h, own, area)
}

// ---- input ----

fn mouse(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn wheel(delta: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    let mut input = mouse(0, 0, flags);
    input.Anonymous.mi.mouseData = delta as u32;
    input
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// Keys that need `KEYEVENTF_EXTENDEDKEY`.
fn is_extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5D | 0x90 | 0x2C | 0x5B)
}

fn vk_flags(vk: u16, up: bool) -> KEYBD_EVENT_FLAGS {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    flags
}

fn send(inputs: &[INPUT]) -> Result<()> {
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(os("Windows blocked the input (the window may run as administrator, or the desktop is locked)."))
    }
}

/// Down and up flags of `button`, for the buttons as the user has them.
fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let (left, right) = ((MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP), (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP));
    match button {
        MouseButton::Left if swapped => right,
        MouseButton::Left => left,
        MouseButton::Right if swapped => left,
        MouseButton::Right => right,
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

pub(super) fn move_pointer(point: (i32, i32)) -> Result<()> {
    let _dpi = DpiScope::enter();
    if unsafe { SetCursorPos(point.0, point.1) }.is_ok() {
        // A real move event, for apps that track the pointer from input.
        send(&[mouse(0, 0, MOUSEEVENTF_MOVE)])?;
    } else {
        // An absolute move over the whole desktop, in its 0..65535 units.
        let (x, y, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let nx = ((i64::from(point.0 - x) * 65535 + i64::from(w - 1) / 2) / i64::from(w - 1)) as i32;
        let ny = ((i64::from(point.1 - y) * 65535 + i64::from(h - 1) / 2) / i64::from(h - 1)) as i32;
        send(&[mouse(nx, ny, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)])?;
    }
    let mut now = POINT::default();
    let _ = unsafe { GetCursorPos(&raw mut now) };
    if (now.x - point.0).abs() > 2 || (now.y - point.1).abs() > 2 {
        let front = title(unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) });
        return Err(os(format!(
            "Windows didn't let me move the pointer: \"{front}\" is in front and may run as administrator, which blocks \
             input from other apps. Nothing was clicked; ask the user to switch away from it."
        )));
    }
    Ok(())
}

pub(super) fn click(button: MouseButton, _nth: u32) -> Result<()> {
    let (down, up) = button_flags(button);
    send(&[mouse(0, 0, down), mouse(0, 0, up)])
}

pub(super) fn mouse_button(button: MouseButton, down: bool) -> Result<()> {
    let (press, release) = button_flags(button);
    send(&[mouse(0, 0, if down { press } else { release })])
}

pub(super) fn scroll(horizontal: bool, forward: bool) -> Result<()> {
    if horizontal {
        send(&[wheel(if forward { 120 } else { -120 }, MOUSEEVENTF_HWHEEL)])
    } else {
        send(&[wheel(if forward { -120 } else { 120 }, MOUSEEVENTF_WHEEL)])
    }
}

pub(super) fn type_text(text: &str) -> Result<()> {
    let mut inputs = Vec::new();
    for c in text.chars() {
        match c {
            '\n' | '\r' => {
                inputs.push(key_input(VK_RETURN, 0, vk_flags(VK_RETURN, false)));
                inputs.push(key_input(VK_RETURN, 0, vk_flags(VK_RETURN, true)));
            }
            '\t' => {
                inputs.push(key_input(VK_TAB, 0, vk_flags(VK_TAB, false)));
                inputs.push(key_input(VK_TAB, 0, vk_flags(VK_TAB, true)));
            }
            c => {
                let mut buffer = [0u16; 2];
                for unit in c.encode_utf16(&mut buffer) {
                    inputs.push(key_input(0, *unit, KEYEVENTF_UNICODE));
                    inputs.push(key_input(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
    }
    send(&inputs)
}

/// The virtual key and the modifiers a character needs on this layout.
fn char_key(c: char) -> Option<(u16, Vec<u16>)> {
    let mut buffer = [0u16; 2];
    let units = c.encode_utf16(&mut buffer);
    if units.len() != 1 {
        return None;
    }
    let scan = unsafe { VkKeyScanW(units[0]) };
    if scan == -1 {
        return None;
    }
    let (vk, shift) = ((scan as u16) & 0xFF, ((scan as u16) >> 8) & 0xFF);
    let mut mods = Vec::new();
    for (bit, vk) in [(1, VK_SHIFT), (2, VK_CONTROL), (4, VK_MENU)] {
        if shift & bit != 0 {
            mods.push(vk);
        }
    }
    Some((vk, mods))
}

pub(super) fn press(held: &[u16], key: Key) -> Result<()> {
    let (vk, mut mods) = match key {
        Key::Vk(vk) => (vk, Vec::new()),
        Key::Char(c) => char_key(c).ok_or_else(|| os(format!("`{c}` has no key on this keyboard layout; use op `type`.")))?,
    };
    for held in held {
        if !mods.contains(held) {
            mods.push(*held);
        }
    }
    let mut inputs: Vec<INPUT> = mods.iter().map(|&m| key_input(m, 0, vk_flags(m, false))).collect();
    inputs.push(key_input(vk, 0, vk_flags(vk, false)));
    inputs.push(key_input(vk, 0, vk_flags(vk, true)));
    inputs.extend(mods.iter().rev().map(|&m| key_input(m, 0, vk_flags(m, true))));
    send(&inputs)
}

// ---- UI Automation ----

/// A UI Automation instance, with how long it gives an app to answer.
struct Uia(IUIAutomation);

// UI Automation's client objects are free-threaded: the MTA is kept alive
// (`CoIncrementMTAUsage`) and every call runs in it.
unsafe impl Send for Uia {}
unsafe impl Sync for Uia {}

/// An element, kept alive across calls.
#[derive(Clone)]
pub(super) struct Element(IUIAutomationElement);

unsafe impl Send for Element {}
unsafe impl Sync for Element {}

fn start_uia(timeout_ms: u32) -> std::result::Result<Uia, String> {
    let _com = ComScope::enter();
    unsafe {
        CoIncrementMTAUsage().map_err(|error| format!("Can't start COM: {error}"))?;
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
            .map_err(|error| format!("Can't start UI Automation: {error}"))?;
        // A hung app answers with a timeout instead of holding the call.
        if let Ok(second) = automation.cast::<IUIAutomation2>() {
            let _ = second.SetConnectionTimeout(timeout_ms);
            let _ = second.SetTransactionTimeout(timeout_ms);
        }
        Ok(Uia(automation))
    }
}

/// For driving: five seconds for each answer.
static DRIVING: LazyLock<std::result::Result<Uia, String>> = LazyLock::new(|| start_uia(5000));
/// For a glance while a wait looks at a program: half a second.
static GLANCE: LazyLock<std::result::Result<Uia, String>> = LazyLock::new(|| start_uia(500));

fn uia(patience: Patience) -> Result<&'static IUIAutomation> {
    let started = match patience {
        Patience::Driving => &*DRIVING,
        Patience::Glance => &*GLANCE,
    };
    started.as_ref().map(|uia| &uia.0).map_err(|error| os(error.clone()))
}

fn uia_error(what: &str) -> impl Fn(::windows::core::Error) -> Error + '_ {
    move |error| os(format!("UI Automation couldn't {what}: {}", error.message()))
}

/// UI Automation control type ids (50000…) by name.
fn role_name(control_type: i32) -> &'static str {
    const ROLES: [&str; 41] = [
        "Button",
        "Calendar",
        "CheckBox",
        "ComboBox",
        "Edit",
        "Hyperlink",
        "Image",
        "ListItem",
        "List",
        "Menu",
        "MenuBar",
        "MenuItem",
        "ProgressBar",
        "RadioButton",
        "ScrollBar",
        "Slider",
        "Spinner",
        "StatusBar",
        "Tab",
        "TabItem",
        "Text",
        "ToolBar",
        "ToolTip",
        "Tree",
        "TreeItem",
        "Custom",
        "Group",
        "Thumb",
        "DataGrid",
        "DataItem",
        "Document",
        "SplitButton",
        "Window",
        "Pane",
        "Header",
        "HeaderItem",
        "Table",
        "TitleBar",
        "Separator",
        "SemanticZoom",
        "AppBar",
    ];
    usize::try_from(control_type - 50000).ok().and_then(|ix| ROLES.get(ix)).copied().unwrap_or("Element")
}

/// The cached subtree of `root` (control view) with what a tree shows.
fn read_tree(automation: &IUIAutomation, root: &IUIAutomationElement) -> Result<Node> {
    unsafe {
        let request = automation.CreateCacheRequest().map_err(uia_error("read the tree"))?;
        for property in [
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
            UIA_ValueValuePropertyId,
            UIA_ToggleToggleStatePropertyId,
        ] {
            request.AddProperty(property).map_err(uia_error("read the tree"))?;
        }
        request.AddPattern(UIA_ValuePatternId).map_err(uia_error("read the tree"))?;
        request.AddPattern(UIA_TogglePatternId).map_err(uia_error("read the tree"))?;
        request.SetTreeScope(TreeScope_Subtree).map_err(uia_error("read the tree"))?;
        let filter = automation.ControlViewCondition().map_err(uia_error("read the tree"))?;
        request.SetTreeFilter(&filter).map_err(uia_error("read the tree"))?;
        let cached = root.BuildUpdatedCache(&request).map_err(uia_error("read the window's elements"))?;
        let mut budget = 20_000usize;
        let mut texts = 10usize;
        Ok(node(&cached, &mut budget, &mut texts))
    }
}

fn node(element: &IUIAutomationElement, budget: &mut usize, texts: &mut usize) -> Node {
    *budget = budget.saturating_sub(1);
    unsafe {
        let role = role_name(element.CachedControlType().map(|t| t.0).unwrap_or_default());
        let password = element.CachedIsPassword().is_ok_and(|b| b.as_bool());
        let mut value = if password {
            None
        } else {
            element
                .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|pattern| pattern.CachedValue())
                .ok()
                .map(|value| value.to_string())
                .filter(|value| !value.is_empty())
        };
        // Documents without a value pattern (rich edits) say their text.
        if value.is_none() && !password && matches!(role, "Document" | "Edit") && *texts > 0 {
            *texts -= 1;
            value = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .and_then(|pattern| pattern.DocumentRange())
                .and_then(|range| range.GetText(20_000))
                .ok()
                .map(|text| text.to_string())
                .filter(|text| !text.is_empty());
        }
        let toggled = element
            .GetCachedPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            .and_then(|pattern| pattern.CachedToggleState())
            .ok()
            .and_then(|state| {
                if state == ToggleState_On {
                    Some(true)
                } else if state == ToggleState_Off {
                    Some(false)
                } else {
                    None
                }
            });
        let mut children = Vec::new();
        if let Ok(list) = element.GetCachedChildren() {
            let len = list.Length().unwrap_or_default();
            for ix in 0..len {
                if *budget == 0 {
                    break;
                }
                if let Ok(child) = list.GetElement(ix) {
                    children.push(node(&child, budget, texts));
                }
            }
        }
        Node {
            role,
            name: element.CachedName().map(|name| name.to_string()).unwrap_or_default(),
            value,
            rect: element.CachedBoundingRectangle().map(rect).unwrap_or_default(),
            focused: element.CachedHasKeyboardFocus().is_ok_and(|b| b.as_bool()),
            enabled: element.CachedIsEnabled().is_ok_and(|b| b.as_bool()),
            password,
            toggled,
            focusable: element.CachedIsKeyboardFocusable().is_ok_and(|b| b.as_bool()),
            children,
            element: super::Element(Element(element.clone())),
        }
    }
}

pub(super) fn ui_tree(id: WindowId, patience: Patience) -> Result<Node> {
    let (_dpi, _com) = (DpiScope::enter(), ComScope::enter());
    let automation = uia(patience)?;
    let root = unsafe { automation.ElementFromHandle(hwnd(id)) }.map_err(uia_error("reach the window"))?;
    read_tree(automation, &root)
}

pub(super) fn element_tree(element: &Element) -> Result<Node> {
    let (_dpi, _com) = (DpiScope::enter(), ComScope::enter());
    read_tree(uia(Patience::Driving)?, &element.0)
}

pub(super) fn element_at(point: (i32, i32)) -> Option<Element> {
    let (_dpi, _com) = (DpiScope::enter(), ComScope::enter());
    unsafe { uia(Patience::Driving).ok()?.ElementFromPoint(POINT { x: point.0, y: point.1 }) }.ok().map(Element)
}

pub(super) fn focused_element() -> Option<Element> {
    let _com = ComScope::enter();
    unsafe { uia(Patience::Driving).ok()?.GetFocusedElement() }.ok().map(Element)
}

impl Element {
    pub(super) fn bounds(&self) -> Result<Rect> {
        let (_dpi, _com) = (DpiScope::enter(), ComScope::enter());
        unsafe { self.0.CurrentBoundingRectangle() }.map(rect).map_err(uia_error("read the element"))
    }

    pub(super) fn role(&self) -> &'static str {
        let _com = ComScope::enter();
        role_name(unsafe { self.0.CurrentControlType() }.map(|t| t.0).unwrap_or_default())
    }

    pub(super) fn name(&self) -> String {
        let _com = ComScope::enter();
        unsafe { self.0.CurrentName() }.map(|n| n.to_string()).unwrap_or_default()
    }

    pub(super) fn is_password(&self) -> bool {
        let _com = ComScope::enter();
        unsafe { self.0.CurrentIsPassword() }.is_ok_and(|b| b.as_bool())
    }

    pub(super) fn focus(&self) -> Result<()> {
        let _com = ComScope::enter();
        unsafe { self.0.SetFocus() }.map_err(uia_error("focus the element"))
    }

    /// Click through its pattern (no pointer): invoke, toggle, select,
    /// expand.
    pub(super) fn press(&self) -> Option<&'static str> {
        let _com = ComScope::enter();
        let element = &self.0;
        unsafe {
            if let Ok(pattern) = element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                && pattern.Invoke().is_ok()
            {
                return Some("Invoked");
            }
            if let Ok(pattern) = element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                && pattern.Toggle().is_ok()
            {
                return Some("Toggled");
            }
            if let Ok(pattern) = element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                && pattern.Select().is_ok()
            {
                return Some("Selected");
            }
            if let Ok(pattern) = element.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                && pattern.Expand().is_ok()
            {
                return Some("Expanded");
            }
        }
        None
    }

    /// The middle, when the element itself is there (UI Automation's
    /// clickable point of an edit box is often on its edge); else its
    /// clickable point; else the middle.
    pub(super) fn click_point(&self) -> Option<(i32, i32)> {
        let (_dpi, _com) = (DpiScope::enter(), ComScope::enter());
        let automation = uia(Patience::Driving).ok()?;
        let bounds = unsafe { self.0.CurrentBoundingRectangle() }.map(rect).ok().filter(|bounds| !bounds.is_empty())?;
        let center = bounds.center();
        let at_center = unsafe {
            automation.ElementFromPoint(POINT { x: center.0, y: center.1 }).and_then(|hit| automation.CompareElements(&hit, &self.0))
        }
        .is_ok_and(|same| same.as_bool());
        let mut point = POINT::default();
        let clickable = !at_center && unsafe { self.0.GetClickablePoint(&raw mut point) }.is_ok_and(|b| b.as_bool());
        Some(if clickable { (point.x, point.y) } else { center })
    }
}

// ---- another program's dialogs ----

pub(super) fn top_windows(pids: &[u32]) -> Vec<TopWindow> {
    top_level()
        .into_iter()
        .filter_map(|h| {
            let pid = pid_of(h);
            pids.binary_search(&pid).ok()?;
            let (style, ex_style, owner, visible, minimized) = unsafe {
                (
                    GetWindowLongW(h, GWL_STYLE) as u32,
                    GetWindowLongW(h, GWL_EXSTYLE) as u32,
                    GetWindow(h, GW_OWNER).ok().filter(|owner| !owner.0.is_null()),
                    IsWindowVisible(h).as_bool(),
                    IsIconic(h).as_bool(),
                )
            };
            let mut outer = RECT::default();
            let sized = unsafe { GetWindowRect(h, &raw mut outer) }.is_ok() && !rect(outer).is_empty();
            Some(TopWindow {
                id: h.0 as isize,
                pid,
                class: class(h),
                title: title(h),
                shown: visible && !minimized && sized,
                caption: style & WS_CAPTION.0 == WS_CAPTION.0,
                sizes: style & (WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0) != 0,
                tool: ex_style & WS_EX_TOOLWINDOW.0 != 0,
                owned: owner.is_some(),
                modal: owner.is_some_and(|owner| !unsafe { IsWindowEnabled(owner) }.as_bool()),
            })
        })
        .collect()
}

pub(super) fn is_open(id: WindowId) -> bool {
    let h = hwnd(id);
    unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() }
}

/// Child controls read of one window at most.
const MAX_CONTROLS: usize = 300;
/// How long one question to a window may take. A window that lets it
/// pass is asked nothing more.
const ANSWER_MS: u32 = 200;

/// Questions to another program's window, within one deadline for all of
/// them and until the first that isn't answered: a program that is hung,
/// or busy for seconds at a time, holds a read for [`ANSWER_MS`] once.
struct Asking {
    until: Instant,
    /// The window didn't answer (or Windows knows it to be hung): it is
    /// asked nothing more.
    silent: bool,
}

impl Asking {
    /// For a read of window `h` that ends by `until`. The first question
    /// costs the window nothing, and tells whether it answers at all.
    fn of(h: HWND, until: Instant) -> Self {
        let mut asking = Self { until, silent: unsafe { IsHungAppWindow(h) }.as_bool() };
        asking.send(h, WM_NULL, 0, 0);
        asking
    }

    /// `message` sent to `h`: its answer; `None` when it wasn't asked or
    /// didn't answer in time.
    fn send(&mut self, h: HWND, message: u32, wparam: usize, lparam: isize) -> Option<usize> {
        let left = self.until.saturating_duration_since(Instant::now()).as_millis().min(u128::from(ANSWER_MS)) as u32;
        if self.silent || left == 0 {
            self.silent = true;
            return None;
        }
        let mut answer = 0usize;
        let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK;
        let answered = unsafe { SendMessageTimeoutW(h, message, WPARAM(wparam), LPARAM(lparam), flags, left, Some(&raw mut answer)) };
        if answered.0 == 0 {
            self.silent = true;
            return None;
        }
        Some(answer)
    }
}

/// The visible child controls of window `h`, in the window's own order.
/// A label's or a button's text is what Windows itself keeps of it, read
/// without asking the program; only a text box has to be asked.
fn child_controls(h: HWND, asking: &mut Asking) -> Vec<Control> {
    unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(h);
        BOOL((list.len() < MAX_CONTROLS) as i32)
    }
    let mut children: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(collect), LPARAM((&raw mut children) as isize));
    }
    let mut buffer = vec![0u16; 4096];
    children
        .into_iter()
        // Visible with every window above it: a wizard's other pages aren't.
        .filter(|child| unsafe { IsWindowVisible(*child) }.as_bool())
        .map(|child| {
            let class = class(child);
            let style = unsafe { GetWindowLongW(child, GWL_STYLE) } as u32;
            let len = match part(&class, style) {
                Part::Button(_) | Part::Choice | Part::Text => unsafe { GetWindowTextW(child, &mut buffer) }.max(0) as usize,
                Part::Box(_) => asking.send(child, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as isize).unwrap_or(0),
                Part::Secret | Part::Progress | Part::Holder | Part::Other => 0,
            };
            Control {
                class,
                style,
                id: unsafe { GetDlgCtrlID(child) },
                text: String::from_utf16_lossy(&buffer[..len.min(buffer.len())]),
                enabled: unsafe { IsWindowEnabled(child) }.as_bool(),
            }
        })
        .collect()
}

pub(super) fn controls(id: WindowId, until: Instant) -> Option<Controls> {
    let h = hwnd(id);
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return None;
    }
    let mut asking = Asking::of(h, until);
    let controls = child_controls(h, &mut asking);
    // Only a dialog box answers `DM_GETDEFID`; to another window the
    // message number means something of its own.
    let default = (class(h) == "#32770").then(|| asking.send(h, DM_GETDEFID, 0, 0)).flatten();
    let default = default.filter(|answer| (answer >> 16) as u32 & 0xFFFF == DC_HASDEFID).map(|answer| (answer & 0xFFFF) as i32);
    Some(Controls { controls, default, unanswered: asking.silent })
}

pub(super) fn outranks(pid: u32) -> bool {
    /// The integrity level of `process`: 0x2000 medium, 0x3000 high.
    unsafe fn level(process: HANDLE) -> Option<u32> {
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(process, TOKEN_QUERY, &raw mut token).ok()?;
            // u64s, so that the label in it is aligned.
            let mut buffer = [0u64; 16];
            let mut len = 0u32;
            let read = GetTokenInformation(
                token,
                TokenIntegrityLevel,
                Some(buffer.as_mut_ptr().cast()),
                size_of_val(&buffer) as u32,
                &raw mut len,
            );
            let _ = CloseHandle(token);
            read.ok()?;
            let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let parts = u32::from(*GetSidSubAuthorityCount(sid));
            (parts > 0).then(|| *GetSidSubAuthority(sid, parts - 1))
        }
    }
    // SAFETY: handles opened and closed here; the buffer is as large as said.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let theirs = level(process);
        let _ = CloseHandle(process);
        matches!((theirs, level(GetCurrentProcess())), (Some(theirs), Some(ours)) if theirs > ours)
    }
}

// ---- clipboard ----

struct Clipboard;

impl Clipboard {
    fn open() -> Result<Self> {
        for _ in 0..25 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(Self);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(os("The clipboard is busy (another app holds it); try again."))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

const CF_UNICODETEXT: u32 = 13;

pub(super) fn clipboard_text() -> Result<Option<String>> {
    let _open = Clipboard::open()?;
    unsafe {
        let Ok(handle) = GetClipboardData(CF_UNICODETEXT) else {
            return Ok(None);
        };
        let global = HGLOBAL(handle.0);
        let data = GlobalLock(global) as *const u16;
        if data.is_null() {
            return Err(os("Can't read the clipboard."));
        }
        let max = GlobalSize(global) / 2;
        let len = (0..max).find(|&ix| *data.add(ix) == 0).unwrap_or(max);
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(data, len));
        let _ = GlobalUnlock(global);
        Ok(Some(text))
    }
}

pub(super) fn set_clipboard_text(text: &str) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let _open = Clipboard::open()?;
    unsafe {
        EmptyClipboard().map_err(|error| os(format!("Can't empty the clipboard: {error}")))?;
        let global = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|error| os(format!("Can't allocate: {error}")))?;
        let data = GlobalLock(global) as *mut u16;
        if data.is_null() {
            let _ = GlobalFree(Some(global));
            return Err(os("Can't write the clipboard."));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), data, wide.len());
        let _ = GlobalUnlock(global);
        if let Err(error) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(global.0))) {
            let _ = GlobalFree(Some(global));
            return Err(os(format!("Can't set the clipboard: {error}")));
        }
    }
    Ok(())
}

// ---- the stop key ----
//
// A hotkey belongs to the thread that registers it, so one thread of its
// own registers and unregisters it and receives `WM_HOTKEY`.

const HOTKEY_ID: i32 = 0x0D0E;
/// To the hotkey thread: register (`wparam` 1) or unregister (0); `lparam`
/// is a boxed `mpsc::Sender<()>` to answer on once done.
const WM_SET: u32 = WM_APP + 1;
/// How long a change waits for the hotkey thread.
const ACK_WAIT: Duration = Duration::from_secs(1);

/// The hotkey thread's id; a `OnceLock` so that turning the hotkey off
/// before it was ever on doesn't start the thread.
static THREAD: OnceLock<Option<u32>> = OnceLock::new();

/// Tell the hotkey thread to hold Esc or not, and wait until it is done.
pub(super) fn hold_stop_key(register: bool) {
    // Nothing to unregister before the thread ever ran.
    if !register && THREAD.get().is_none() {
        return;
    }
    let Some(thread) = *THREAD.get_or_init(start_hotkey_thread) else {
        return;
    };
    let (ack, done) = mpsc::channel::<()>();
    let ack = Box::into_raw(Box::new(ack));
    let posted = unsafe { PostThreadMessageW(thread, WM_SET, WPARAM(usize::from(register)), LPARAM(ack as isize)) };
    if posted.is_err() {
        // Not delivered: the box is still ours.
        drop(unsafe { Box::from_raw(ack) });
        log::warn!("the Esc hotkey thread didn't take a message");
        return;
    }
    let _ = done.recv_timeout(ACK_WAIT);
}

/// The hotkey thread's id, once its message queue exists.
fn start_hotkey_thread() -> Option<u32> {
    let (ready, id) = mpsc::channel();
    let spawned = thread::Builder::new().name("dove-esc-hotkey".into()).spawn(move || {
        let mut msg = MSG::default();
        // Makes the thread's message queue, so messages can be posted to it.
        let _ = unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_NOREMOVE) };
        let _ = ready.send(unsafe { GetCurrentThreadId() });
        let mut registered = false;
        while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
            match msg.message {
                WM_HOTKEY if msg.wParam.0 == HOTKEY_ID as usize => super::stop_key_pressed(),
                WM_SET => {
                    let register = msg.wParam.0 != 0;
                    if register != registered {
                        if register {
                            registered = unsafe { RegisterHotKey(None, HOTKEY_ID, MOD_NOREPEAT, u32::from(VK_ESCAPE.0)) }.is_ok();
                            if !registered {
                                log::warn!("Esc can't stop input driving: another app holds Esc as a hotkey");
                            }
                        } else {
                            let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID) };
                            registered = false;
                        }
                    }
                    if msg.lParam.0 != 0 {
                        let ack = unsafe { Box::from_raw(msg.lParam.0 as *mut mpsc::Sender<()>) };
                        let _ = ack.send(());
                    }
                }
                _ => {}
            }
        }
    });
    if let Err(error) = spawned {
        log::warn!("can't start the Esc hotkey thread: {error}");
        return None;
    }
    id.recv().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_types_name_roles() {
        assert_eq!(role_name(50000), "Button");
        assert_eq!(role_name(50040), "AppBar");
        assert_eq!(role_name(1), "Element");
    }

    #[test]
    fn keys_that_need_the_extended_flag() {
        assert!(is_extended(0x25) && is_extended(0x2E) && !is_extended(VK_RETURN) && !is_extended(b'A' as u16));
    }
}
