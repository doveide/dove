//! The `screenshot` host tool: Flock captures dove's own window (or one pane
//! of it, or a region) as a PNG under `agent_dir/screenshots`, sees it, and
//! shows it in the chat (`Item::Image`, source `Screenshot`).
//!
//! The UI keeps a [`CaptureTarget`] current (the window's id and scale,
//! the panes' titles and bounds); the tool runs on a tool thread and reads
//! the pixels through `dove_os::window::capture` (on Windows `PrintWindow`
//! with DirectComposition content, else the screen; the window server on
//! macOS; X11's `GetImage` on Linux).

use std::sync::{Arc, Mutex, PoisonError};

use dove_agent::tools::{HostTool, ToolCx, ToolOutput, image_output};
use dove_agents::model::ImageSource;
use dove_os::window::WindowId;
use gpui_kit::{Bounds, Pixels, Window};
use serde_json::{Value, json};

/// What the screenshot tool captures: dove's window, kept current by the UI.
#[derive(Clone, Default)]
pub struct CaptureTarget {
    state: Arc<Mutex<TargetState>>,
}

#[derive(Default)]
struct TargetState {
    /// The window, once the UI recorded it.
    window: Option<WindowId>,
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
        use raw_window_handle::HasWindowHandle;
        // Fully qualified: `Window::window_handle` is also an inherent method.
        let id = HasWindowHandle::window_handle(window).ok().and_then(|handle| dove_os::window::id(handle.as_raw()));
        let mut state = self.state();
        state.window = id;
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
    /// the UI thread: on Windows the capture waits for the window to paint.
    #[cfg(automation)]
    pub fn capture_rgba(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let window = self.state().window.ok_or("dove's window isn't available to capture.")?;
        capture_window(window)
    }

    /// The window, once the UI recorded it: what the automation `record`
    /// (GPUI's Windows frame tap) follows.
    #[cfg(frame_tap)]
    pub fn window(&self) -> Option<WindowId> {
        self.state().window
    }

    fn state(&self) -> std::sync::MutexGuard<'_, TargetState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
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
        let (window, crop, label) = {
            let state = self.target.state();
            let window = state.window.ok_or("dove's window isn't available to capture.")?;
            let scale = if state.scale > 0.0 { state.scale } else { 1.0 };
            let (crop, label) = resolve_target(target, args.get("region"), &state.panes, scale)?;
            (window, crop, label)
        };
        let (width, height, pixels) = capture_window(window)?;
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

/// dove's window as RGBA.
fn capture_window(window: WindowId) -> Result<(u32, u32, Vec<u8>), String> {
    let image = dove_os::window::capture(window).map_err(|error| format!("Can't capture dove's window: {error}."))?;
    Ok((image.width, image.height, image.rgba))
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
