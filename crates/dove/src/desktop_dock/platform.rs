//! The window-system side of the desktop dock, over `dove_os::window`.
//!
//! GPUI opens the dock as a transparent `PopUp` window: borderless, without
//! a taskbar entry, above other windows. What GPUI has no API for is done
//! through dove-os on the window's native handle:
//!
//! - moving and sizing its client area in desktop units (physical pixels on
//!   Windows and X11) on any monitor ([`set_rect`]);
//! - a window region of rounded rectangles and the hover card's pointer
//!   ([`set_region`]), so only the cards take the mouse (the window is
//!   larger, to leave the cards room to open and their shadows room);
//! - not taking focus when clicked, except where the user is about to type
//!   ([`set_click_activates`]);
//! - staying on top or not, hiding and showing without activation;
//! - the monitors, the pointer, and whether a full-screen app is in front.
//!
//! The dock is offered where the OS can do all of it ([`supported`]):
//! Windows and X11; not macOS (no window regions) nor Wayland.

use dove_os::window::{self, Op, Through};
use gpui_kit::Window;

use super::snap::{Monitor, Rect};

/// A shape of the window region, in the window's logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    RoundRect { rect: Rect, radius: f32 },
    Polygon(Vec<(f32, f32)>),
}

/// A window's native handle. Every call that takes one runs outside GPUI's
/// updates (the callers defer them): the window procedure they trigger
/// calls back into GPUI.
pub type Native = window::Handle;

pub fn native(window: &Window) -> Option<Native> {
    // Fully qualified: `Window::window_handle` is also an inherent method.
    raw_window_handle::HasWindowHandle::window_handle(window).ok().map(|handle| handle.as_raw())
}

/// Whether this OS (and session) can place, shape and stack the dock.
pub fn supported() -> bool {
    [Op::Place, Op::Region, Op::NoActivate, Op::ClickThrough, Op::Screens, Op::FullscreenApp]
        .into_iter()
        .all(window::supported)
}

/// Whether this OS (and session) can show the driving windows (the bar,
/// the outline, the steps and the heads-up): placed, on top, never taking
/// the focus, the outline letting clicks through. No region: macOS has
/// them too.
pub fn driving_supported() -> bool {
    [Op::Place, Op::NoActivate, Op::ClickThrough, Op::Screens].into_iter().all(window::supported)
}

fn os_rect(rect: Rect) -> window::Rect {
    window::Rect::new(rect.x, rect.y, rect.w, rect.h)
}

fn rect_of(rect: window::Rect) -> Rect {
    Rect::new(rect.x, rect.y, rect.w, rect.h)
}

/// Log what the window system refused.
fn check(what: &str, result: dove_os::Result<()>) {
    if let Err(err) = result {
        log::warn!("desktop dock: {what}: {err}");
    }
}

/// Every connected monitor, the primary one first. Under automation with
/// `DOVE_AUTOMATION_SCREEN`, that rectangle is the only monitor (at the
/// primary's scale), so a test's dock stays off the real desktop as its
/// driving windows do.
pub fn monitors() -> Vec<Monitor> {
    let monitors: Vec<Monitor> = window::monitors()
        .unwrap_or_else(|err| {
            log::warn!("desktop dock: monitors: {err}");
            Vec::new()
        })
        .into_iter()
        .map(|monitor| Monitor {
            id: monitor.id,
            bounds: rect_of(monitor.bounds),
            work: rect_of(monitor.work),
            scale: monitor.scale,
            primary: monitor.primary,
        })
        .collect();
    if let Some(work) = crate::driving::place::automation_screen() {
        let scale = monitors.first().map_or(1., |monitor| monitor.scale);
        return vec![Monitor { id: "automation".to_owned(), bounds: work, work, scale, primary: true }];
    }
    monitors
}

/// The pointer, in desktop units.
pub fn cursor() -> Option<(f32, f32)> {
    window::cursor().ok()
}

/// Move and size the window so its client area (what GPUI draws) is
/// `rect`, without activating it or changing its place among other windows.
pub fn set_rect(native: Native, rect: Rect) {
    check("moving the window", window::set_rect(native, os_rect(rect)));
}

/// Limit where the window takes the mouse to `shapes` (the cards), given in
/// the window's logical pixels at `scale`; everywhere else clicks reach the
/// windows below. No shapes: none at all.
pub fn set_region(native: Native, shapes: &[Shape], scale: f32) {
    let shapes: Vec<window::Shape> = shapes
        .iter()
        .map(|shape| match shape {
            Shape::RoundRect { rect, radius } => window::Shape::RoundRect {
                rect: window::Rect::new(rect.x * scale, rect.y * scale, rect.w * scale, rect.h * scale),
                radius: radius * scale,
            },
            Shape::Polygon(points) => window::Shape::Polygon(points.iter().map(|(x, y)| (x * scale, y * scale)).collect()),
        })
        .collect();
    check("the window region", window::set_region(native, &shapes));
    log::debug!("desktop dock: region of {} shapes at {scale}", shapes.len());
}

/// Keep the window above other windows (`true`) or among them.
pub fn set_topmost(native: Native, topmost: bool) {
    check("restacking the window", window::set_topmost(native, topmost));
}

/// Show the window without activating it, or hide it.
pub fn show(native: Native, visible: bool) {
    check("showing the window", window::show(native, visible));
}

/// Clicks on the dock leave the focus where it is, unless
/// [`set_click_activates`] says otherwise.
pub fn install_dock(native: Native) {
    set_click_activates(Some(native), false);
}

/// Let a click on the dock activate it (over the steer field) or not.
pub fn set_click_activates(native: Option<Native>, activates: bool) {
    if let Some(native) = native {
        check("click activation", window::click_activates(native, activates));
    }
}

/// The snap guides never take the mouse or the focus.
pub fn install_click_through(native: Native) {
    check("click-through", window::click_through(native, Through::OwnWindows));
}

/// The window never takes the focus: the window in front keeps it (and the
/// keys the agent sends).
pub fn never_activate(native: Native) {
    check("no activation", window::never_activate(native));
}

/// The window takes no input at all: clicks and the pointer go through to
/// whatever is under it, in any app.
pub fn input_transparent(native: Native) {
    check("click-through", window::click_through(native, Through::AllWindows));
}

/// Only what GPUI draws shows: the cards and their shadows.
pub fn clear_backdrop(native: Native) {
    check("clearing the window backdrop", window::clear_backdrop(native));
}

/// A full-screen app, game or presentation is in front: the dock steps
/// back behind it.
pub fn fullscreen_app() -> bool {
    window::fullscreen_app().unwrap_or(false)
}

// Only macOS's answers are pinned here.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// macOS has no window regions for the dock, but the driving windows
    /// (and so the heads-up) need none.
    #[test]
    fn macos_shows_the_driving_windows_without_the_dock() {
        assert!(!supported());
        assert!(driving_supported());
    }
}
