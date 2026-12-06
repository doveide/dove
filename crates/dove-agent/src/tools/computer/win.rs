//! The `computer` ops on Windows: Win32 for windows, capture and input, UI
//! Automation (in the MTA, kept alive for the process) for elements.
//!
//! Every op runs per-monitor DPI aware, so window bounds, cursor positions
//! and captures are all physical screen pixels.

use std::{
    collections::{HashMap, VecDeque},
    io::BufWriter,
    path::PathBuf,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use dove_agent_model::ImageSource;
use dove_llm::Json;
use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC,
                DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, HBITMAP,
                HDC, HMONITOR, MONITORINFO, ROP_CODE, ReleaseDC, SRCCOPY, SelectObject,
            },
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize},
            DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Threading::{
                AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::*,
            HiDpi::{DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
                KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
                MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
                MOUSEEVENTF_VIRTUALDESK,
                MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY,
                VkKeyScanW,
            },
            WindowsAndMessaging::{
                EnumWindows, GA_ROOT, GW_OWNER, GWL_STYLE, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow,
                GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
                IsIconic, IsWindow, IsWindowVisible, PW_RENDERFULLCONTENT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON,
                SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE, SetCursorPos,
                SetForegroundWindow, ShowWindow, SwitchToThisWindow, WS_CAPTION,
            },
        },
    },
    core::{BOOL, Interface, PWSTR},
};

use super::{
    Node, Rect, TreeLimits, View, WindowInfo,
    dialog::{self, Contents, Control, Part, Picture, TopWindow},
    downscale_rgb,
    driving::{self, DriveGuard, Driving, HeadsUp, Target},
    find_by_name, fit_scale, format_windows, hotkey,
    keys::{self, Chord, Key},
    match_window, plan_arg, render_tree, role_name, step_of,
};
use crate::tools::{ToolCx, ToolOutput, image_output, util};

type Result<T, E = String> = std::result::Result<T, E>;

/// Longest `text` typed or put on the clipboard in one call.
const MAX_TYPED: usize = 10_000;
const MAX_CLIPBOARD: usize = 1 << 20;
/// UTF-16 units typed between checks that the window still has the focus.
const TYPE_CHUNK: usize = 16;

pub(super) fn run(args: &Json, cx: &ToolCx, cleared: &Mutex<Option<isize>>) -> ToolOutput {
    let _dpi = DpiScope::enter();
    let _com = ComScope::enter();
    let op = util::str_arg(args, "op").unwrap_or_default();
    const ACTS: [&str; 7] = ["focus", "click", "move", "drag", "scroll", "type", "key"];
    const CLIPBOARD: [&str; 2] = ["clipboard_get", "clipboard_set"];
    let result = match op {
        "windows" => Ok(list(args)),
        "screenshot" => screenshot(args, cx),
        "tree" => tree(args),
        "" => Err("`op` is required.".to_owned()),
        _ => match (ACTS.iter().find(|act| **act == op), CLIPBOARD.iter().find(|clip| **clip == op)) {
            (Some(act), _) => self::act(act, args, cx, cleared),
            (_, Some(clip)) => clipboard(clip, args, cx),
            _ => Err(format!("Unknown op `{op}`.")),
        },
    };
    result.unwrap_or_else(util::err)
}

/// A DPI awareness on this thread for the op: per-monitor, so that sizes
/// are the screen's pixels.
struct DpiScope(DPI_AWARENESS_CONTEXT);

impl DpiScope {
    fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }

    /// The awareness of window `h` itself: sizes as its program counts
    /// them.
    fn of(h: HWND) -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::GetWindowDpiAwarenessContext(h)) })
    }
}

impl Drop for DpiScope {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

/// This thread in the MTA for the op.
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

// ---- windows and monitors ----

fn hwnd(id: isize) -> HWND {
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
        let _ = windows::Win32::Foundation::CloseHandle(process);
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
fn frame(h: HWND) -> Rect {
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

/// Window `id`'s visible frame while it is shown and not minimized: what
/// the IDE outlines while it drives the window.
pub(super) fn live_frame(id: isize) -> Option<Rect> {
    let _dpi = DpiScope::enter();
    let h = hwnd(id);
    unsafe {
        if !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
    }
    Some(frame(h)).filter(|frame| !frame.is_empty())
}

/// Largest icon side read for the heads-up.
const ICON_MAX: i32 = 64;

/// Window `h`'s icon as a PNG: the one it shows, else its class's.
fn icon_png(h: HWND) -> Option<Vec<u8>> {
    use windows::Win32::{
        Foundation::WPARAM,
        Graphics::Gdi::{BITMAP, GetObjectW, HGDIOBJ},
        UI::WindowsAndMessaging::{
            GCLP_HICON, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG, ICON_SMALL2, ICONINFO, SMTO_ABORTIFHUNG,
            SMTO_BLOCK, SendMessageTimeoutW, WM_GETICON,
        },
    };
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
        let measured = !color.is_invalid()
            && GetObjectW(HGDIOBJ(color.0), size_of::<BITMAP>() as i32, Some((&raw mut size).cast())) != 0;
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
        let pixels = pixels?;
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, w as u32, ht as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().ok()?.write_image_data(&pixels).ok()?;
        Some(png)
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

/// The top-level windows, front to back.
fn windows() -> Vec<WindowInfo> {
    let handles = top_level();
    let foreground = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    let me = unsafe { GetCurrentProcessId() };
    let mut names: HashMap<u32, String> = HashMap::new();
    handles
        .into_iter()
        .map(|h| {
            let pid = pid_of(h);
            let process = names.entry(pid).or_insert_with(|| process_name(pid)).clone();
            let stem = process.rsplit_once('.').map_or(process.as_str(), |(stem, _)| stem);
            WindowInfo {
                id: h.0 as isize,
                title: title(h),
                dove: pid == me || stem.eq_ignore_ascii_case("dove"),
                process,
                pid,
                bounds: frame(h),
                visible: unsafe { IsWindowVisible(h) }.as_bool() && !cloaked(h),
                minimized: unsafe { IsIconic(h) }.as_bool(),
                foreground: h == foreground,
            }
        })
        .collect()
}

/// The monitors, the primary first.
fn monitors() -> Vec<(Rect, bool)> {
    unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<(Rect, bool)>) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
            list.push((rect(info.rcMonitor), info.dwFlags & 1 != 0));
        }
        BOOL(1)
    }
    let mut list: Vec<(Rect, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM((&raw mut list) as isize));
    }
    list.sort_by_key(|(r, primary)| (!primary, r.x, r.y));
    list
}

fn list(args: &Json) -> ToolOutput {
    let all = util::bool_arg(args, "all").unwrap_or(false);
    util::ok(format_windows(&windows(), &monitors(), all))
}

/// The window `window` names.
fn target(args: &Json) -> Result<WindowInfo> {
    let query = args.get("window").ok_or("Name the `window`: its id from op `windows`, or text of its title.")?;
    let windows = windows();
    let window = match_window(query, &windows)?.clone();
    if !unsafe { IsWindow(Some(hwnd(window.id))) }.as_bool() {
        return Err(format!("Window {} is gone.", window.id));
    }
    Ok(window)
}

fn describe(window: &WindowInfo) -> String {
    format!("window {} \"{}\"", window.id, window.title)
}

/// How the window's screenshot maps to the screen.
fn view(window: &WindowInfo) -> View {
    View {
        origin: (window.bounds.x, window.bounds.y),
        scale: fit_scale(window.bounds.w.max(1) as u32, window.bounds.h.max(1) as u32),
    }
}

/// `at` is the window, or a popup of it (a menu, a dropdown, a window it
/// owns): what a click on the window's UI can open.
fn belongs(at: HWND, window: &WindowInfo) -> bool {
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
            },
            _ => break,
        }
    }
    let style = unsafe { GetWindowLongW(root, GWL_STYLE) } as u32;
    pid_of(root) == window.pid && (class(root) == "#32768" || style & WS_CAPTION.0 != WS_CAPTION.0)
}

fn foreground_is(window: &WindowInfo) -> Result<()> {
    let foreground = unsafe { GetForegroundWindow() };
    if belongs(foreground, window) {
        return Ok(());
    }
    let root = unsafe { GetAncestor(foreground, GA_ROOT) };
    Err(format!("The focus is on \"{}\", not {}", title(root), describe(window)))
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

/// Bring `window` to the front with the keyboard focus.
fn focus_window(window: &WindowInfo) -> Result<()> {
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
            format!(
                "Windows didn't let me bring {} to the front (the user may be working in another window). {error}. \
                 Name an `element` to click into it first, or ask the user to bring it forward.",
                describe(window)
            )
        })
    }
}

/// Focus `window` for typing into `element`: as [`focus_window`], else by
/// clicking into the element, which activates its window, when the
/// element is on screen and nothing covers it.
fn focus_for_typing(uia: &Uia, window: &WindowInfo, element: Option<&str>, role: Option<&str>) -> Result<()> {
    let refused = match focus_window(window) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    let Some(spec) = element else { return Err(refused) };
    let spot = spot(uia, window, Some(spec), role, None)?;
    let hit = unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(POINT { x: spot.screen.0, y: spot.screen.1 }) };
    if !belongs(hit, window) {
        return Err(refused);
    }
    let (down, up) = button_flags("left")?;
    cursor_to(spot.screen)?;
    send(&[mouse(0, 0, down), mouse(0, 0, up)])?;
    if wait_for(Duration::from_millis(500), || foreground_is(window).is_ok()) { Ok(()) } else { Err(refused) }
}

// ---- capture ----

/// `bitmap` (`width`×`height`, selected into no DC) as top-down RGBA,
/// opaque.
unsafe fn bits(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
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
    if rows != height {
        return None;
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    Some(pixels)
}

/// The pixels of `area` (screen pixels) of window `h`, whose window rect
/// is `outer`, as the window prints itself: also where it is covered or
/// off-screen. `None` when it doesn't print.
fn print(h: HWND, outer: Rect, area: Rect) -> Option<(u32, u32, Vec<u8>)> {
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
    (w > 0 && h > 0 && !cropped.as_chunks::<4>().0.iter().all(|p| p[..3] == [0, 0, 0])).then_some((w as u32, h as u32, cropped))
}

/// The pixels of `area` (screen pixels) as RGBA: printed from `window`
/// (whose window rect is `outer`) when given, else copied from the screen.
fn capture(window: Option<(HWND, Rect)>, area: Rect) -> Result<(u32, u32, Vec<u8>)> {
    if area.is_empty() {
        return Err("Nothing to capture: the area is empty.".into());
    }
    if let Some((h, outer)) = window
        && let Some(printed) = print(h, outer, area)
    {
        return Ok(printed);
    }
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
        pixels.map(|pixels| (area.w as u32, area.h as u32, pixels)).ok_or_else(|| "Can't read the screen.".to_owned())
    }
}

static SHOTS: AtomicU32 = AtomicU32::new(0);

fn shot_path(cx: &ToolCx, label: &str) -> Result<PathBuf> {
    let dir = cx.agent_dir.join("screenshots");
    std::fs::create_dir_all(&dir).map_err(|error| format!("Can't create {}: {error}", dir.display()))?;
    let slug: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(5)
        .collect::<Vec<_>>()
        .join("-");
    let millis = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let n = SHOTS.fetch_add(1, Ordering::Relaxed);
    Ok(dir.join(format!("computer-{}-{millis}-{n}.png", if slug.is_empty() { "window" } else { &slug })))
}

fn save_png(path: &std::path::Path, w: u32, h: u32, rgb: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path).map_err(|error| format!("Can't create {}: {error}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(rgb))
        .map_err(|error| format!("Can't save the screenshot: {error}"))
}

fn screenshot(args: &Json, cx: &ToolCx) -> Result<ToolOutput> {
    let (pixels, label, summary) = if args.get("window").is_some_and(|w| !w.is_null()) {
        let window = target(args)?;
        if window.minimized {
            return Err(format!("{} is minimized; op `focus` restores it.", describe(&window)));
        }
        let h = hwnd(window.id);
        let mut outer = RECT::default();
        unsafe { GetWindowRect(h, &raw mut outer) }.map_err(|error| format!("Can't measure the window: {error}"))?;
        let pixels = capture(Some((h, rect(outer))), window.bounds)?;
        let b = window.bounds;
        (pixels, window.title.clone(), format!("{} ({}, {}×{} px at {},{})", describe(&window), window.process, b.w, b.h, b.x, b.y))
    } else {
        let monitors = monitors();
        let n = args.get("monitor").and_then(Json::as_u64).unwrap_or(1).max(1) as usize;
        let (area, _) = *monitors.get(n - 1).ok_or_else(|| format!("No monitor {n}: there are {}.", monitors.len()))?;
        let pixels = capture(None, area)?;
        (pixels, format!("monitor {n}"), format!("monitor {n} ({}×{} px at {},{})", area.w, area.h, area.x, area.y))
    };
    let (w, h, rgba) = pixels;
    let scale = fit_scale(w, h);
    let (dw, dh, rgb) = downscale_rgb(w, h, &rgba, scale);
    let path = shot_path(cx, &label)?;
    save_png(&path, dw, dh, &rgb)?;
    let mut output = image_output(&path, Some(format!("Screenshot of {label}")), ImageSource::Screenshot);
    if output.is_error {
        return Ok(output);
    }
    let coordinates = if args.get("window").is_some_and(|w| !w.is_null()) {
        "x,y of point ops are pixels of this image."
    } else {
        "Point ops take x,y in a window's own screenshot."
    };
    output.content.insert(
        0,
        util::text(format!("Screenshot of {summary}: image {dw}×{dh}, scale {scale:.3}. {coordinates}")),
    );
    Ok(output)
}

// ---- UI Automation ----

struct Uia {
    automation: IUIAutomation,
    elements: Mutex<Elements>,
}

// UI Automation's client objects are free-threaded: the MTA is kept alive
// (`CoIncrementMTAUsage`) and every op runs in it.
unsafe impl Send for Uia {}
unsafe impl Sync for Uia {}

#[derive(Default)]
struct Elements {
    next: u32,
    by_id: HashMap<u32, (isize, IUIAutomationElement)>,
    order: VecDeque<u32>,
}

/// Element ids handed out at most, oldest forgotten first.
const MAX_ELEMENTS: usize = 5000;

/// Started by the first op, whose thread is in the MTA ([`ComScope`]).
static UIA: LazyLock<Result<Uia, String>> = LazyLock::new(|| unsafe {
    CoIncrementMTAUsage().map_err(|error| format!("Can't start COM: {error}"))?;
    let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
        .map_err(|error| format!("Can't start UI Automation: {error}"))?;
    // A hung app answers with a timeout instead of holding the op.
    if let Ok(second) = automation.cast::<IUIAutomation2>() {
        let _ = second.SetConnectionTimeout(5000);
        let _ = second.SetTransactionTimeout(5000);
    }
    Ok(Uia { automation, elements: Mutex::default() })
});

fn uia() -> Result<&'static Uia> {
    UIA.as_ref().map_err(Clone::clone)
}

impl Uia {
    fn register(&self, window: isize, element: &IUIAutomationElement) -> u32 {
        let mut elements = self.elements.lock().unwrap_or_else(PoisonError::into_inner);
        elements.next += 1;
        let id = elements.next;
        elements.by_id.insert(id, (window, element.clone()));
        elements.order.push_back(id);
        while elements.order.len() > MAX_ELEMENTS {
            if let Some(old) = elements.order.pop_front() {
                elements.by_id.remove(&old);
            }
        }
        id
    }

    fn lookup(&self, id: u32) -> Option<(isize, IUIAutomationElement)> {
        self.elements.lock().unwrap_or_else(PoisonError::into_inner).by_id.get(&id).cloned()
    }
}

fn uia_error(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |error| format!("UI Automation couldn't {what}: {}", error.message())
}

/// The cached subtree of `root` (control view) with what `tree` shows.
fn read_tree(uia: &Uia, root: &IUIAutomationElement) -> Result<Node<IUIAutomationElement>> {
    unsafe {
        let request = uia.automation.CreateCacheRequest().map_err(uia_error("read the tree"))?;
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
        let filter = uia.automation.ControlViewCondition().map_err(uia_error("read the tree"))?;
        request.SetTreeFilter(&filter).map_err(uia_error("read the tree"))?;
        let cached = root.BuildUpdatedCache(&request).map_err(uia_error("read the window's elements"))?;
        let mut budget = 20_000usize;
        let mut texts = 10usize;
        Ok(node(&cached, &mut budget, &mut texts))
    }
}

fn node(element: &IUIAutomationElement, budget: &mut usize, texts: &mut usize) -> Node<IUIAutomationElement> {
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
            element: element.clone(),
        }
    }
}

/// An element `spec` names in `window`: an id from `tree` (`e12`), or a name.
fn element_in(uia: &Uia, window: &WindowInfo, spec: &str, role: Option<&str>) -> Result<(IUIAutomationElement, String)> {
    let spec = spec.trim();
    if let Some(id) = spec.strip_prefix(['e', 'E']).and_then(|n| n.parse::<u32>().ok()) {
        let (owner, element) = uia.lookup(id).ok_or_else(|| format!("No element e{id}; read op `tree` again."))?;
        if owner != window.id {
            return Err(format!("Element e{id} is in window {owner}, not in {}; nothing was done.", describe(window)));
        }
        let label = unsafe {
            element.CurrentBoundingRectangle().map_err(|_| format!("Element e{id} is gone; read op `tree` again."))?;
            let role = role_name(element.CurrentControlType().map(|t| t.0).unwrap_or_default());
            let name = element.CurrentName().map(|n| n.to_string()).unwrap_or_default();
            format!("{role} \"{name}\" (e{id})")
        };
        return Ok((element, label));
    }
    let root = unsafe { uia.automation.ElementFromHandle(hwnd(window.id)) }.map_err(uia_error("reach the window"))?;
    let tree = read_tree(uia, &root)?;
    let found = find_by_name(&tree, spec, role)?;
    let id = uia.register(window.id, &found.element);
    Ok((found.element.clone(), format!("{} \"{}\" (e{id})", found.role, found.name)))
}

fn refuse_password(element: &IUIAutomationElement) -> Result<()> {
    if unsafe { element.CurrentIsPassword() }.is_ok_and(|b| b.as_bool()) {
        return Err("That is a password field; I don't act on password fields. Ask the user to fill it.".into());
    }
    Ok(())
}

fn refuse_focused_password(uia: &Uia) -> Result<()> {
    match unsafe { uia.automation.GetFocusedElement() } {
        Ok(focused) => refuse_password(&focused),
        Err(_) => Ok(()),
    }
}

fn tree(args: &Json) -> Result<ToolOutput> {
    let window = target(args)?;
    let uia = uia()?;
    let scoped = util::str_arg(args, "element").filter(|spec| !spec.trim().is_empty());
    let root = match scoped {
        Some(spec) => element_in(uia, &window, spec, util::str_arg(args, "role"))?.0,
        None => unsafe { uia.automation.ElementFromHandle(hwnd(window.id)) }.map_err(uia_error("reach the window"))?,
    };
    let node = read_tree(uia, &root)?;
    let view = view(&window);
    let depth = args.get("depth").and_then(Json::as_u64).map_or(30, |d| d.clamp(1, 100) as usize);
    let limits = TreeLimits { depth, lines: 400, value_chars: if scoped.is_some() { 4000 } else { 200 } };
    let body = render_tree(&node, view, &limits, &mut |element| uia.register(window.id, element));
    Ok(util::ok(format!(
        "UI Automation tree of {} (bounds in its screenshot's pixels, scale {:.3}):\n{body}",
        describe(&window),
        view.scale
    )))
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

fn vk_flags(vk: u16, up: bool) -> KEYBD_EVENT_FLAGS {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if keys::is_extended(vk) {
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
        Err("Windows blocked the input (the window may run as administrator, or the desktop is locked).".into())
    }
}

/// Down and up flags of `button`, for the buttons as the user has them.
fn button_flags(button: &str) -> Result<(MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS)> {
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let (left, right) = (
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    );
    match button {
        "left" => Ok(if swapped { right } else { left }),
        "right" => Ok(if swapped { left } else { right }),
        "middle" => Ok((MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP)),
        other => Err(format!("Unknown button `{other}`: left, right or middle.")),
    }
}

/// A point to act at: on an element, or at `x`,`y` of the screenshot.
struct Spot {
    screen: (i32, i32),
    image: (i64, i64),
    label: String,
}

fn spot(uia: &Uia, window: &WindowInfo, element: Option<&str>, role: Option<&str>, xy: Option<(f64, f64)>) -> Result<Spot> {
    let view = view(window);
    let to_image = |(x, y): (i32, i32)| {
        (((x - view.origin.0) as f64 * view.scale).round() as i64, ((y - view.origin.1) as f64 * view.scale).round() as i64)
    };
    if let Some(spec) = element {
        let (element, label) = element_in(uia, window, spec, role)?;
        refuse_password(&element)?;
        let bounds = unsafe { element.CurrentBoundingRectangle() }.map(rect).unwrap_or_default();
        if bounds.is_empty() {
            return Err(format!("{label} has no area on screen (collapsed or scrolled away)."));
        }
        // The middle, when the element itself is there (UI Automation's
        // clickable point of an edit box is often on its edge); else its
        // clickable point.
        let center = bounds.center();
        let at_center = unsafe {
            uia.automation
                .ElementFromPoint(POINT { x: center.0, y: center.1 })
                .and_then(|hit| uia.automation.CompareElements(&hit, &element))
        }
        .is_ok_and(|same| same.as_bool());
        let mut point = POINT::default();
        let clickable = !at_center && unsafe { element.GetClickablePoint(&raw mut point) }.is_ok_and(|b| b.as_bool());
        let screen = if clickable { (point.x, point.y) } else { center };
        return Ok(Spot { screen, image: to_image(screen), label });
    }
    let (x, y) = xy.ok_or("Give an `element` (from op `tree`) or `x` and `y` (pixels of the window's screenshot).")?;
    let screen = view.screen_point(x, y);
    let b = window.bounds;
    if screen.0 < b.x || screen.1 < b.y || screen.0 >= b.x + b.w || screen.1 >= b.y + b.h {
        let (w, h) = ((f64::from(b.w) * view.scale).round(), (f64::from(b.h) * view.scale).round());
        return Err(format!("{x},{y} is outside {} (its screenshot is {w}×{h}).", describe(window)));
    }
    Ok(Spot { screen, image: (x.round() as i64, y.round() as i64), label: format!("{x},{y}") })
}

fn xy(args: &Json) -> Option<(f64, f64)> {
    Some((util::num_arg(args, "x")?, util::num_arg(args, "y")?))
}

/// What is at `point`, when it is `window` (or its popup); brings the window
/// to the front once when something else covers the point.
fn on_window(uia: &Uia, window: &WindowInfo, point: (i32, i32)) -> Result<()> {
    let at = |p: (i32, i32)| unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(POINT { x: p.0, y: p.1 }) };
    if !belongs(at(point), window) {
        let _ = focus_window(window);
        let hit = at(point);
        if !belongs(hit, window) {
            if hit.0.is_null() {
                return Err(format!(
                    "That point of {} is off-screen; move the window on screen or act on an element with a pattern.",
                    describe(window)
                ));
            }
            let root = unsafe { GetAncestor(hit, GA_ROOT) };
            return Err(format!(
                "That point is covered by \"{}\" ({}), not {}; nothing was done.",
                title(root),
                process_name(pid_of(root)),
                describe(window)
            ));
        }
    }
    if let Ok(element) = unsafe { uia.automation.ElementFromPoint(POINT { x: point.0, y: point.1 }) } {
        refuse_password(&element)?;
    }
    Ok(())
}

fn cursor_to(point: (i32, i32)) -> Result<()> {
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
        return Err(format!(
            "Windows didn't let me move the pointer: \"{front}\" is in front and may run as administrator, which blocks \
             input from other apps. Nothing was clicked; ask the user to switch away from it."
        ));
    }
    Ok(())
}

fn under(uia: &Uia, point: (i32, i32)) -> String {
    unsafe {
        match uia.automation.ElementFromPoint(POINT { x: point.0, y: point.1 }) {
            Ok(element) => {
                let role = role_name(element.CurrentControlType().map(|t| t.0).unwrap_or_default());
                let name = element.CurrentName().map(|n| n.to_string()).unwrap_or_default();
                if name.is_empty() { format!(" on {role}") } else { format!(" on {role} \"{name}\"") }
            },
            Err(_) => String::new(),
        }
    }
}

/// Click `element` through its pattern (no pointer): invoke, toggle,
/// select, expand. `None` when it has none of them.
fn press(element: &IUIAutomationElement) -> Option<&'static str> {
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

/// Whether `computer.headsUp` in `config.json` is on (the default).
fn heads_up_on(cx: &ToolCx) -> bool {
    crate::runtime::Settings::load(cx.agent_dir).0.computer_heads_up
}

/// Before this agent first acts on `window` (or on another one than it
/// was last let use): the heads-up, and the user's answer.
fn ask_first(window: &WindowInfo, op: &str, args: &Json, cx: &ToolCx, cleared: &Mutex<Option<isize>>) -> Result<()> {
    if *cleared.lock().unwrap_or_else(PoisonError::into_inner) == Some(window.id) || !heads_up_on(cx) {
        return Ok(());
    }
    let request = HeadsUp {
        id: 0,
        item_id: cx.item_id.to_owned(),
        agent: cx.agent.map(str::to_owned),
        window: window.title.clone(),
        target: Target { id: window.id, process: window.process.clone(), bounds: window.bounds },
        icon: icon_png(hwnd(window.id)).map(Into::into),
        step: step_of(op, args),
        plan: plan_arg(args),
    };
    driving::heads_up(request, cx.abort)?;
    *cleared.lock().unwrap_or_else(PoisonError::into_inner) = Some(window.id);
    Ok(())
}

fn act(op: &'static str, args: &Json, cx: &ToolCx, cleared: &Mutex<Option<isize>>) -> Result<ToolOutput> {
    let window = target(args)?;
    ask_first(&window, op, args, cx, cleared)?;
    let guard = DriveGuard::new(
        Driving {
            item_id: cx.item_id.to_owned(),
            agent: cx.agent.map(str::to_owned),
            op,
            window: window.title.clone(),
            target: Some(Target { id: window.id, process: window.process.clone(), bounds: window.bounds }),
            step: step_of(op, args),
            plan: plan_arg(args),
            pointer: None,
        },
        cx.abort,
    );
    guard.check()?;
    let uia = uia()?;
    let element = util::str_arg(args, "element").filter(|spec| !spec.trim().is_empty());
    let role = util::str_arg(args, "role");
    let name = describe(&window);
    let done = match op {
        "focus" => {
            focus_for_typing(uia, &window, element, role)?;
            match element {
                Some(spec) => {
                    let (element, label) = element_in(uia, &window, spec, role)?;
                    refuse_password(&element)?;
                    unsafe { element.SetFocus() }.map_err(uia_error("focus the element"))?;
                    format!("Focused {label} in {name}.")
                },
                None => format!("Focused {name}."),
            }
        },
        "click" => {
            let button = util::str_arg(args, "button").unwrap_or("left");
            let count = args.get("count").and_then(Json::as_u64).unwrap_or(1).clamp(1, 3) as usize;
            if let (Some(spec), "left", 1) = (element, button, count) {
                let (found, label) = element_in(uia, &window, spec, role)?;
                refuse_password(&found)?;
                // Pressed through its pattern, no pointer: shown where it is.
                let bounds = unsafe { found.CurrentBoundingRectangle() }.map(rect).unwrap_or_default();
                if let Some(how) = press(&found) {
                    if !bounds.is_empty() {
                        guard.point(bounds.center(), true);
                    }
                    return Ok(util::ok(format!("{how} {label} in {name}.")));
                }
            }
            let (down, up) = button_flags(button)?;
            let spot = spot(uia, &window, element, role, xy(args))?;
            on_window(uia, &window, spot.screen)?;
            guard.check()?;
            guard.point(spot.screen, false);
            cursor_to(spot.screen)?;
            let target = under(uia, spot.screen);
            for ix in 0..count {
                if ix > 0 {
                    thread::sleep(Duration::from_millis(40));
                }
                send(&[mouse(0, 0, down), mouse(0, 0, up)])?;
                guard.point(spot.screen, true);
            }
            let what = match count {
                2 => "Double-clicked",
                3 => "Triple-clicked",
                _ if button == "right" => "Right-clicked",
                _ if button == "middle" => "Middle-clicked",
                _ => "Clicked",
            };
            format!("{what} {} at {},{}{target} in {name}.", spot.label, spot.image.0, spot.image.1)
        },
        "move" => {
            let spot = spot(uia, &window, element, role, xy(args))?;
            on_window(uia, &window, spot.screen)?;
            guard.point(spot.screen, false);
            cursor_to(spot.screen)?;
            format!("Moved the pointer to {},{}{} in {name}.", spot.image.0, spot.image.1, under(uia, spot.screen))
        },
        "drag" => {
            let from = spot(uia, &window, element, role, xy(args))?;
            let to = match args.get("to") {
                Some(Json::String(spec)) => spot(uia, &window, Some(spec), None, None)?,
                Some(Json::Array(point)) if point.len() == 2 => {
                    let n = |v: &Json| v.as_f64().ok_or("`to` is [x, y] numbers.");
                    spot(uia, &window, None, None, Some((n(&point[0])?, n(&point[1])?)))?
                },
                _ => return Err("drag needs `to`: an element id/name, or [x, y].".into()),
            };
            on_window(uia, &window, from.screen)?;
            on_window(uia, &window, to.screen)?;
            let (down, up) = button_flags(util::str_arg(args, "button").unwrap_or("left"))?;
            guard.point(from.screen, false);
            cursor_to(from.screen)?;
            send(&[mouse(0, 0, down)])?;
            let steps = 12;
            let moved = (1..=steps).try_for_each(|step| {
                guard.check()?;
                thread::sleep(Duration::from_millis(15));
                let at = (
                    from.screen.0 + (to.screen.0 - from.screen.0) * step / steps,
                    from.screen.1 + (to.screen.1 - from.screen.1) * step / steps,
                );
                guard.point(at, false);
                cursor_to(at)
            });
            // Release whatever happened, so no button stays held.
            send(&[mouse(0, 0, up)])?;
            moved?;
            format!("Dragged from {} to {} in {name}.", from.label, to.label)
        },
        "scroll" => {
            let dy = args.get("dy").and_then(Json::as_i64).unwrap_or(0).clamp(-50, 50) as i32;
            let dx = args.get("dx").and_then(Json::as_i64).unwrap_or(0).clamp(-50, 50) as i32;
            if dx == 0 && dy == 0 {
                return Err("scroll needs `dy` (notches, positive down) or `dx` (positive right).".into());
            }
            let spot = match (element, xy(args)) {
                (None, None) => {
                    let center = window.bounds.center();
                    let view = view(&window);
                    let image = view.image_rect(Rect { x: center.0, y: center.1, w: 0, h: 0 });
                    Spot { screen: center, image: (image.0, image.1), label: "the middle".into() }
                },
                (element, xy) => spot(uia, &window, element, role, xy)?,
            };
            on_window(uia, &window, spot.screen)?;
            guard.point(spot.screen, false);
            cursor_to(spot.screen)?;
            for _ in 0..dy.unsigned_abs() {
                guard.check()?;
                send(&[wheel(if dy > 0 { -120 } else { 120 }, MOUSEEVENTF_WHEEL)])?;
                thread::sleep(Duration::from_millis(15));
            }
            for _ in 0..dx.unsigned_abs() {
                guard.check()?;
                send(&[wheel(if dx > 0 { 120 } else { -120 }, MOUSEEVENTF_HWHEEL)])?;
                thread::sleep(Duration::from_millis(15));
            }
            format!("Scrolled dy {dy}, dx {dx} at {}{} in {name}.", spot.label, under(uia, spot.screen))
        },
        "type" => {
            let text = util::str_arg(args, "text").filter(|text| !text.is_empty()).ok_or("type needs `text`.")?;
            if text.chars().count() > MAX_TYPED {
                return Err(format!("Type at most {MAX_TYPED} characters per call; put long text in a file instead."));
            }
            focus_for_typing(uia, &window, element, role)?;
            let into = match element {
                Some(spec) => {
                    let (element, label) = element_in(uia, &window, spec, role)?;
                    refuse_password(&element)?;
                    unsafe { element.SetFocus() }.map_err(uia_error("focus the element"))?;
                    format!(" into {label}")
                },
                None => String::new(),
            };
            refuse_focused_password(uia)?;
            let typed = type_text(&guard, &window, text)?;
            format!("Typed {typed} characters{into} in {name}.")
        },
        "key" => {
            let chords = keys::parse(util::str_arg(args, "keys").unwrap_or_default())?;
            focus_for_typing(uia, &window, element, role)?;
            if let Some(spec) = element {
                let (element, _) = element_in(uia, &window, spec, role)?;
                refuse_password(&element)?;
                unsafe { element.SetFocus() }.map_err(uia_error("focus the element"))?;
            }
            refuse_focused_password(uia)?;
            // The agent's own Esc reaches its window, not the Esc that stops it.
            let esc = chords.iter().any(|chord| chord.key == Key::Vk(0x1B) && chord.mods.is_empty());
            let pressed = if esc {
                hotkey::suspended(|| press_chords(&guard, &window, &chords))?
            } else {
                press_chords(&guard, &window, &chords)?
            };
            format!("Pressed {pressed} in {name}.")
        },
        _ => unreachable!("act ops"),
    };
    Ok(util::ok(done))
}

/// Type `text` into the focused control, in chunks, each after checking the
/// window still has the focus and Stop wasn't pressed.
fn type_text(guard: &DriveGuard, window: &WindowInfo, text: &str) -> Result<usize> {
    let mut inputs = Vec::new();
    let mut units = 0usize;
    let mut typed = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() == Some(&'\n') => continue,
            '\n' | '\r' => {
                inputs.push(key_input(keys::VK_RETURN, 0, vk_flags(keys::VK_RETURN, false)));
                inputs.push(key_input(keys::VK_RETURN, 0, vk_flags(keys::VK_RETURN, true)));
                units += 1;
            },
            '\t' => {
                inputs.push(key_input(keys::VK_TAB, 0, vk_flags(keys::VK_TAB, false)));
                inputs.push(key_input(keys::VK_TAB, 0, vk_flags(keys::VK_TAB, true)));
                units += 1;
            },
            c => {
                let mut buffer = [0u16; 2];
                for unit in c.encode_utf16(&mut buffer) {
                    inputs.push(key_input(0, *unit, KEYEVENTF_UNICODE));
                    inputs.push(key_input(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                    units += 1;
                }
            },
        }
        typed += 1;
        if units >= TYPE_CHUNK || chars.peek().is_none() {
            guard.check().map_err(|error| format!("{error} ({} of {} characters typed)", typed - 1, text.chars().count()))?;
            foreground_is(window).map_err(|error| format!("{error}; stopped after typing {} characters.", typed - 1))?;
            send(&inputs)?;
            inputs.clear();
            units = 0;
            thread::sleep(Duration::from_millis(8));
        }
    }
    Ok(typed)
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
    for (bit, vk) in [(1, keys::VK_SHIFT), (2, keys::VK_CONTROL), (4, keys::VK_MENU)] {
        if shift & bit != 0 {
            mods.push(vk);
        }
    }
    Some((vk, mods))
}

fn press_chords(guard: &DriveGuard, window: &WindowInfo, chords: &[Chord]) -> Result<String> {
    let mut done = Vec::new();
    let total: u32 = chords.iter().map(|chord| chord.repeat).sum();
    let mut pressed = 0u32;
    for chord in chords {
        let (vk, mut mods) = match chord.key {
            Key::Vk(vk) => (vk, Vec::new()),
            Key::Char(c) => char_key(c).ok_or_else(|| format!("`{c}` has no key on this keyboard layout; use op `type`."))?,
        };
        for held in &chord.mods {
            if !mods.contains(held) {
                mods.push(*held);
            }
        }
        for _ in 0..chord.repeat {
            guard.check().map_err(|error| format!("{error} ({pressed} of {total} keys pressed)"))?;
            foreground_is(window).map_err(|error| format!("{error}; stopped after {pressed} of {total} keys."))?;
            let mut inputs: Vec<INPUT> = mods.iter().map(|&m| key_input(m, 0, vk_flags(m, false))).collect();
            inputs.push(key_input(vk, 0, vk_flags(vk, false)));
            inputs.push(key_input(vk, 0, vk_flags(vk, true)));
            inputs.extend(mods.iter().rev().map(|&m| key_input(m, 0, vk_flags(m, true))));
            send(&inputs)?;
            pressed += 1;
            thread::sleep(Duration::from_millis(40));
        }
        done.push(describe_chord(chord));
    }
    Ok(done.join(" "))
}

fn describe_chord(chord: &Chord) -> String {
    let mut parts: Vec<String> = chord
        .mods
        .iter()
        .map(|m| match *m {
            keys::VK_CONTROL => "ctrl".to_owned(),
            keys::VK_SHIFT => "shift".to_owned(),
            _ => "alt".to_owned(),
        })
        .collect();
    parts.push(match chord.key {
        Key::Vk(vk @ 0x30..=0x5A) => (vk as u8 as char).to_ascii_lowercase().to_string(),
        Key::Vk(vk @ 0x70..=0x87) => format!("f{}", vk - 0x6F),
        Key::Vk(keys::VK_RETURN) => "enter".into(),
        Key::Vk(keys::VK_TAB) => "tab".into(),
        Key::Vk(0x1B) => "esc".into(),
        Key::Vk(vk) => format!("key 0x{vk:02X}"),
        Key::Char(c) => c.to_string(),
    });
    let chord_text = parts.join("+");
    if chord.repeat > 1 { format!("{chord_text}×{}", chord.repeat) } else { chord_text }
}

// ---- another program's dialogs ----

/// The top-level windows of the processes `pids` (ascending), front to
/// back. Costs a listing of the desktop's windows; nothing is asked of
/// the programs themselves.
pub(super) fn windows_of(pids: &[u32]) -> Vec<TopWindow> {
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{GWL_EXSTYLE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX},
    };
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
                modal: owner.is_some_and(|owner| !unsafe { IsWindowEnabled(owner) }.as_bool()),
            })
        })
        .collect()
}

/// Whether window `id` is still up.
pub(super) fn is_open(id: isize) -> bool {
    let h = hwnd(id);
    unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() }
}

/// Child controls read of one window at most.
const MAX_CONTROLS: usize = 300;
/// How long a control may take to say its text: a hung program doesn't
/// hold the wait that looks at it.
const CONTROL_MS: u32 = 200;

/// The visible child controls of window `h` a reader cares for, in the
/// window's own order, each with its text.
fn controls(h: HWND) -> Vec<Control> {
    use windows::Win32::{
        Foundation::WPARAM,
        UI::{
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::{EnumChildWindows, GetDlgCtrlID, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_GETTEXT},
        },
    };
    unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        list.push(h);
        BOOL((list.len() < MAX_CONTROLS) as i32)
    }
    /// What the control itself says (a text box holds no window text),
    /// else its window text.
    fn text(h: HWND) -> String {
        let mut buffer = vec![0u16; 4096];
        let mut len = 0usize;
        let answered = unsafe {
            SendMessageTimeoutW(
                h,
                WM_GETTEXT,
                WPARAM(buffer.len()),
                LPARAM(buffer.as_mut_ptr() as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                CONTROL_MS,
                Some(&raw mut len),
            )
        };
        if answered.0 != 0 && len > 0 {
            return String::from_utf16_lossy(&buffer[..len.min(buffer.len())]);
        }
        text_of(|buffer| unsafe { GetWindowTextW(h, buffer) })
    }
    let mut children: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(collect), LPARAM((&raw mut children) as isize));
    }
    children
        .into_iter()
        // Visible with every window above it: a wizard's other pages aren't.
        .filter(|child| unsafe { IsWindowVisible(*child) }.as_bool())
        .filter_map(|child| {
            let class = class(child);
            let style = unsafe { GetWindowLongW(child, GWL_STYLE) } as u32;
            let part = dialog::part(&class, style);
            let text = match part {
                Part::Button(_) | Part::Choice | Part::Text => text(child),
                Part::Progress => String::new(),
                Part::Secret | Part::Other => return None,
            };
            Some(Control {
                class,
                style,
                id: unsafe { GetDlgCtrlID(child) },
                text,
                enabled: unsafe { IsWindowEnabled(child) }.as_bool(),
            })
        })
        .collect()
}

/// The control id dialog box `h` names as its default button.
fn default_button(h: HWND) -> Option<i32> {
    use windows::Win32::{
        Foundation::WPARAM,
        UI::WindowsAndMessaging::{DC_HASDEFID, DM_GETDEFID, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW},
    };
    let mut answer = 0usize;
    let answered = unsafe {
        SendMessageTimeoutW(h, DM_GETDEFID, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, CONTROL_MS, Some(&raw mut answer))
    };
    (answered.0 != 0 && (answer >> 16) as u32 & 0xFFFF == DC_HASDEFID).then_some((answer & 0xFFFF) as i32)
}

/// What window `id` says and offers: from its child controls, and what
/// those don't say (a task dialog draws its text itself, a toolkit's
/// window everything) from its UI Automation tree.
pub(super) fn read_dialog(id: isize) -> Option<Contents> {
    let h = hwnd(id);
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return None;
    }
    // Only a dialog box answers `DM_GETDEFID`; to another window the
    // message number means something of its own.
    let default = if class(h) == "#32770" { default_button(h) } else { None };
    let contents = dialog::from_controls(&controls(h), default);
    if contents.complete() {
        return Some(contents);
    }
    let _com = ComScope::enter();
    let automated = uia().ok().and_then(|uia| {
        let root = unsafe { uia.automation.ElementFromHandle(h) }.ok()?;
        read_tree(uia, &root).ok()
    });
    Some(match automated {
        Some(tree) => contents.with(dialog::from_tree(&tree)),
        None => contents,
    })
}

/// Window `id` alone as it prints itself, as a PNG; `None` when it
/// doesn't print.
pub(super) fn picture(id: isize) -> Option<Picture> {
    let h = hwnd(id);
    let outer = |h| {
        let mut outer = RECT::default();
        unsafe { GetWindowRect(h, &raw mut outer) }.ok().map(|()| rect(outer)).filter(|outer| !outer.is_empty())
    };
    // On screen: the window, and the frame drawn of it (a border for
    // resizing isn't).
    let (screen, visible) = {
        let _dpi = DpiScope::enter();
        (outer(h)?, frame(h))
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
    let (w, ht, rgba) = print(h, own, area)?;
    let (width, height, rgb) = downscale_rgb(w, ht, &rgba, fit_scale(w, ht));
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut writer| writer.write_image_data(&rgb)).ok()?;
    Some(Picture { png: png.into(), width, height })
}

/// Whether process `pid` runs at a higher integrity level than this one:
/// as administrator, when dove doesn't. Windows then lets its windows be
/// listed and their text be read, but not printed or driven.
pub(super) fn outranks(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel},
        System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    /// The integrity level of `process`: 0x2000 medium, 0x3000 high.
    unsafe fn level(process: HANDLE) -> Option<u32> {
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(process, TOKEN_QUERY, &raw mut token) == 0 {
                return None;
            }
            // u64s, so that the label in it is aligned.
            let mut buffer = [0u64; 16];
            let mut len = 0u32;
            let read = GetTokenInformation(token, TokenIntegrityLevel, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &raw mut len);
            CloseHandle(token);
            if read == 0 {
                return None;
            }
            let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let parts = u32::from(*GetSidSubAuthorityCount(sid));
            (parts > 0).then(|| *GetSidSubAuthority(sid, parts - 1))
        }
    }
    // SAFETY: handles opened and closed here; the buffer is as large as said.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let theirs = level(process);
        CloseHandle(process);
        matches!((theirs, level(GetCurrentProcess())), (Some(theirs), Some(ours)) if theirs > ours)
    }
}

/// For how long the youngest process named `name` in this session has
/// run; `None` when there is none. Read from the system's list of
/// processes, which names the system's own too: those can't be opened
/// from here to be asked.
pub(super) fn process_age(name: &str) -> Option<Duration> {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: u32, info: *mut std::ffi::c_void, length: u32, returned: *mut u32) -> i32;
    }
    /// `SYSTEM_PROCESS_INFORMATION`, as far as its session.
    #[repr(C)]
    struct Process {
        next: u32,
        threads: u32,
        reserved: [u64; 3],
        /// 100 ns since 1601, as are the two after it.
        created: i64,
        user: i64,
        kernel: i64,
        name_bytes: u16,
        name_room: u16,
        name: *const u16,
        priority: i32,
        pid: usize,
        parent: usize,
        handles: u32,
        session: u32,
    }
    const PROCESSES: u32 = 5;
    const TOO_SMALL: i32 = 0xC000_0004u32 as i32;
    /// From 1601 to 1970, in 100 ns.
    const TO_UNIX: i64 = 116_444_736_000_000_000;

    // u64s, so that the entries are aligned.
    let mut buffer = vec![0u64; 64 * 1024];
    let mut written = 0u32;
    for _ in 0..6 {
        let room = (buffer.len() * 8) as u32;
        let mut needed = 0u32;
        let status = unsafe { NtQuerySystemInformation(PROCESSES, buffer.as_mut_ptr().cast(), room, &raw mut needed) };
        if status >= 0 {
            written = needed.min(room);
            break;
        }
        if status != TOO_SMALL {
            return None;
        }
        // Processes start in between: more than it asked for.
        buffer = vec![0u64; (needed as usize + 64 * 1024).div_ceil(8)];
    }
    let (base, me) = (buffer.as_ptr().cast::<u8>(), unsafe { GetCurrentProcessId() } as usize);
    let mut session = None;
    let mut found: Vec<(u32, i64)> = Vec::new();
    let mut at = 0usize;
    while at + size_of::<Process>() <= written as usize {
        // SAFETY: within what the system wrote, at an offset it gave.
        let process = unsafe { &*base.add(at).cast::<Process>() };
        if process.pid == me {
            session = Some(process.session);
        }
        if !process.name.is_null() {
            // SAFETY: the name lies in the same buffer, as long as said.
            let image = unsafe { std::slice::from_raw_parts(process.name, usize::from(process.name_bytes) / 2) };
            if String::from_utf16_lossy(image).eq_ignore_ascii_case(name) {
                found.push((process.session, process.created));
            }
        }
        if process.next == 0 {
            break;
        }
        at += process.next as usize;
    }
    let session = session?;
    let created = found.into_iter().filter(|(theirs, _)| *theirs == session).map(|(_, created)| created).max()?;
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let now = i64::try_from(now.as_nanos() / 100).ok()? + TO_UNIX;
    Some(Duration::from_nanos(u64::try_from(now.saturating_sub(created).max(0)).ok()?.saturating_mul(100)))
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
        Err("The clipboard is busy (another app holds it); try again.".into())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

const CF_UNICODETEXT: u32 = 13;

fn clipboard(op: &'static str, args: &Json, cx: &ToolCx) -> Result<ToolOutput> {
    let guard = DriveGuard::new(
        Driving {
            item_id: cx.item_id.to_owned(),
            agent: cx.agent.map(str::to_owned),
            op,
            window: "the clipboard".into(),
            target: None,
            step: step_of(op, args),
            plan: plan_arg(args),
            pointer: None,
        },
        cx.abort,
    );
    guard.check()?;
    if op == "clipboard_get" {
        let text = {
            let _open = Clipboard::open()?;
            unsafe {
                let Ok(handle) = GetClipboardData(CF_UNICODETEXT) else {
                    return Ok(util::ok("The clipboard holds no text."));
                };
                let global = HGLOBAL(handle.0);
                let data = GlobalLock(global) as *const u16;
                if data.is_null() {
                    return Err("Can't read the clipboard.".into());
                }
                let max = GlobalSize(global) / 2;
                let len = (0..max).find(|&ix| *data.add(ix) == 0).unwrap_or(max);
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(data, len));
                let _ = GlobalUnlock(global);
                text
            }
        };
        let (shown, cut) = util::truncate_chars(&text, 20_000);
        let note = if cut { format!("\n… ({} characters in all)", text.chars().count()) } else { String::new() };
        return Ok(util::ok(format!("Clipboard text:\n{shown}{note}")));
    }
    let text = util::str_arg(args, "text").ok_or("clipboard_set needs `text`.")?;
    if text.len() > MAX_CLIPBOARD {
        return Err("That text is too long for clipboard_set (1 MB at most).".into());
    }
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let _open = Clipboard::open()?;
    unsafe {
        EmptyClipboard().map_err(|error| format!("Can't empty the clipboard: {error}"))?;
        let global = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|error| format!("Can't allocate: {error}"))?;
        let data = GlobalLock(global) as *mut u16;
        if data.is_null() {
            let _ = GlobalFree(Some(global));
            return Err("Can't write the clipboard.".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), data, wide.len());
        let _ = GlobalUnlock(global);
        if let Err(error) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(global.0))) {
            let _ = GlobalFree(Some(global));
            return Err(format!("Can't set the clipboard: {error}"));
        }
    }
    Ok(util::ok(format!("Put {} characters on the clipboard.", text.chars().count())))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::{Tool, computer::ComputerTool, testing::Harness};

    /// The system's list of processes names this one, with its age: how
    /// Windows' administrator prompt, a process of the system's, is found.
    #[test]
    fn a_process_of_this_session_is_found_by_name_with_its_age() {
        let began = Instant::now();
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        let age = process_age(name).expect("this process is listed");
        assert!(age < Duration::from_secs(3600), "the youngest process of this name is this test run's: {age:?}");
        thread::sleep(Duration::from_millis(300));
        // Tests run this binary again as their children, each younger still.
        assert!(process_age(&name.to_uppercase()).is_some(), "names compare without case");
        assert_eq!(process_age("dove-no-such-program.exe"), None);
        assert!(began.elapsed() < Duration::from_secs(5), "three listings: {:?}", began.elapsed());
    }

    /// A process outranks dove only at a higher integrity level, which
    /// one dove started the usual way never has.
    #[test]
    fn a_process_at_this_integrity_level_does_not_outrank_dove() {
        assert!(!outranks(std::process::id()));
        assert!(!outranks(u32::MAX), "a process that can't be asked");
        assert!(windows_of(&[]).is_empty());
        assert!(!is_open(0) && read_dialog(0).is_none() && picture(0).is_none());
    }

    /// A WinForms window of our own, small, in the primary screen's top
    /// right corner (notifications pop up in the bottom one): a notes box,
    /// a password box, a check box, a button.
    const FORM: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object Windows.Forms.Form
$f.Text = $args[0]
$f.StartPosition = 'Manual'
$wa = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
$f.Size = New-Object Drawing.Size(420, 300)
$f.Location = New-Object Drawing.Point(($wa.Right - 430), ($wa.Top + 10))
$t = New-Object Windows.Forms.TextBox; $t.Multiline = $true; $t.AccessibleName = 'Notes'; $t.SetBounds(10, 10, 380, 140)
$p = New-Object Windows.Forms.TextBox; $p.UseSystemPasswordChar = $true; $p.AccessibleName = 'Secret'; $p.SetBounds(10, 160, 200, 24)
$c = New-Object Windows.Forms.CheckBox; $c.Text = 'Wrap'; $c.SetBounds(220, 160, 80, 24)
$b = New-Object Windows.Forms.Button; $b.Text = 'Clear'; $b.SetBounds(10, 200, 100, 30); $b.Add_Click({ $t.Text = '' })
$f.Controls.AddRange(@($t, $p, $c, $b))
[Windows.Forms.Application]::Run($f)
"#;

    struct Form(std::process::Child);

    impl Drop for Form {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    /// Drives a real window: run with `--ignored` on a desktop you aren't
    /// using (it takes the focus for a moment).
    #[test]
    #[ignore = "drives a real window on the desktop"]
    fn drives_a_window_of_its_own() {
        let h = Harness::new();
        let title = format!("dove computer test {}", std::process::id());
        let script = h.path("form.ps1");
        std::fs::write(&script, FORM).unwrap();
        let _form = Form(
            std::process::Command::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                .arg(&title)
                .spawn()
                .unwrap(),
        );
        let tool = ComputerTool::new();
        let run = |args: Json| {
            let output = tool.run(args, &h.cx());
            (output.is_error, h.text(&output), output)
        };
        assert!(
            wait_for(Duration::from_secs(20), || run(json!({ "op": "windows" })).1.contains(&title)),
            "the form never showed"
        );
        let window = json!(title);
        let (error, tree, _) = run(json!({ "op": "tree", "window": window }));
        assert!(!error, "{tree}");
        assert!(tree.contains("Edit \"Notes\"") && tree.contains("CheckBox \"Wrap\" ") && tree.contains("= (password)"), "{tree}");

        let (error, typed, _) = run(json!({ "op": "type", "window": window, "element": "Notes", "text": "hello from dove\nline two" }));
        assert!(!error, "{typed}");
        let (_, notes, _) = run(json!({ "op": "tree", "window": window, "element": "Notes" }));
        assert!(notes.contains("= \"hello from dove\\nline two\""), "{notes}");

        let (error, toggled, _) = run(json!({ "op": "click", "window": window, "element": "Wrap" }));
        assert!(!error && toggled.contains("CheckBox \"Wrap\""), "{toggled}");
        let (_, after, _) = run(json!({ "op": "tree", "window": window }));
        assert!(after.lines().any(|line| line.contains("CheckBox \"Wrap\"") && line.ends_with(" checked")), "{after}");
        let (error, refused, _) = run(json!({ "op": "type", "window": window, "element": "Secret", "text": "x" }));
        assert!(error && refused.contains("password field"), "{refused}");

        let (error, keys, _) = run(json!({ "op": "key", "window": window, "element": "Notes", "keys": "ctrl+end ctrl+shift+home delete" }));
        assert!(!error, "{keys}");
        let (_, notes, _) = run(json!({ "op": "tree", "window": window, "element": "Notes" }));
        assert!(!notes.contains(" = \""), "emptied: {notes}");

        // A click with the pointer (an edit box has no pattern) lands in
        // its middle; a click at a point of the tree's coordinates presses
        // the button there.
        let (error, clicked, _) = run(json!({ "op": "click", "window": window, "element": "Notes" }));
        assert!(!error && clicked.starts_with("Clicked Edit \"Notes\"") && clicked.contains("on Edit \"Notes\""), "{clicked}");
        run(json!({ "op": "type", "window": window, "text": "again" }));
        let (_, tree, _) = run(json!({ "op": "tree", "window": window }));
        assert!(tree.contains("= \"again\""), "{tree}");
        let clear = tree.lines().find(|line| line.contains("Button \"Clear\"")).unwrap();
        let at = clear.split_once(" @").unwrap().1;
        let (xy, size) = at.split_once(' ').unwrap();
        let (x, y) = xy.split_once(',').unwrap();
        let (w, h) = size.split_once('×').unwrap();
        let n = |s: &str| s.split_whitespace().next().unwrap().parse::<f64>().unwrap();
        let (cx_, cy_) = (n(x) + n(w) / 2., n(y) + n(h) / 2.);
        let (error, pressed, _) = run(json!({ "op": "click", "window": window, "x": cx_, "y": cy_ }));
        assert!(!error && pressed.contains("on Button \"Clear\""), "{pressed}");
        let (_, notes, _) = run(json!({ "op": "tree", "window": window, "element": "Notes" }));
        assert!(!notes.contains(" = \""), "cleared: {notes}");

        let (error, shot, output) = run(json!({ "op": "screenshot", "window": window }));
        assert!(!error && shot.contains(": image ") && shot.contains("scale 1.000"), "{shot}");
        assert_eq!(output.details.images.len(), 1);

        let (error, outside, _) = run(json!({ "op": "click", "window": window, "x": 5000, "y": 5000 }));
        assert!(error && outside.contains("is outside"), "{outside}");
        let (error, closed, _) = run(json!({ "op": "key", "window": window, "keys": "alt+f4" }));
        assert!(!error, "{closed}");
        assert!(wait_for(Duration::from_secs(5), || !run(json!({ "op": "windows" })).1.contains(&title)), "the form didn't close");
    }
}
