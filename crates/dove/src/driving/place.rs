//! Where the driving windows go, in physical screen pixels (each monitor
//! has its own scale on Windows; distances below are logical and scaled by
//! the screen's).
//!
//! The bar is centred at the top of the primary screen; the heads-up and
//! the step list sit in its bottom-right corner, above the taskbar; the
//! outline's window covers the driven window with room for its glow and
//! label. Under automation, `DOVE_AUTOMATION_SCREEN=x,y,w,h` names the
//! rectangle used as the primary screen's work area instead, so a test can
//! put every driving window off the monitors with the window it drives.

use crate::desktop_dock::snap::{Monitor, Rect};

/// The automation-only override of the screen the windows go on.
pub const SCREEN_VAR: &str = "DOVE_AUTOMATION_SCREEN";

/// The bar's distance from the top of the screen, logical pixels.
pub const BAR_TOP: f32 = 12.;
/// The corner cards' distances from the work area's right and bottom.
pub const CORNER_RIGHT: f32 = 40.;
pub const CORNER_BOTTOM: f32 = 32.;

/// Room around the driven window's frame in the outline's window, logical
/// pixels: the outline, its glow, and the label above.
pub const PAD_SIDE: f32 = 22.;
pub const PAD_TOP: f32 = 44.;

/// The work area the bar and the cards go on, and its scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub work: Rect,
    pub scale: f32,
}

/// `x,y,w,h` (physical pixels) as a rectangle.
pub fn parse_screen(value: &str) -> Option<Rect> {
    let numbers: Vec<f32> = value.split(',').map(|part| part.trim().parse::<f32>()).collect::<Result<_, _>>().ok()?;
    match numbers[..] {
        [x, y, w, h] if w > 0. && h > 0. => Some(Rect::new(x, y, w, h)),
        _ => None,
    }
}

/// The automation override: `screen` (the variable's value) while
/// `automation` (`DOVE_AUTOMATION`'s) is `1`.
fn override_screen(automation: Option<&std::ffi::OsStr>, screen: Option<&str>) -> Option<Rect> {
    automation.is_some_and(|value| value == "1").then(|| screen.and_then(parse_screen)).flatten()
}

/// `DOVE_AUTOMATION_SCREEN` while `DOVE_AUTOMATION=1`: the rectangle (physical
/// pixels) a test puts dove's desktop windows on, off the real monitors.
pub fn automation_screen() -> Option<Rect> {
    override_screen(std::env::var_os("DOVE_AUTOMATION").as_deref(), std::env::var(SCREEN_VAR).ok().as_deref())
}

/// Whether Esc pressed anywhere stops a drive (a global hotkey): not while
/// automation puts the driving windows on a screen of their own, off the
/// monitors, where the hotkey would take Esc from whoever uses the
/// computer meanwhile. The bar's Stop still stops it.
pub fn esc_is_global() -> bool {
    automation_screen().is_none()
}

/// The primary monitor's work area, or the automation override.
pub fn screen(monitors: &[Monitor]) -> Option<Screen> {
    let primary = monitors.iter().find(|monitor| monitor.primary).or(monitors.first());
    let scale = primary.map_or(1., |monitor| monitor.scale);
    if let Some(work) = automation_screen() {
        return Some(Screen { work, scale });
    }
    primary.map(|monitor| Screen { work: monitor.work, scale })
}

/// A window `w`×`h` (logical) centred at the top of `screen`.
pub fn top_center(screen: Screen, (w, h): (f32, f32)) -> Rect {
    let s = screen.scale;
    let work = screen.work;
    Rect::new(work.x + (work.w - w * s) / 2., work.y + BAR_TOP * s, w * s, h * s).round()
}

/// A window `w`×`h` (logical) in the bottom-right corner of `screen`.
pub fn bottom_right(screen: Screen, (w, h): (f32, f32)) -> Rect {
    let s = screen.scale;
    let work = screen.work;
    Rect::new(work.right() - (CORNER_RIGHT + w) * s, work.bottom() - (CORNER_BOTTOM + h) * s, w * s, h * s).round()
}

/// The outline's window around `frame` (physical): the frame with
/// [`PAD_SIDE`] on three sides and [`PAD_TOP`] above, at `scale`.
pub fn around(frame: Rect, scale: f32) -> Rect {
    let (side, top) = (PAD_SIDE * scale, PAD_TOP * scale);
    Rect::new(frame.x - side, frame.y - top, frame.w + 2. * side, frame.h + top + side).round()
}

/// The scale of the monitor `frame` is mostly on (the nearest one's when it
/// is on none, the automation screen's when that is set).
pub fn scale_at(frame: Rect, monitors: &[Monitor], fallback: f32) -> f32 {
    let center = frame.center();
    monitors
        .iter()
        .min_by(|a, b| a.bounds.distance_sq(center).total_cmp(&b.bounds.distance_sq(center)))
        .filter(|monitor| monitor.bounds.contains(center))
        .map_or(fallback, |monitor| monitor.scale)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn monitor(x: f32, scale: f32, primary: bool) -> Monitor {
        Monitor {
            id: format!("m{x}"),
            bounds: Rect::new(x, 0., 1920., 1080.),
            work: Rect::new(x, 0., 1920., 1040.),
            scale,
            primary,
        }
    }

    #[test]
    fn the_screen_override_is_four_numbers() {
        assert_eq!(parse_screen("200, 26000,1600,1000"), Some(Rect::new(200., 26000., 1600., 1000.)));
        assert_eq!(parse_screen("1,2,3"), None);
        assert_eq!(parse_screen("1,2,0,4"), None);
        assert_eq!(parse_screen("a,b,c,d"), None);
    }

    #[test]
    fn the_screen_override_needs_automation() {
        let on = Some(std::ffi::OsStr::new("1"));
        assert_eq!(override_screen(on, Some("200,26000,1600,1000")), Some(Rect::new(200., 26000., 1600., 1000.)));
        assert_eq!(override_screen(on, None), None);
        assert_eq!(override_screen(Some(std::ffi::OsStr::new("0")), Some("200,26000,1600,1000")), None);
        assert_eq!(override_screen(None, Some("200,26000,1600,1000")), None);
    }

    #[test]
    fn the_primary_monitor_is_the_screen() {
        let monitors = [monitor(-1920., 1., false), monitor(0., 1.5, true)];
        assert_eq!(screen(&monitors), Some(Screen { work: Rect::new(0., 0., 1920., 1040.), scale: 1.5 }));
        assert_eq!(screen(&[]), None);
    }

    #[test]
    fn the_bar_and_cards_sit_where_the_design_puts_them() {
        let screen = Screen { work: Rect::new(100., 50., 1600., 960.), scale: 2. };
        // Centred, 12 logical pixels down.
        assert_eq!(top_center(screen, (500., 52.)), Rect::new(400., 74., 1000., 104.));
        // 40 from the right, 32 above the work area's bottom.
        assert_eq!(bottom_right(screen, (400., 300.)), Rect::new(820., 346., 800., 600.));
    }

    #[test]
    fn the_outline_window_leaves_room_for_the_glow_and_label() {
        let frame = Rect::new(300., 200., 800., 600.);
        assert_eq!(around(frame, 1.), Rect::new(278., 156., 844., 666.));
        assert_eq!(around(frame, 2.), Rect::new(256., 112., 888., 732.));
    }

    #[test]
    fn a_window_takes_the_scale_of_its_monitor() {
        let monitors = [monitor(0., 1., true), monitor(1920., 1.5, false)];
        assert_eq!(scale_at(Rect::new(2000., 100., 400., 300.), &monitors, 1.), 1.5);
        assert_eq!(scale_at(Rect::new(100., 100., 400., 300.), &monitors, 2.), 1.);
        // Off every monitor (a test window): the fallback.
        assert_eq!(scale_at(Rect::new(200., 26000., 400., 300.), &monitors, 1.25), 1.25);
    }
}
