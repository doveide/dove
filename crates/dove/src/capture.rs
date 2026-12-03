//! The `screenshot` host tool: Flock captures dove's own window (or one pane
//! of it, or a region) as a PNG under `agent_dir/screenshots`, sees it, and
//! shows it in the chat (`Item::Image`, source `Screenshot`).
//!
//! The UI keeps a [`CaptureTarget`] current (the window's handle and scale,
//! the panes' titles and bounds); the tool runs on a tool thread and reads
//! the pixels with `PrintWindow` (DirectComposition content included), or
//! from the screen when that comes back empty; on macOS, from the window
//! server.

use std::sync::{Arc, Mutex, PoisonError};

use dove_agent::tools::{HostTool, ToolCx, ToolOutput, image_output};
use dove_agents::model::ImageSource;
use gpui_kit::{Bounds, Pixels, Window};
use serde_json::{Value, json};

/// What the screenshot tool captures: dove's window, kept current by the UI.
#[derive(Clone, Default)]
pub struct CaptureTarget {
    state: Arc<Mutex<TargetState>>,
}

#[derive(Default)]
struct TargetState {
    /// The window's `HWND` (Windows) or window number (macOS), as an integer.
    hwnd: Option<isize>,
    /// Physical pixels per logical pixel.
    scale: f32,
    /// Pane titles and their bounds in window coordinates (logical px).
    panes: Vec<(String, Bounds<Pixels>)>,
}

impl CaptureTarget {
    pub fn new() -> Self {
        Self::default()
    }

    /// Capture `window` (its handle and scale factor). Call it again when
    /// the window's scale may have changed (in render is fine: it's cheap).
    pub fn set_window(&self, window: &Window) {
        let mut state = self.state();
        state.hwnd = window_handle(window);
        state.scale = window.scale_factor();
    }

    /// The panes `pane:<title>` can capture, with their bounds in window
    /// coordinates.
    pub fn set_panes(&self, panes: Vec<(String, Bounds<Pixels>)>) {
        self.state().panes = panes;
    }

    /// The panes' titles and bounds, as last recorded.
    #[cfg(automation)]
    pub fn panes(&self) -> Vec<(String, Bounds<Pixels>)> {
        self.state().panes.clone()
    }

    /// The whole client area as RGBA: (width, height, pixels). Call it off
    /// the UI thread: `PrintWindow` waits for the window to paint.
    #[cfg(automation)]
    pub fn capture_rgba(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let hwnd = self.state().hwnd.ok_or("dove's window isn't available to capture.")?;
        capture_window(hwnd)
    }

    /// The window's `HWND` as an integer, once the UI recorded it.
    #[cfg(windows)]
    pub fn hwnd(&self) -> Option<isize> {
        self.state().hwnd
    }

    fn state(&self) -> std::sync::MutexGuard<'_, TargetState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(windows)]
fn window_handle(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // Fully qualified: `Window::window_handle` is also an inherent method.
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// The window's number (`CGWindowID`), which the window server captures by.
#[cfg(target_os = "macos")]
fn window_handle(window: &Window) -> Option<isize> {
    use objc2::{msg_send, runtime::AnyObject};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::AppKit(appkit) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    // SAFETY: a live `NSView` of this window, read on the UI thread.
    unsafe {
        let view = appkit.ns_view.as_ptr().cast::<AnyObject>();
        let ns_window: *mut AnyObject = msg_send![view, window];
        if ns_window.is_null() {
            return None;
        }
        let number: isize = msg_send![ns_window, windowNumber];
        (number > 0).then_some(number)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn window_handle(_window: &Window) -> Option<isize> {
    None
}

/// The `screenshot` tool for `target`.
pub fn screenshot_tool(target: CaptureTarget) -> Arc<dyn HostTool> {
    Arc::new(ScreenshotTool { target })
}

struct ScreenshotTool {
    target: CaptureTarget,
}

const DESCRIPTION: &str = "Takes a screenshot of dove (the IDE you are running in) and shows it to you and \
the user. `target`: \"window\" (the whole window, the default), \"pane:<title>\" (one pane, by its tab \
title), or \"region\" with `region` {x, y, width, height} in window coordinates (logical pixels, from the \
top left). Use it to check UI you changed, or when the user refers to what is on screen.";

/// What to crop, in physical pixels of the client area.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Crop {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

impl HostTool for ScreenshotTool {
    fn name(&self) -> &str {
        "screenshot"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "target": {
                    "type": "string",
                    "description": "\"window\", \"pane:<title>\" or \"region\""
                },
                "region": {
                    "type": "object",
                    "description": "For target \"region\": the rectangle, in logical pixels",
                    "properties": {
                        "x": { "type": "number" },
                        "y": { "type": "number" },
                        "width": { "type": "number" },
                        "height": { "type": "number" }
                    },
                    "required": ["x", "y", "width", "height"]
                },
                "caption": { "type": "string", "description": "One line shown under the screenshot" }
            },
            "additionalProperties": false
        })
    }

    fn run(&self, args: Value, cx: &ToolCx) -> ToolOutput {
        match self.capture(&args, cx) {
            Ok(output) => output,
            Err(error) => error_output(error),
        }
    }
}

impl ScreenshotTool {
    fn capture(&self, args: &Value, cx: &ToolCx) -> Result<ToolOutput, String> {
        let target = args.get("target").and_then(Value::as_str).map(str::trim).unwrap_or("window");
        let (hwnd, crop, label) = {
            let state = self.target.state();
            let hwnd = state.hwnd.ok_or("dove's window isn't available to capture.")?;
            let scale = if state.scale > 0.0 { state.scale } else { 1.0 };
            let (crop, label) = resolve_target(target, args.get("region"), &state.panes, scale)?;
            (hwnd, crop, label)
        };
        let (width, height, pixels) = capture_window(hwnd)?;
        let (width, height, pixels) = match crop {
            Some(crop) => crop_rgba(width, height, &pixels, crop)?,
            None => (width, height, pixels),
        };
        let slug = file_slug(target, &label);
        let time = chrono::Local::now().format("%H%M%S").to_string();
        let path = screenshot_path(&cx.agent_dir.join("screenshots"), &slug, &time)
            .map_err(|error| format!("Can't create the screenshot file: {error}"))?;
        image::save_buffer_with_format(&path, &pixels, width, height, image::ExtendedColorType::Rgba8, image::ImageFormat::Png)
            .map_err(|error| format!("Can't save the screenshot: {error}"))?;
        let caption = args
            .get("caption")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|caption| !caption.is_empty())
            .map(str::to_owned)
            .unwrap_or(label);
        Ok(image_output(&path, Some(caption), ImageSource::Screenshot))
    }
}

/// The file name's stem for a capture of `target` (`label` is the pane's
/// title): `dove-window`, `agents-popover`, `region`.
fn file_slug(target: &str, label: &str) -> String {
    if target.is_empty() || target.eq_ignore_ascii_case("window") {
        return "dove-window".to_owned();
    }
    if target.eq_ignore_ascii_case("region") {
        return "region".to_owned();
    }
    let mut slug = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "pane".to_owned() } else { slug.to_owned() }
}

/// `dir/<slug>-<time>.png`, or `-2`, `-3`, … after it when that name is
/// taken; the file is created (empty) so a capture in the same second
/// can't take it too.
fn screenshot_path(dir: &std::path::Path, slug: &str, time: &str) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    for n in 1u32.. {
        let name = if n == 1 { format!("{slug}-{time}.png") } else { format!("{slug}-{time}-{n}.png") };
        let path = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    unreachable!("a free name exists")
}

/// The crop for `target` (`None`: the whole window) and the default caption.
fn resolve_target(
    target: &str,
    region: Option<&Value>,
    panes: &[(String, Bounds<Pixels>)],
    scale: f32,
) -> Result<(Option<Crop>, String), String> {
    let physical = |x: f32, y: f32, width: f32, height: f32| Crop {
        x: (x * scale).round() as i64,
        y: (y * scale).round() as i64,
        width: (width * scale).round() as i64,
        height: (height * scale).round() as i64,
    };
    if target.is_empty() || target.eq_ignore_ascii_case("window") {
        return Ok((None, "dove".to_owned()));
    }
    if let Some(title) = target.strip_prefix("pane:").map(str::trim) {
        let wanted = title.to_lowercase();
        let found = panes
            .iter()
            .find(|(name, _)| name.to_lowercase() == wanted)
            .or_else(|| panes.iter().find(|(name, _)| name.to_lowercase().contains(&wanted)));
        let Some((name, bounds)) = found else {
            let titles: Vec<&str> = panes.iter().map(|(name, _)| name.as_str()).collect();
            return Err(if titles.is_empty() {
                format!("No pane titled \"{title}\": dove has no panes open.")
            } else {
                format!("No pane titled \"{title}\". Open panes: {}.", titles.join(", "))
            });
        };
        let crop = physical(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        );
        return Ok((Some(crop), name.clone()));
    }
    if target.eq_ignore_ascii_case("region") {
        let region = region.ok_or("target \"region\" needs `region` {x, y, width, height}.")?;
        let number = |key: &str| {
            region.get(key).and_then(Value::as_f64).map(|value| value as f32).ok_or(format!("`region.{key}` is required."))
        };
        let (x, y, width, height) = (number("x")?, number("y")?, number("width")?, number("height")?);
        if width <= 0.0 || height <= 0.0 {
            return Err("`region` needs a positive width and height.".into());
        }
        return Ok((Some(physical(x, y, width, height)), "dove (region)".to_owned()));
    }
    Err(format!("Unknown target \"{target}\": use \"window\", \"pane:<title>\" or \"region\"."))
}

/// `crop` of an RGBA image, clipped to it.
fn crop_rgba(width: u32, height: u32, pixels: &[u8], crop: Crop) -> Result<(u32, u32, Vec<u8>), String> {
    let left = crop.x.clamp(0, i64::from(width));
    let top = crop.y.clamp(0, i64::from(height));
    let right = (crop.x + crop.width).clamp(left, i64::from(width));
    let bottom = (crop.y + crop.height).clamp(top, i64::from(height));
    let (cropped_width, cropped_height) = ((right - left) as usize, (bottom - top) as usize);
    if cropped_width == 0 || cropped_height == 0 {
        return Err("That area is outside dove's window.".into());
    }
    let stride = width as usize * 4;
    let mut out = Vec::with_capacity(cropped_width * cropped_height * 4);
    for row in top as usize..bottom as usize {
        let start = row * stride + left as usize * 4;
        out.extend_from_slice(&pixels[start..start + cropped_width * 4]);
    }
    Ok((cropped_width as u32, cropped_height as u32, out))
}

/// The client area of `hwnd` as RGBA: `PrintWindow` with full content,
/// else the screen under the window.
#[cfg(windows)]
fn capture_window(hwnd: isize) -> Result<(u32, u32, Vec<u8>), String> {
    use windows::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, ClientToScreen, CreateCompatibleBitmap,
            CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HBITMAP, HDC, ROP_CODE,
            ReleaseDC, SRCCOPY, SelectObject,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PW_CLIENTONLY, PrintWindow},
        UI::WindowsAndMessaging::{GetClientRect, IsIconic, PW_RENDERFULLCONTENT},
    };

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

    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return Err("dove's window is minimized; restore it to take a screenshot.".into());
        }
        let mut rect = RECT::default();
        GetClientRect(hwnd, &raw mut rect).map_err(|error| format!("Can't measure dove's window: {error}"))?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return Err("dove's window has no visible area.".into());
        }
        let window_dc = GetDC(Some(hwnd));
        if window_dc.is_invalid() {
            return Err("Can't reach dove's window to capture it.".into());
        }
        let memory_dc = CreateCompatibleDC(Some(window_dc));
        let bitmap = CreateCompatibleBitmap(window_dc, width, height);
        let result = (|| {
            if memory_dc.is_invalid() || bitmap.is_invalid() {
                return Err("Can't allocate the screenshot.".to_owned());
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
                    copied.map_err(|error| format!("Can't copy dove's window: {error}"))?;
                    read_bits(memory_dc, bitmap, width, height).ok_or_else(|| "Can't read the screenshot's pixels.".to_owned())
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
        result.map(|pixels| (width as u32, height as u32, pixels))
    }
}

/// The window numbered `id` as RGBA, from the window server: a process may
/// read its own windows without the Screen Recording permission. dove's
/// window has no title bar of the system's, so this is the client area.
#[cfg(target_os = "macos")]
fn capture_window(id: isize) -> Result<(u32, u32, Vec<u8>), String> {
    use core_graphics::{
        geometry::{CGPoint, CGRect, CGSize},
        window::{
            create_image, kCGWindowImageBestResolution, kCGWindowImageBoundsIgnoreFraming,
            kCGWindowListOptionIncludingWindow,
        },
    };
    // `CGRectNull`: the window's own bounds.
    let null = CGRect::new(&CGPoint::new(f64::INFINITY, f64::INFINITY), &CGSize::new(0., 0.));
    let image = create_image(
        null,
        kCGWindowListOptionIncludingWindow,
        id as u32,
        kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution,
    )
    .ok_or("macOS returned no image of dove's window (is it minimized?).")?;
    let (width, height, stride) = (image.width(), image.height(), image.bytes_per_row());
    if width == 0 || height == 0 || image.bits_per_pixel() != 32 {
        return Err("macOS returned an image of dove's window in a format dove can't read.".into());
    }
    let data = image.data();
    // Rows of premultiplied BGRA, each padded to `stride`: RGBA, opaque.
    let mut pixels = Vec::with_capacity(width * height * 4);
    for row in data.bytes().chunks(stride).take(height) {
        for pixel in row[..width * 4].as_chunks::<4>().0 {
            pixels.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
    }
    Ok((width as u32, height as u32, pixels))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn capture_window(_hwnd: isize) -> Result<(u32, u32, Vec<u8>), String> {
    Err("Screenshots of dove are only supported on Windows and macOS.".into())
}

fn error_output(text: String) -> ToolOutput {
    ToolOutput {
        content: vec![dove_llm::Content::Text { text, text_signature: None }],
        is_error: true,
        details: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{point, px, size};

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn targets_resolve_to_physical_crops() {
        let panes = vec![
            ("Agent".to_owned(), Bounds { origin: point(px(10.), px(20.)), size: size(px(100.), px(50.)) }),
            ("main.rs".to_owned(), Bounds { origin: point(px(0.), px(0.)), size: size(px(5.), px(5.)) }),
        ];
        assert_eq!(resolve_target("window", None, &panes, 1.5).unwrap(), (None, "dove".to_owned()));
        let (crop, label) = resolve_target("pane:agent", None, &panes, 1.5).unwrap();
        assert_eq!(crop, Some(Crop { x: 15, y: 30, width: 150, height: 75 }));
        assert_eq!(label, "Agent");
        let error = resolve_target("pane:terminal", None, &panes, 1.0).unwrap_err();
        assert!(error.contains("Agent, main.rs"), "{error}");
        let region = json!({ "x": 1, "y": 2, "width": 3, "height": 4 });
        assert_eq!(
            resolve_target("region", Some(&region), &panes, 2.0).unwrap().0,
            Some(Crop { x: 2, y: 4, width: 6, height: 8 })
        );
        assert!(resolve_target("region", None, &panes, 1.0).is_err());
        assert!(resolve_target("desktop", None, &panes, 1.0).is_err());
    }

    #[test]
    fn crops_clip_to_the_image() {
        // 3×2, each pixel's red channel is its index.
        let pixels: Vec<u8> = (0..6u8).flat_map(|i| [i, 0, 0, 255]).collect();
        let (width, height, out) = crop_rgba(3, 2, &pixels, Crop { x: 1, y: 1, width: 10, height: 10 }).unwrap();
        assert_eq!((width, height), (2, 1));
        assert_eq!(out.chunks(4).map(|pixel| pixel[0]).collect::<Vec<_>>(), [4, 5]);
        assert!(crop_rgba(3, 2, &pixels, Crop { x: 5, y: 0, width: 1, height: 1 }).is_err());
    }

    #[test]
    fn files_are_named_after_the_target_and_never_collide() {
        assert_eq!(file_slug("window", "dove"), "dove-window");
        assert_eq!(file_slug("", "dove"), "dove-window");
        assert_eq!(file_slug("pane:agents", "Agents popover"), "agents-popover");
        assert_eq!(file_slug("pane:main", "  main.rs — Edit (2) "), "main-rs-edit-2");
        assert_eq!(file_slug("pane:x", "…"), "pane");
        assert_eq!(file_slug("region", "dove (region)"), "region");

        let dir = std::env::temp_dir().join(format!("dove-capture-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let screenshots = dir.join("screenshots");
        let names: Vec<String> = (0..3)
            .map(|_| screenshot_path(&screenshots, "agents-popover", "143205").unwrap())
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["agents-popover-143205.png", "agents-popover-143205-2.png", "agents-popover-143205-3.png"]);
        assert!(screenshots.join("agents-popover-143205-3.png").is_file());
        assert_eq!(screenshot_path(&screenshots, "region", "143206").unwrap(), screenshots.join("region-143206.png"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
