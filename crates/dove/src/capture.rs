//! The `screenshot` host tool: Flock captures dove's own window (or one pane
//! of it, or a region) as a PNG under `agent_dir/screenshots`, sees it, and
//! shows it in the chat (`Item::Image`, source `Screenshot`).
//!
//! The UI keeps a [`CaptureTarget`] current (each window's id and scale,
//! the project it shows, its panes' titles and bounds, and which one is in
//! front); the tool runs on a tool thread, captures the window showing the
//! calling agent's project, and reads the pixels through
//! `dove_os::window::capture` (on Windows `PrintWindow` with
//! DirectComposition content, else the screen; the window server on macOS;
//! X11's `GetImage` on Linux).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use dove_agent::tools::{HostTool, ToolCx, ToolOutput, image_output};
use dove_agents::model::ImageSource;
use dove_os::window::WindowId;
use gpui_kit::{Bounds, Pixels, Window};
use serde_json::{Value, json};

/// What the screenshot tool captures: dove's windows, kept current by the
/// UI.
#[derive(Clone, Default)]
pub struct CaptureTarget {
    state: Arc<Mutex<TargetState>>,
}

#[derive(Default)]
struct TargetState {
    /// The windows the UI recorded, as it drew them.
    windows: Vec<Shot>,
    /// The window in front (the one last worked in).
    front: Option<gpui_kit::WindowId>,
}

/// One window the tool can capture.
#[derive(Clone, Debug, PartialEq)]
struct Shot {
    gpui: gpui_kit::WindowId,
    window: WindowId,
    /// Physical pixels per logical pixel.
    scale: f32,
    /// The folder of the project it shows; `None` when it shows none.
    root: Option<PathBuf>,
    /// Pane titles and their bounds in window coordinates (logical px).
    panes: Vec<(String, Bounds<Pixels>)>,
}

impl CaptureTarget {
    pub fn new() -> Self {
        Self::default()
    }

    /// `window` shows the project at `root` (its handle and scale factor);
    /// `front`: it is the window in front. Call it again when they may
    /// have changed (in render is fine: it's cheap).
    pub fn set_window(&self, window: &Window, root: Option<&Path>, front: bool) {
        use raw_window_handle::HasWindowHandle;
        // Fully qualified: `Window::window_handle` is also an inherent method.
        let Some(id) = HasWindowHandle::window_handle(window).ok().and_then(|handle| dove_os::window::id(handle.as_raw())) else {
            return;
        };
        let gpui = window.window_handle().window_id();
        let mut state = self.state();
        let scale = window.scale_factor();
        match state.windows.iter_mut().find(|shot| shot.gpui == gpui) {
            Some(shot) => {
                shot.window = id;
                shot.scale = scale;
                if shot.root.as_deref() != root {
                    shot.root = root.map(Path::to_path_buf);
                }
            }
            None => state.windows.push(Shot { gpui, window: id, scale, root: root.map(Path::to_path_buf), panes: Vec::new() }),
        }
        if front {
            state.front = Some(gpui);
        }
    }

    /// `window` closed: nothing captures it any more.
    pub fn forget(&self, window: gpui_kit::WindowId) {
        let mut state = self.state();
        state.windows.retain(|shot| shot.gpui != window);
        if state.front == Some(window) {
            state.front = None;
        }
    }

    /// The panes `pane:<title>` can capture in `window`, with their bounds
    /// in window coordinates.
    pub fn set_panes(&self, window: gpui_kit::WindowId, panes: Vec<(String, Bounds<Pixels>)>) {
        if let Some(shot) = self.state().windows.iter_mut().find(|shot| shot.gpui == window) {
            shot.panes = panes;
        }
    }

    /// `window`'s panes' titles and bounds, as last recorded.
    #[cfg(automation)]
    pub fn panes(&self, window: gpui_kit::WindowId) -> Vec<(String, Bounds<Pixels>)> {
        self.state().windows.iter().find(|shot| shot.gpui == window).map(|shot| shot.panes.clone()).unwrap_or_default()
    }

    /// The whole client area of the window in front as RGBA: (width,
    /// height, pixels). Call it off the UI thread: on Windows the capture
    /// waits for the window to paint.
    #[cfg(automation)]
    pub fn capture_rgba(&self) -> Result<(u32, u32, Vec<u8>), String> {
        let window = self.window().ok_or("dove's window isn't available to capture.")?;
        capture_window(window)
    }

    /// The window in front, once the UI recorded it: what the automation
    /// `screenshot` and `record` (GPUI's Windows frame tap) take.
    #[cfg(automation)]
    pub fn window(&self) -> Option<WindowId> {
        front(&self.state()).map(|shot| shot.window)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, TargetState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The window in front, else the one recorded last.
fn front(state: &TargetState) -> Option<&Shot> {
    state.front.and_then(|front| state.windows.iter().find(|shot| shot.gpui == front)).or_else(|| state.windows.last())
}

/// The window a screenshot for an agent takes: the one showing its project
/// (`ours`: whether the agent's work is the project's at that folder), the
/// innermost when projects nest, the one in front among equals; else the
/// one in front, with `false` (it shows another project).
fn pick(state: &TargetState, ours: impl Fn(&Path) -> bool) -> Result<(&Shot, bool), String> {
    let own = state
        .windows
        .iter()
        .filter(|shot| shot.root.as_deref().is_some_and(&ours))
        .max_by_key(|shot| (shot.root.as_ref().map_or(0, |root| root.components().count()), state.front == Some(shot.gpui)));
    match own {
        Some(shot) => Ok((shot, true)),
        None => front(state).map(|shot| (shot, false)).ok_or_else(|| "dove's window isn't available to capture.".to_owned()),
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
        let (window, crop, label, elsewhere) = {
            let state = self.target.state();
            // The window showing the agent's project (its task worktree's
            // too), not whichever window drew last.
            let (shot, own) = pick(&state, |root| crate::tasks::in_project(root)(cx.cwd))?;
            let scale = if shot.scale > 0.0 { shot.scale } else { 1.0 };
            let (crop, label) = resolve_target(target, args.get("region"), &shot.panes, scale)?;
            // No window shows it: the one in front, said so.
            let elsewhere = (!own).then(|| match &shot.root {
                Some(root) => format!("no dove window shows this task's project; this is the window in front, showing {}", root.display()),
                None => "no dove window shows this task's project; this is the window in front".to_owned(),
            });
            (shot.window, crop, label, elsewhere)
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
        let caption = match elsewhere {
            Some(elsewhere) => format!("{caption} ({elsewhere})"),
            None => caption,
        };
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

    fn shot(id: u64, root: Option<&str>) -> Shot {
        Shot { gpui: gpui_kit::WindowId::from(id), window: WindowId(id as isize), scale: 2.0, root: root.map(PathBuf::from), panes: Vec::new() }
    }

    /// #300: an agent's screenshot is of the window showing its project,
    /// not of the window that drew last; else of the one in front, said so.
    #[test]
    fn a_screenshot_is_of_the_window_showing_the_agents_project() {
        let state = TargetState {
            windows: vec![shot(1, Some("/work/markdown-editor")), shot(2, Some("/work/minecraft-clone")), shot(3, None)],
            front: Some(gpui_kit::WindowId::from(2)),
        };
        let taken = |cwd: &Path| pick(&state, |root| crate::tasks::in_project(root)(cwd)).map(|(shot, own)| (shot.window, own));
        let md = Path::new("/work/markdown-editor");
        assert_eq!(taken(&md.join("src")), Ok((WindowId(1), true)), "behind another window, still its own");
        let tree = crate::shell::branches::task_trees(md).join("task-tables");
        assert_eq!(taken(&tree), Ok((WindowId(1), true)), "a task on a branch of its own");
        assert_eq!(taken(Path::new("/work/other")), Ok((WindowId(2), false)), "shown nowhere: the window in front");
        // Nested projects: the innermost.
        let nested = TargetState { windows: vec![shot(4, Some("/work")), shot(5, Some("/work/markdown-editor"))], front: None };
        let inner = pick(&nested, |root| crate::tasks::in_project(root)(&md.join("src"))).unwrap();
        assert_eq!(inner.0.window, WindowId(5));
        assert!(pick(&TargetState::default(), |_| true).is_err(), "no window recorded yet");
    }

    #[test]
    fn a_closed_window_is_never_captured() {
        let target = CaptureTarget::new();
        *target.state() = TargetState { windows: vec![shot(1, Some("/a")), shot(2, Some("/b"))], front: Some(gpui_kit::WindowId::from(1)) };
        target.forget(gpui_kit::WindowId::from(1));
        let state = target.state();
        assert_eq!(pick(&state, |root| root == Path::new("/a")).map(|(shot, own)| (shot.window, own)), Ok((WindowId(2), false)));
    }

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
