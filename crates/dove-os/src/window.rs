//! Native window operations dove needs beyond GPUI: placing a window by its
//! client area, a region that takes the mouse, staying on top, showing
//! without activation, letting clicks through, capturing a window, the
//! window icon that follows dove's theme, and the monitors, the pointer and
//! a full-screen app in front.
//!
//! Calls that take a [`Handle`] (GPUI's raw window handle) run on the
//! window's UI thread, outside GPUI's updates where they move, size, show or
//! restyle the window (the window procedure they trigger calls back into
//! GPUI). A [`WindowId`] is the same window as a plain number any thread can
//! hold: [`capture`] and [`info`] take one.
//!
//! Coordinates are *desktop units*: physical pixels on Windows and X11,
//! points on macOS, from the primary monitor's top left. [`Monitor::scale`]
//! is desktop units per GPUI logical pixel.
//!
//! Windows: Win32. macOS: AppKit and the window server (no window regions,
//! no per-window icons). Linux: X11 (EWMH, the SHAPE extension, RandR);
//! under Wayland nothing here is possible ([`Error::Unsupported`]).

pub use raw_window_handle::RawWindowHandle as Handle;

use crate::{Error, Result};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

/// A rectangle in desktop units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// The overlap of two rectangles, if any.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let (right, bottom) = (self.right().min(other.right()), self.bottom().min(other.bottom()));
        (right > x && bottom > y).then(|| Rect::new(x, y, right - x, bottom - y))
    }
}

/// One monitor: its whole area and its work area (without the taskbar,
/// Dock or panels).
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// A name that stays the same while the monitor stays connected
    /// (`\\.\DISPLAY1`, a display number, a RandR output).
    pub id: String,
    pub bounds: Rect,
    pub work: Rect,
    /// Desktop units per GPUI logical pixel (1.0 at 96 DPI on Windows).
    pub scale: f32,
    pub primary: bool,
}

/// A part of the window region, in desktop units from the client area's
/// top left.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    RoundRect { rect: Rect, radius: f32 },
    Polygon(Vec<(f32, f32)>),
}

/// Which windows clicks on a click-through window reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Through {
    /// The app's own windows under it (Windows: hit-testing stays within
    /// the thread; enough for an overlay over dove's own windows).
    OwnWindows,
    /// Any app's windows under it.
    AllWindows,
}

/// An RGBA image, rows top-down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A window as a number any thread can hold: the `HWND` on Windows, the
/// window number (`CGWindowID`) on macOS, the X11 window id on Linux.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub isize);

/// What [`info`] knows of a window.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub title: String,
    /// The client area on screen.
    pub client: Rect,
    /// Shown (not hidden, not minimized away).
    pub visible: bool,
}

/// The window icon in two themes, as `.ico` files (Windows).
#[derive(Debug)]
pub struct Icons {
    pub light: &'static [u8],
    pub dark: &'static [u8],
}

/// What a feature can ask before relying on a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// [`set_rect`], [`show`], [`set_topmost`].
    Place,
    /// [`set_region`].
    Region,
    /// [`never_activate`], [`click_activates`].
    NoActivate,
    /// [`click_through`].
    ClickThrough,
    /// [`monitors`], [`cursor`].
    Screens,
    /// [`fullscreen_app`].
    FullscreenApp,
    /// [`capture`], [`info`].
    Capture,
    /// [`attach_icons`], [`set_icon_theme`].
    IconTheme,
}

/// Whether `op` works in this OS and session (Linux: an X11 session, not
/// Wayland).
pub fn supported(op: Op) -> bool {
    imp::supported(op)
}

/// `handle`'s [`WindowId`].
pub fn id(handle: Handle) -> Option<WindowId> {
    imp::id(handle)
}

/// Move and size the window so its client area (what GPUI draws) is `rect`,
/// without activating it or changing its place among other windows.
pub fn set_rect(handle: Handle, rect: Rect) -> Result<()> {
    imp::set_rect(handle, rect)
}

/// Limit where the window takes the mouse to `shapes`; everywhere else
/// clicks reach the windows below. No shapes: nowhere.
pub fn set_region(handle: Handle, shapes: &[Shape]) -> Result<()> {
    imp::set_region(handle, shapes)
}

/// Keep the window above other windows (`true`), or among them.
pub fn set_topmost(handle: Handle, topmost: bool) -> Result<()> {
    imp::set_topmost(handle, topmost)
}

/// Show the window without activating it, or hide it.
pub fn show(handle: Handle, visible: bool) -> Result<()> {
    imp::show(handle, visible)
}

/// The window never becomes the active one, whatever is clicked: the
/// window in front keeps the focus and the keys.
pub fn never_activate(handle: Handle) -> Result<()> {
    imp::never_activate(handle)
}

/// Whether a click on the window activates it. The first call takes over
/// activation for the window; until then clicks activate as usual.
pub fn click_activates(handle: Handle, activates: bool) -> Result<()> {
    imp::click_activates(handle, activates)
}

/// The window takes no clicks and no focus: they go to the windows under it
/// (`through` says whose).
pub fn click_through(handle: Handle, through: Through) -> Result<()> {
    imp::click_through(handle, through)
}

/// Whether this process's window `id` was made [`click_through`]: a click
/// there reaches the window under it.
#[cfg(target_os = "macos")]
pub(crate) fn passes_clicks(id: WindowId) -> bool {
    imp::passes_clicks(id)
}

/// Remove what the system draws behind a transparent window (Windows gives
/// GPUI's transparent windows a tinting backdrop), so only what GPUI draws
/// shows. Elsewhere there is none: `Ok`.
pub fn clear_backdrop(handle: Handle) -> Result<()> {
    imp::clear_backdrop(handle)
}

/// Every connected monitor, the primary one first.
pub fn monitors() -> Result<Vec<Monitor>> {
    let mut monitors = imp::monitors()?;
    monitors.sort_by_key(|monitor| !monitor.primary);
    Ok(monitors)
}

/// The pointer, in desktop units.
pub fn cursor() -> Result<(f32, f32)> {
    imp::cursor()
}

/// A full-screen app, game or presentation is in front.
pub fn fullscreen_app() -> Result<bool> {
    imp::fullscreen_app()
}

/// The window's client area as it shows now. Any thread; on Windows it waits
/// for the window to paint, so not from its UI thread.
pub fn capture(window: WindowId) -> Result<Image> {
    imp::capture(window)
}

/// The window's title, place and visibility; `None` once it is gone.
pub fn info(window: WindowId) -> Option<Info> {
    imp::info(window)
}

/// Give the window the icon of `icons` for a light (`true`) or dark theme,
/// kept sized for its DPI, and switched by [`set_icon_theme`].
pub fn attach_icons(handle: Handle, icons: &'static Icons, light: bool) -> Result<()> {
    imp::attach_icons(handle, icons, light)
}

/// Switch every window [`attach_icons`] gave icons to the light (`true`) or
/// dark one.
pub fn set_icon_theme(light: bool) -> Result<()> {
    imp::set_icon_theme(light)
}

/// Wayland's answer to every window call.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const WAYLAND: Error =
    Error::Unsupported("Wayland lets no app place, stack, shape or capture windows; run dove in an X11 session");

/// `shapes` as rectangles covering the pixels they fill (the centre of a
/// pixel inside a shape, a polygon by the nonzero rule), rows of equal spans
/// merged: for window systems whose regions are lists of rectangles (X11).
/// Each is `(x, y, w, h)` in whole desktop units.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn rectangles(shapes: &[Shape]) -> Vec<(i32, i32, u32, u32)> {
    let mut rows: Vec<(i32, Vec<(i32, i32)>)> = Vec::new();
    let (top, bottom) = shapes.iter().map(bounds).fold((i32::MAX, i32::MIN), |(top, bottom), (t, b)| (top.min(t), bottom.max(b)));
    for y in top..bottom {
        let centre = y as f32 + 0.5;
        let mut spans: Vec<(i32, i32)> = shapes.iter().flat_map(|shape| row_spans(shape, centre)).collect();
        spans.sort_unstable();
        // Union of the shapes' spans.
        let mut merged: Vec<(i32, i32)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        rows.push((y, merged));
    }
    let mut out = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let (y, spans) = &rows[index];
        let mut height = 1;
        while rows.get(index + height).is_some_and(|(_, next)| next == spans) {
            height += 1;
        }
        out.extend(spans.iter().map(|&(start, end)| (start, *y, (end - start) as u32, height as u32)));
        index += height;
    }
    out
}

/// The rows a shape may cover: `[top, bottom)`.
fn bounds(shape: &Shape) -> (i32, i32) {
    match shape {
        Shape::RoundRect { rect, .. } => (rect.y.round() as i32, rect.bottom().round() as i32),
        Shape::Polygon(points) => {
            let top = points.iter().map(|point| point.1).fold(f32::INFINITY, f32::min);
            let bottom = points.iter().map(|point| point.1).fold(f32::NEG_INFINITY, f32::max);
            if points.len() < 3 { (0, 0) } else { (top.floor() as i32, bottom.ceil() as i32) }
        },
    }
}

/// The pixel columns `[start, end)` of `shape` on the row whose centre is at
/// `centre`.
fn row_spans(shape: &Shape, centre: f32) -> Vec<(i32, i32)> {
    let columns = |left: f32, right: f32| {
        // Pixels whose centre lies inside.
        let (start, end) = ((left - 0.5).ceil() as i32, (right - 0.5).ceil() as i32);
        (end > start).then_some((start, end))
    };
    match shape {
        Shape::RoundRect { rect, radius } => {
            if centre < rect.y || centre > rect.bottom() {
                return Vec::new();
            }
            let radius = radius.min(rect.w / 2.).min(rect.h / 2.).max(0.);
            // How far the corner's arc cuts into this row.
            let dy = if centre < rect.y + radius {
                rect.y + radius - centre
            } else if centre > rect.bottom() - radius {
                centre - (rect.bottom() - radius)
            } else {
                0.
            };
            let inset = radius - (radius * radius - dy * dy).max(0.).sqrt();
            columns(rect.x + inset, rect.right() - inset).into_iter().collect()
        },
        Shape::Polygon(points) => {
            // Crossings of the row with each edge, with the edge's direction.
            let mut crossings: Vec<(f32, i32)> = Vec::new();
            for (index, &(x0, y0)) in points.iter().enumerate() {
                let (x1, y1) = points[(index + 1) % points.len()];
                if (y0 <= centre) != (y1 <= centre) {
                    let x = x0 + (centre - y0) / (y1 - y0) * (x1 - x0);
                    crossings.push((x, if y1 > y0 { 1 } else { -1 }));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut spans = Vec::new();
            let mut winding = 0;
            let mut start = 0.;
            for (x, direction) in crossings {
                if winding == 0 {
                    start = x;
                }
                winding += direction;
                if winding == 0 {
                    spans.extend(columns(start, x));
                }
            }
            spans
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_cover_round_corners_and_merge_rows() {
        // A plain rectangle is one rectangle.
        let square = Shape::RoundRect { rect: Rect::new(10., 20., 30., 40.), radius: 0. };
        assert_eq!(rectangles(std::slice::from_ref(&square)), [(10, 20, 30, 40)]);
        // Rounded: the corner rows are inset, the middle rows one rectangle.
        let round = Shape::RoundRect { rect: Rect::new(0., 0., 20., 20.), radius: 5. };
        let rects = rectangles(&[round]);
        assert_eq!(rects.first(), Some(&(3, 0, 14, 1)));
        assert!(rects.contains(&(0, 3, 20, 14)), "{rects:?}");
        assert_eq!(rects.last(), Some(&(3, 19, 14, 1)));
        let area: u32 = rects.iter().map(|rect| rect.2 * rect.3).sum();
        // 400 less about (4 - π)·25 at the corners.
        assert!((375..=385).contains(&area), "{area}");
        // Overlapping shapes are one region; none is none.
        let both = rectangles(&[square, Shape::RoundRect { rect: Rect::new(30., 20., 20., 40.), radius: 0. }]);
        assert_eq!(both, [(10, 20, 40, 40)]);
        assert!(rectangles(&[]).is_empty());
    }

    #[test]
    fn polygons_fill_by_the_nonzero_rule() {
        // A downward pointer: 10 wide at the top, a point at the bottom. Pixels
        // count when their centre is inside: the top row's last one is on the edge.
        let triangle = Shape::Polygon(vec![(0., 0.), (10., 0.), (5., 5.)]);
        let rects = rectangles(&[triangle]);
        assert_eq!(rects.first(), Some(&(0, 0, 9, 1)));
        assert_eq!(rects.last().map(|rect| rect.1), Some(4));
        assert!(rects.iter().all(|&(x, _, w, _)| x >= 0 && x + w as i32 <= 10));
        assert!(rectangles(&[Shape::Polygon(vec![(0., 0.), (1., 1.)])]).is_empty());
    }

    #[test]
    fn rectangles_intersect() {
        let a = Rect::new(0., 0., 100., 50.);
        assert_eq!(a.intersect(&Rect::new(50., 25., 100., 100.)), Some(Rect::new(50., 25., 50., 25.)));
        assert_eq!(a.intersect(&Rect::new(100., 0., 10., 10.)), None);
    }
}
