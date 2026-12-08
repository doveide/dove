//! Win32: `SetWindowPos`, window regions, extended styles, comctl32
//! subclasses (`SetWindowSubclass`: GPUI's window procedure keeps receiving
//! every other message), `PrintWindow`, `EnumDisplayMonitors`.

use std::cell::{Cell, RefCell};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, ClientToScreen, CombineRgn, CreateCompatibleBitmap,
            CreateCompatibleDC, CreatePolygonRgn, CreateRectRgn, CreateRoundRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject,
            EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, HRGN, MONITORINFO,
            MONITORINFOEXW, RGN_OR, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject, SetWindowRgn, WINDING,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PW_CLIENTONLY, PrintWindow},
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Shell::{
                DefSubclassProc, GetWindowSubclass, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
                RemoveWindowSubclass, SHQueryUserNotificationState, SetWindowSubclass,
            },
            WindowsAndMessaging::{
                CreateIconFromResourceEx, DestroyIcon, GWL_EXSTYLE, GetClientRect, GetCursorPos, GetWindowLongPtrW,
                GetWindowRect, HICON, HTTRANSPARENT, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL,
                InternalGetWindowText, IsIconic, IsWindow, IsWindowVisible, LR_DEFAULTCOLOR, LWA_ALPHA,
                LookupIconIdFromDirectoryEx, MA_NOACTIVATE, MONITORINFOF_PRIMARY, PW_RENDERFULLCONTENT, SW_HIDE,
                SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
                SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_DPICHANGED, WM_MOUSEACTIVATE,
                WM_NCDESTROY, WM_NCHITTEST, WM_SETICON, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
            },
        },
    },
    core::BOOL,
};

use super::{Handle, Icons, Image, Info, Monitor, Op, Rect, Shape, Through, WindowId};
use crate::{Error, Result};

/// The subclass that keeps clicks from activating a window; its reference
/// data says whether they may.
const ACTIVATE_SUBCLASS: usize = 0x646f_636b; // "dock"
/// The subclass of a window clicks go through (within the thread).
const THROUGH_SUBCLASS: usize = 0x6775_6964; // "guid"
/// The subclass that keeps a window's icon sized and themed.
const ICON_SUBCLASS: usize = 0x646f_7665; // "dove"

pub fn supported(_op: Op) -> bool {
    true
}

fn hwnd(handle: Handle) -> Result<HWND> {
    match handle {
        Handle::Win32(win32) => Ok(HWND(win32.hwnd.get() as *mut _)),
        _ => Err(Error::Unsupported("a window that isn't a Win32 window")),
    }
}

fn of(WindowId(id): WindowId) -> HWND {
    HWND(id as *mut _)
}

fn os(what: &str, error: impl std::fmt::Display) -> Error {
    Error::Os(format!("{what}: {error}"))
}

pub fn id(handle: Handle) -> Option<WindowId> {
    hwnd(handle).ok().map(|hwnd| WindowId(hwnd.0 as isize))
}

fn rect_of(rect: &RECT) -> Rect {
    Rect::new(rect.left as f32, rect.top as f32, (rect.right - rect.left) as f32, (rect.bottom - rect.top) as f32)
}

/// How far the window's rectangle reaches past its client area on each side
/// (left, top, right, bottom): what is left of the frame of a borderless
/// GPUI window.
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

/// The client area's rectangle on screen.
fn client_rect(hwnd: HWND) -> Option<Rect> {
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

/// Moving onto a monitor of another scale makes GPUI resize the window for
/// that scale (`WM_DPICHANGED`); the size is put back right after.
pub fn set_rect(handle: Handle, rect: Rect) -> Result<()> {
    let hwnd = hwnd(handle)?;
    let (x, y) = (rect.x.round(), rect.y.round());
    let rect = Rect::new(x, y, (rect.right().round() - x).max(1.), (rect.bottom().round() - y).max(1.));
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
    apply().map_err(|error| os("moving the window", error))?;
    if client_rect(hwnd).is_some_and(|now| now != rect) {
        let _ = apply();
    }
    log::debug!("window: client {:?} for {rect:?}", client_rect(hwnd));
    Ok(())
}

pub fn set_region(handle: Handle, shapes: &[Shape]) -> Result<()> {
    let hwnd = hwnd(handle)?;
    unsafe {
        // Region coordinates start at the window's corner; GPUI's borderless
        // windows have their client area there, but measure.
        let mut frame = RECT::default();
        let mut origin = POINT::default();
        let (dx, dy) = if GetWindowRect(hwnd, &mut frame).is_ok() && ClientToScreen(hwnd, &mut origin).as_bool() {
            (origin.x - frame.left, origin.y - frame.top)
        } else {
            (0, 0)
        };
        let px = |value: f32| value.round() as i32;
        let region = CreateRectRgn(0, 0, 0, 0);
        for shape in shapes {
            let part: HRGN = match shape {
                Shape::RoundRect { rect, radius } => {
                    let diameter = px(radius * 2.);
                    CreateRoundRectRgn(
                        px(rect.x) + dx,
                        px(rect.y) + dy,
                        px(rect.right()) + dx + 1,
                        px(rect.bottom()) + dy + 1,
                        diameter,
                        diameter,
                    )
                },
                Shape::Polygon(points) => {
                    let points: Vec<POINT> = points.iter().map(|(x, y)| POINT { x: px(*x) + dx, y: px(*y) + dy }).collect();
                    CreatePolygonRgn(&points, WINDING)
                },
            };
            CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
            let _ = DeleteObject(HGDIOBJ(part.0));
        }
        // The system owns the region from here on.
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
            return Err(Error::Os("SetWindowRgn failed".into()));
        }
    }
    Ok(())
}

pub fn set_topmost(handle: Handle, topmost: bool) -> Result<()> {
    let after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe { SetWindowPos(hwnd(handle)?, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }
        .map_err(|error| os("restacking the window", error))
}

pub fn show(handle: Handle, visible: bool) -> Result<()> {
    let _ = unsafe { ShowWindow(hwnd(handle)?, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
    Ok(())
}

fn add_ex_style(hwnd: HWND, bits: isize) {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if style & bits != bits {
        unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | bits) };
    }
}

pub fn never_activate(handle: Handle) -> Result<()> {
    add_ex_style(hwnd(handle)?, WS_EX_NOACTIVATE.0 as isize);
    Ok(())
}

unsafe extern "system" fn activate_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    activates: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE if activates == 0 => LRESULT(MA_NOACTIVATE as isize),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(activate_proc), id);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            },
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// Installing the subclass again replaces its reference data: the flag.
pub fn click_activates(handle: Handle, activates: bool) -> Result<()> {
    if unsafe { SetWindowSubclass(hwnd(handle)?, Some(activate_proc), ACTIVATE_SUBCLASS, usize::from(activates)) }.as_bool() {
        Ok(())
    } else {
        Err(Error::Os("SetWindowSubclass failed; clicks will activate the window".into()))
    }
}

unsafe extern "system" fn through_proc(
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
                let _ = RemoveWindowSubclass(hwnd, Some(through_proc), id);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            },
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// `OwnWindows`: answer `WM_NCHITTEST` with `HTTRANSPARENT`, which passes the
/// pointer only to windows of the same thread. `AllWindows`: layered and
/// transparent, what makes Windows hit-test through a window for every app.
/// Windows paints such a window only after every window of its thread
/// under it, so the vendored GPUI draws it on each vsync by a message of its
/// own instead of `WM_PAINT` (`dove patch (click-through frames)`).
pub fn click_through(handle: Handle, through: Through) -> Result<()> {
    let hwnd = hwnd(handle)?;
    match through {
        Through::OwnWindows => {
            if !unsafe { SetWindowSubclass(hwnd, Some(through_proc), THROUGH_SUBCLASS, 0) }.as_bool() {
                return Err(Error::Os("SetWindowSubclass failed".into()));
            }
        },
        Through::AllWindows => {
            add_ex_style(hwnd, (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) as isize);
            // A layered window shows nothing until it has an opacity; fully
            // opaque leaves what GPUI composes (its own alpha) as it is.
            unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) }
                .map_err(|error| os("SetLayeredWindowAttributes", error))?;
        },
    }
    Ok(())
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

/// GPUI gives a transparent window a "transparent gradient" accent that
/// still tints what is behind: turn it off.
pub fn clear_backdrop(handle: Handle) -> Result<()> {
    windows::core::link!("user32.dll" "system" fn SetWindowCompositionAttribute(hwnd: HWND, data: *mut CompositionData) -> BOOL);
    let hwnd = hwnd(handle)?;
    let mut accent = AccentPolicy { state: 0, flags: 0, gradient: 0, animation: 0 };
    let mut data = CompositionData {
        attribute: ACCENT_POLICY,
        data: &mut accent as *mut AccentPolicy as *mut _,
        size: std::mem::size_of::<AccentPolicy>(),
    };
    if unsafe { SetWindowCompositionAttribute(hwnd, &mut data) }.as_bool() {
        Ok(())
    } else {
        Err(Error::Os("clearing the window backdrop failed".into()))
    }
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

pub fn monitors() -> Result<Vec<Monitor>> {
    let mut monitors: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut monitors as *mut Vec<Monitor> as isize));
    }
    Ok(monitors)
}

pub fn cursor() -> Result<(f32, f32)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.map_err(|error| os("GetCursorPos", error))?;
    Ok((point.x as f32, point.y as f32))
}

pub fn fullscreen_app() -> Result<bool> {
    let state = unsafe { SHQueryUserNotificationState() }.map_err(|error| os("SHQueryUserNotificationState", error))?;
    Ok(state == QUNS_BUSY || state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE)
}

/// `PrintWindow` with full content (DirectComposition included), else the
/// screen under the window.
pub fn capture(window: WindowId) -> Result<Image> {
    /// The bitmap's pixels, top-down BGRA turned RGBA (opaque).
    unsafe fn read_bits(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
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
        let rows = unsafe {
            GetDIBits(dc, bitmap, 0, height as u32, Some(pixels.as_mut_ptr().cast()), &raw mut info, DIB_RGB_COLORS)
        };
        if rows != height {
            return None;
        }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        Some(pixels)
    }

    let hwnd = of(window);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return Err(Error::Os("the window is minimized; restore it to take a screenshot".into()));
        }
        let mut rect = RECT::default();
        GetClientRect(hwnd, &raw mut rect).map_err(|error| os("measuring the window", error))?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return Err(Error::Os("the window has no visible area".into()));
        }
        let window_dc = GetDC(Some(hwnd));
        if window_dc.is_invalid() {
            return Err(Error::Os("can't reach the window to capture it".into()));
        }
        let memory_dc = CreateCompatibleDC(Some(window_dc));
        let bitmap = CreateCompatibleBitmap(window_dc, width, height);
        let result = (|| {
            if memory_dc.is_invalid() || bitmap.is_invalid() {
                return Err(Error::Os("can't allocate the screenshot".into()));
            }
            let previous = SelectObject(memory_dc, bitmap.into());
            let printed = PrintWindow(hwnd, memory_dc, PRINT_WINDOW_FLAGS(PW_CLIENTONLY.0 | PW_RENDERFULLCONTENT)).as_bool();
            SelectObject(memory_dc, previous);
            let pixels = if printed { read_bits(memory_dc, bitmap, width, height) } else { None };
            // A composed surface PrintWindow couldn't render comes back black:
            // copy what the screen shows there instead.
            let blank = |pixels: &Vec<u8>| pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[..3] == [0, 0, 0]);
            match pixels {
                Some(pixels) if !blank(&pixels) => Ok(pixels),
                _ => {
                    let mut origin = POINT::default();
                    let _ = ClientToScreen(hwnd, &raw mut origin);
                    let screen = GetDC(None);
                    let previous = SelectObject(memory_dc, bitmap.into());
                    let copied = BitBlt(
                        memory_dc,
                        0,
                        0,
                        width,
                        height,
                        Some(screen),
                        origin.x,
                        origin.y,
                        ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
                    );
                    SelectObject(memory_dc, previous);
                    ReleaseDC(None, screen);
                    copied.map_err(|error| os("copying the window", error))?;
                    read_bits(memory_dc, bitmap, width, height)
                        .ok_or_else(|| Error::Os("can't read the screenshot's pixels".into()))
                },
            }
        })();
        if !bitmap.is_invalid() {
            let _ = DeleteObject(bitmap.into());
        }
        if !memory_dc.is_invalid() {
            let _ = DeleteDC(memory_dc);
        }
        ReleaseDC(Some(hwnd), window_dc);
        result.map(|rgba| Image { width: width as u32, height: height as u32, rgba })
    }
}

pub fn info(window: WindowId) -> Option<Info> {
    let hwnd = of(window);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut text = [0u16; 512];
    let length = unsafe { InternalGetWindowText(hwnd, &mut text) };
    let title = String::from_utf16_lossy(&text[..length.max(0) as usize]);
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    Some(Info { title, client: client_rect(hwnd).unwrap_or_default(), visible })
}

// The window icon: `attach_icons` swaps a window's `WM_SETICON` icons to the
// theme's, and `set_icon_theme` switches every attached window. The subclass
// reloads the icons at the right pixel size on `WM_DPICHANGED` and frees them
// on `WM_NCDESTROY`; it runs on the thread that owns the window, which is the
// one GPUI (and so `set_icon_theme`) runs on.

const BASE_DPI: u32 = 96;
/// `CreateIconFromResourceEx` format version for Win32 icons.
const ICON_FORMAT_VERSION: u32 = 0x0003_0000;
/// Upper bound on images per .ico.
const MAX_ICO_ENTRIES: usize = 16;

thread_local! {
    /// Whether the theme is light, i.e. which icon windows should show.
    static LIGHT: Cell<bool> = const { Cell::new(false) };
    /// Every window with the icon subclass installed, until its `WM_NCDESTROY`.
    static ICON_WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// The icons installed on one window. Lives behind the subclass's ref-data
/// pointer until `WM_NCDESTROY`. Cells, because `WM_SETICON` re-enters the
/// subclass proc while it is being used.
struct WindowIcons {
    icons: &'static Icons,
    light: Cell<bool>,
    dpi: Cell<u32>,
    big: Cell<HICON>,
    small: Cell<HICON>,
}

impl Drop for WindowIcons {
    fn drop(&mut self) {
        destroy(self.big.get());
        destroy(self.small.get());
    }
}

pub fn set_icon_theme(light: bool) -> Result<()> {
    LIGHT.set(light);
    // `refresh` only sends `WM_SETICON`, which never reaches `ICON_WINDOWS`.
    ICON_WINDOWS.with_borrow(|windows| {
        for &hwnd in windows {
            if let Some(icons) = icons_of(hwnd) {
                refresh(hwnd, icons);
            }
        }
    });
    Ok(())
}

pub fn attach_icons(handle: Handle, icons: &'static Icons, light: bool) -> Result<()> {
    LIGHT.set(light);
    let hwnd = hwnd(handle)?;
    if let Some(attached) = icons_of(hwnd) {
        refresh(hwnd, attached);
        return Ok(());
    }
    unsafe {
        let attached = Box::into_raw(Box::new(WindowIcons {
            icons,
            light: Cell::new(false),
            dpi: Cell::new(0),
            big: Cell::new(HICON(std::ptr::null_mut())),
            small: Cell::new(HICON(std::ptr::null_mut())),
        }));
        if !SetWindowSubclass(hwnd, Some(icon_proc), ICON_SUBCLASS, attached as usize).as_bool() {
            // The class icon (from the exe) stays in place.
            drop(Box::from_raw(attached));
            return Err(Error::Os("SetWindowSubclass failed".into()));
        }
        ICON_WINDOWS.with_borrow_mut(|windows| windows.push(hwnd));
        refresh(hwnd, &*attached);
    }
    Ok(())
}

/// The icons of a window with the subclass installed.
fn icons_of<'a>(hwnd: HWND) -> Option<&'a WindowIcons> {
    let mut data = 0usize;
    unsafe {
        GetWindowSubclass(hwnd, Some(icon_proc), ICON_SUBCLASS, Some(&raw mut data))
            .as_bool()
            .then(|| &*(data as *const WindowIcons))
    }
}

unsafe extern "system" fn icon_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, id: usize, data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_DPICHANGED => {
                // Let GPUI adopt the new DPI first, then size the icons for it.
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                refresh(hwnd, &*(data as *const WindowIcons));
                result
            },
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(icon_proc), id);
                ICON_WINDOWS.with_borrow_mut(|windows| windows.retain(|&window| window != hwnd));
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                drop(Box::from_raw(data as *mut WindowIcons));
                result
            },
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// Install the icons for the theme and the window's DPI, unless they are
/// already the ones installed.
fn refresh(hwnd: HWND, icons: &WindowIcons) {
    let light = LIGHT.get();
    let dpi = match unsafe { GetDpiForWindow(hwnd) } {
        0 => BASE_DPI,
        dpi => dpi,
    };
    if !icons.big.get().is_invalid() && icons.light.get() == light && icons.dpi.get() == dpi {
        return;
    }
    let ico = if light { icons.icons.light } else { icons.icons.dark };
    let (big, small) = match (load_icon(ico, scaled(32, dpi)), load_icon(ico, scaled(16, dpi))) {
        (Some(big), Some(small)) => (big, small),
        (big, small) => {
            log::warn!("window icon: could not load the .ico");
            if let Some(icon) = big.or(small) {
                destroy(icon);
            }
            return;
        },
    };
    unsafe {
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
    }
    // The window now holds the new icons; the old ones are ours to free.
    destroy(icons.big.replace(big));
    destroy(icons.small.replace(small));
    icons.light.set(light);
    icons.dpi.set(dpi);
}

fn scaled(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + BASE_DPI as i32 / 2) / BASE_DPI as i32
}

/// Resource-format icon directory (`GRPICONDIR`), WORD-aligned as resources are.
#[repr(C, align(4))]
struct GroupIconDir([u8; 6 + 14 * MAX_ICO_ENTRIES]);

/// Pick the best image in an .ico file for `size` px and create an icon from it.
///
/// `LookupIconIdFromDirectoryEx` reads the resource layout (`GRPICONDIR`,
/// 14-byte entries ending in an id), not the .ico file layout (16-byte
/// entries ending in a file offset), so the directory is rewritten into a
/// stack buffer with ids `1..=n` and the chosen id is mapped back to the
/// image's bytes.
fn load_icon(ico: &[u8], size: i32) -> Option<HICON> {
    let header = ico.get(..6)?;
    let count = usize::from(u16::from_le_bytes([header[4], header[5]]));
    if count == 0 || count > MAX_ICO_ENTRIES {
        return None;
    }
    let entries = ico.get(6..6 + 16 * count)?;
    let mut dir = GroupIconDir([0; 6 + 14 * MAX_ICO_ENTRIES]);
    dir.0[..6].copy_from_slice(header);
    for (i, entry) in entries.as_chunks::<16>().0.iter().enumerate() {
        let out = &mut dir.0[6 + 14 * i..6 + 14 * (i + 1)];
        // Width, height, colours, reserved, planes, bit count, byte size.
        out[..12].copy_from_slice(&entry[..12]);
        out[12..].copy_from_slice(&(i as u16 + 1).to_le_bytes());
    }
    let id = unsafe { LookupIconIdFromDirectoryEx(dir.0.as_ptr(), true, size, size, LR_DEFAULTCOLOR) };
    let index = usize::try_from(id).ok()?.checked_sub(1)?;
    let entry = entries.get(16 * index..16 * (index + 1))?;
    let len = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
    let offset = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
    let image = ico.get(offset..offset.checked_add(len)?)?;
    unsafe { CreateIconFromResourceEx(image, true, ICON_FORMAT_VERSION, size, size, LR_DEFAULTCOLOR) }.ok()
}

fn destroy(icon: HICON) {
    if !icon.is_invalid() {
        let _ = unsafe { DestroyIcon(icon) };
    }
}
