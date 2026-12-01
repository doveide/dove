//! Where the desktop dock sits on a monitor, as plain geometry
//! (`design/dove-desktop-dock-drag-snap.png`, frame 19034).
//!
//! Every rectangle here is in physical screen pixels: monitors on Windows
//! each have their own scale, so one logical space would not line up across
//! them. The design's distances are logical and are scaled by the monitor's
//! scale where they are used:
//!
//! - the dock keeps a [`MARGIN`] from the work area's edges (the dashed
//!   guide of the frame);
//! - eight snap points sit on that guide: its corners and edge centres;
//! - a dragged bar within [`MAGNET`] of an edge of the guide snaps to that
//!   edge's centre, or to the corner when it is near two edges;
//! - the left and right edge centres turn the dock vertical.
//!
//! Away from every edge (or with snapping off) the dock stays where it was
//! dropped, remembered as fractions of the room it has to move in, so it
//! lands in the same relative place on a monitor of another size.

use serde::{Deserialize, Serialize};

/// Distance from the work area's edges to the dock, in logical pixels.
pub const MARGIN: f32 = 16.;
/// How close to an edge of the guide a dragged bar snaps, in logical pixels.
pub const MAGNET: f32 = 48.;

/// A rectangle in physical screen pixels.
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

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }

    pub fn contains(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// The rectangle shrunk by `by` on every side (never below zero size).
    pub fn inset(&self, by: f32) -> Rect {
        let by_x = by.min(self.w / 2.);
        let by_y = by.min(self.h / 2.);
        Rect::new(self.x + by_x, self.y + by_y, self.w - 2. * by_x, self.h - 2. * by_y)
    }

    /// The smallest rectangle holding both.
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect::new(x, y, self.right().max(other.right()) - x, self.bottom().max(other.bottom()) - y)
    }

    /// Squared distance from `point` to the nearest point of the rectangle
    /// (zero inside).
    pub fn distance_sq(&self, (x, y): (f32, f32)) -> f32 {
        let dx = (self.x - x).max(0.).max(x - self.right());
        let dy = (self.y - y).max(0.).max(y - self.bottom());
        dx * dx + dy * dy
    }

    /// Rounded to whole pixels, for the window system.
    pub fn round(&self) -> Rect {
        let x = self.x.round();
        let y = self.y.round();
        Rect::new(x, y, (self.right().round() - x).max(1.), (self.bottom().round() - y).max(1.))
    }
}

/// One monitor: its whole area and its work area (without the taskbar), in
/// physical pixels, and its scale (1.0 at 96 DPI).
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// A name that stays the same while the monitor stays connected
    /// (`\\.\DISPLAY1`), to remember the dock's place on it.
    pub id: String,
    pub bounds: Rect,
    pub work: Rect,
    pub scale: f32,
    pub primary: bool,
}

impl Monitor {
    /// The dashed guide of the frame: the work area inside the margin.
    pub fn guide(&self) -> Rect {
        self.work.inset(MARGIN * self.scale)
    }
}

/// The eight snap points: the guide's corners and edge centres.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SnapPoint {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl SnapPoint {
    pub const ALL: [SnapPoint; 8] = [
        SnapPoint::TopLeft,
        SnapPoint::Top,
        SnapPoint::TopRight,
        SnapPoint::Left,
        SnapPoint::Right,
        SnapPoint::BottomLeft,
        SnapPoint::Bottom,
        SnapPoint::BottomRight,
    ];

    /// Where along the guide the point is: 0, ½ or 1 across and down.
    pub fn fractions(self) -> (f32, f32) {
        match self {
            SnapPoint::TopLeft => (0., 0.),
            SnapPoint::Top => (0.5, 0.),
            SnapPoint::TopRight => (1., 0.),
            SnapPoint::Left => (0., 0.5),
            SnapPoint::Right => (1., 0.5),
            SnapPoint::BottomLeft => (0., 1.),
            SnapPoint::Bottom => (0.5, 1.),
            SnapPoint::BottomRight => (1., 1.),
        }
    }

    /// The left and right edge centres turn the dock vertical.
    pub fn is_vertical(self) -> bool {
        matches!(self, SnapPoint::Left | SnapPoint::Right)
    }

    /// How the drag chip names it: "right edge · vertical".
    pub fn label(self) -> &'static str {
        match self {
            SnapPoint::TopLeft => "top left corner",
            SnapPoint::Top => "top edge",
            SnapPoint::TopRight => "top right corner",
            SnapPoint::Left => "left edge · vertical",
            SnapPoint::Right => "right edge · vertical",
            SnapPoint::BottomLeft => "bottom left corner",
            SnapPoint::Bottom => "bottom edge",
            SnapPoint::BottomRight => "bottom right corner",
        }
    }
}

/// Where the dock is on its monitor.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Placement {
    Snapped(SnapPoint),
    /// Dropped away from the edges: the bar's top-left as fractions (0..=1)
    /// of the room it has to move in inside the guide.
    Free { x: f32, y: f32 },
}

impl Default for Placement {
    fn default() -> Self {
        Placement::Snapped(SnapPoint::BottomRight)
    }
}

/// Which way the bar runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

impl Placement {
    pub fn orientation(self) -> Orientation {
        match self {
            Placement::Snapped(point) if point.is_vertical() => Orientation::Vertical,
            _ => Orientation::Horizontal,
        }
    }

    /// How the drag chip names it.
    pub fn label(self) -> &'static str {
        match self {
            Placement::Snapped(point) => point.label(),
            Placement::Free { .. } => "free",
        }
    }
}

/// The bar of `size` (`(w, h)`, physical) placed on `monitor`.
pub fn place(monitor: &Monitor, placement: Placement, (w, h): (f32, f32)) -> Rect {
    let guide = monitor.guide();
    let (fx, fy) = match placement {
        Placement::Snapped(point) => point.fractions(),
        Placement::Free { x, y } => (x.clamp(0., 1.), y.clamp(0., 1.)),
    };
    // A bar wider than the guide centres on it.
    let room_x = guide.w - w;
    let room_y = guide.h - h;
    let x = if room_x >= 0. { guide.x + room_x * fx } else { guide.x + room_x / 2. };
    let y = if room_y >= 0. { guide.y + room_y * fy } else { guide.y + room_y / 2. };
    Rect::new(x, y, w, h)
}

/// `bar` as a free placement on `monitor`, kept inside the guide.
pub fn free_placement(monitor: &Monitor, bar: &Rect) -> Placement {
    let guide = monitor.guide();
    let fraction = |offset: f32, room: f32| if room > 0. { (offset / room).clamp(0., 1.) } else { 0.5 };
    Placement::Free {
        x: fraction(bar.x - guide.x, guide.w - bar.w),
        y: fraction(bar.y - guide.y, guide.h - bar.h),
    }
}

/// The snap point a bar dragged to `bar` would land on, if it is within
/// the magnet of an edge of the guide. Past an edge counts as near it.
pub fn snap_point(monitor: &Monitor, bar: &Rect) -> Option<SnapPoint> {
    let guide = monitor.guide();
    let magnet = MAGNET * monitor.scale;
    let (left, right) = (bar.x - guide.x, guide.right() - bar.right());
    let (top, bottom) = (bar.y - guide.y, guide.bottom() - bar.bottom());
    // Near both sides (a bar about as wide as the guide): the nearer wins.
    let side = |low: f32, high: f32| match (low <= magnet, high <= magnet) {
        (true, true) if low <= high => Some(false),
        (true, true) => Some(true),
        (true, false) => Some(false),
        (false, true) => Some(true),
        (false, false) => None,
    };
    let point = match (side(left, right), side(top, bottom)) {
        (Some(false), Some(false)) => SnapPoint::TopLeft,
        (None, Some(false)) => SnapPoint::Top,
        (Some(true), Some(false)) => SnapPoint::TopRight,
        (Some(false), None) => SnapPoint::Left,
        (Some(true), None) => SnapPoint::Right,
        (Some(false), Some(true)) => SnapPoint::BottomLeft,
        (None, Some(true)) => SnapPoint::Bottom,
        (Some(true), Some(true)) => SnapPoint::BottomRight,
        (None, None) => return None,
    };
    Some(point)
}

/// The monitor holding `point`, else the nearest one. `None` without
/// monitors.
pub fn monitor_at(monitors: &[Monitor], point: (f32, f32)) -> Option<usize> {
    monitors.iter().position(|monitor| monitor.bounds.contains(point)).or_else(|| {
        monitors
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.bounds.distance_sq(point).total_cmp(&b.bounds.distance_sq(point)))
            .map(|(ix, _)| ix)
    })
}

/// Where a drag lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    /// Index into the monitors.
    pub monitor: usize,
    pub placement: Placement,
    /// The bar's rectangle there, in the shape it takes there.
    pub rect: Rect,
}

/// Where a horizontal bar dragged to `bar` (with the pointer at `cursor`)
/// lands: on the monitor under the pointer, snapped when `snap` is on and
/// it is near an edge, else free where it is. `vertical` is the size of
/// the bar when it runs down an edge, `(w, h)`.
pub fn resolve(monitors: &[Monitor], cursor: (f32, f32), bar: &Rect, vertical: (f32, f32), snap: bool) -> Option<Target> {
    let ix = monitor_at(monitors, cursor)?;
    let monitor = &monitors[ix];
    let placement = snap
        .then(|| snap_point(monitor, bar))
        .flatten()
        .map_or_else(|| free_placement(monitor, bar), Placement::Snapped);
    let size = match placement.orientation() {
        Orientation::Horizontal => (bar.w, bar.h),
        Orientation::Vertical => vertical,
    };
    Some(Target {
        monitor: ix,
        placement,
        rect: place(monitor, placement, size),
    })
}

/// Which way the dock's cards (the panel, toasts, hover cards) open from
/// the bar: toward the middle of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Up,
    Down,
    Left,
    Right,
}

/// How cards line up with a horizontal bar: its left edge, centre or right
/// edge, by which third of the screen the bar is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

/// How far the cards reach from the bar, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reach {
    /// The widest card over or under a horizontal bar.
    pub width: f32,
    /// The tallest stack of cards over or under it, with the gap to it.
    pub height: f32,
    /// How far cards beside a vertical bar reach, with the gap to it.
    pub side: f32,
}

/// The dock window: the bar and the room its cards open into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub window: Rect,
    pub side: Side,
    pub align: Align,
}

/// The cards' alignment for a horizontal bar on `monitor`.
pub fn align(monitor: &Monitor, bar: &Rect) -> Align {
    let third = monitor.work.w / 3.;
    let (cx, _) = bar.center();
    if cx < monitor.work.x + third {
        Align::Start
    } else if cx > monitor.work.right() - third {
        Align::End
    } else {
        Align::Center
    }
}

/// Where a card `width` wide lines up with `bar`, kept inside the guide.
pub fn card_x(monitor: &Monitor, bar: &Rect, width: f32, align: Align) -> f32 {
    let guide = monitor.guide();
    let x = match align {
        Align::Start => bar.x,
        Align::Center => bar.center().0 - width / 2.,
        Align::End => bar.right() - width,
    };
    x.min(guide.right() - width).max(guide.x)
}

/// The window for `bar` on `monitor`: the bar plus the room its cards
/// open into, inside the work area.
pub fn frame(monitor: &Monitor, bar: &Rect, orientation: Orientation, reach: Reach) -> Frame {
    let work = monitor.work;
    let (cx, cy) = bar.center();
    let (wx, wy) = work.center();
    match orientation {
        Orientation::Horizontal => {
            let align = align(monitor, bar);
            let side = if cy > wy { Side::Up } else { Side::Down };
            let x = card_x(monitor, bar, reach.width, align);
            let cards_x = Rect::new(x, bar.y, reach.width, bar.h);
            let span = bar.union(&cards_x);
            let (top, bottom) = match side {
                Side::Up => ((bar.y - reach.height).max(work.y), bar.bottom()),
                _ => (bar.y, (bar.bottom() + reach.height).min(work.bottom())),
            };
            Frame {
                window: Rect::new(span.x, top, span.w, bottom - top),
                side,
                align,
            }
        }
        Orientation::Vertical => {
            let side = if cx > wx { Side::Left } else { Side::Right };
            let (left, right) = match side {
                Side::Left => ((bar.x - reach.side).max(work.x), bar.right()),
                _ => (bar.x, (bar.right() + reach.side).min(work.right())),
            };
            let top = work.y.min(bar.y);
            let bottom = work.bottom().max(bar.bottom());
            Frame {
                window: Rect::new(left, top, right - left, bottom - top),
                side,
                align: Align::Center,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    /// A 1600x1000 monitor with a 48px taskbar, as in the frames.
    fn frame_monitor() -> Monitor {
        Monitor {
            id: "\\\\.\\DISPLAY1".into(),
            bounds: Rect::new(0., 0., 1600., 1000.),
            work: Rect::new(0., 0., 1600., 952.),
            scale: 1.,
            primary: true,
        }
    }

    /// A 4K monitor at 150% to the left of the frame's, its top aligned.
    fn left_monitor() -> Monitor {
        Monitor {
            id: "\\\\.\\DISPLAY2".into(),
            bounds: Rect::new(-3840., 0., 3840., 2160.),
            work: Rect::new(-3840., 0., 3840., 2160.),
            scale: 1.5,
            primary: false,
        }
    }

    const BAR: (f32, f32) = (348., 52.);
    const VERTICAL: (f32, f32) = (52., 245.);

    #[test]
    fn corners_and_centres_sit_on_the_guide() {
        let monitor = frame_monitor();
        let bottom_right = place(&monitor, Placement::Snapped(SnapPoint::BottomRight), BAR);
        // The frame's docked bar: right and bottom 16px inside the work area.
        assert_eq!(bottom_right, Rect::new(1600. - 16. - 348., 952. - 16. - 52., 348., 52.));
        let top_left = place(&monitor, Placement::Snapped(SnapPoint::TopLeft), BAR);
        assert_eq!((top_left.x, top_left.y), (16., 16.));
        let top = place(&monitor, Placement::Snapped(SnapPoint::Top), BAR);
        assert_eq!(top.center().0, 800.);
        // The vertical frame: 16px from the right, centred in the work area.
        let right = place(&monitor, Placement::Snapped(SnapPoint::Right), VERTICAL);
        assert_eq!(right.x, 1600. - 16. - 52.);
        assert_eq!(right.center().1, 476.);
    }

    #[test]
    fn a_bar_near_an_edge_snaps_to_its_centre_and_near_two_to_the_corner() {
        let monitor = frame_monitor();
        let at = |x: f32, y: f32| Rect::new(x, y, BAR.0, BAR.1);
        // Within 48px of the guide's right edge (1584), away from top and bottom.
        assert_eq!(snap_point(&monitor, &at(1584. - 348. - 40., 450.)), Some(SnapPoint::Right));
        // 49px away: free.
        assert_eq!(snap_point(&monitor, &at(1584. - 348. - 49., 450.)), None);
        // Dragged past the edge still counts.
        assert_eq!(snap_point(&monitor, &at(1500., 450.)), Some(SnapPoint::Right));
        assert_eq!(snap_point(&monitor, &at(700., 936. - 52. - 10.)), Some(SnapPoint::Bottom));
        assert_eq!(snap_point(&monitor, &at(30., 30.)), Some(SnapPoint::TopLeft));
        assert_eq!(snap_point(&monitor, &at(1584. - 348., 936. - 52.)), Some(SnapPoint::BottomRight));
        assert_eq!(snap_point(&monitor, &at(10., 900.)), Some(SnapPoint::BottomLeft));
        assert_eq!(snap_point(&monitor, &at(600., 400.)), None);
    }

    #[test]
    fn only_the_left_and_right_centres_turn_vertical() {
        for point in SnapPoint::ALL {
            let vertical = Placement::Snapped(point).orientation() == Orientation::Vertical;
            assert_eq!(vertical, matches!(point, SnapPoint::Left | SnapPoint::Right), "{point:?}");
        }
        assert_eq!(Placement::Free { x: 1., y: 0.5 }.orientation(), Orientation::Horizontal);
        assert_eq!(SnapPoint::Right.label(), "right edge · vertical");
    }

    #[test]
    fn resolving_a_drag_takes_the_vertical_shape_at_the_side_edges() {
        let monitors = [frame_monitor()];
        let bar = Rect::new(1584. - 348. - 20., 446., BAR.0, BAR.1);
        let target = resolve(&monitors, (1548., 476.), &bar, VERTICAL, true).unwrap();
        assert_eq!(target.placement, Placement::Snapped(SnapPoint::Right));
        assert_eq!(target.rect, Rect::new(1532., 476. - 122.5, 52., 245.));
        // Snapping off: it stays where it was dropped, horizontal.
        let free = resolve(&monitors, (1548., 476.), &bar, VERTICAL, false).unwrap();
        assert!(matches!(free.placement, Placement::Free { .. }));
        assert_eq!((free.rect.x, free.rect.y, free.rect.w), (bar.x, bar.y, BAR.0));
    }

    #[test]
    fn free_placements_round_trip_and_stay_inside() {
        let monitor = frame_monitor();
        let bar = Rect::new(400., 300., BAR.0, BAR.1);
        let placement = free_placement(&monitor, &bar);
        let back = place(&monitor, placement, BAR);
        assert!((back.x - bar.x).abs() < 0.01 && (back.y - bar.y).abs() < 0.01);
        // Dropped half off the screen: pulled back inside the guide.
        let off = free_placement(&monitor, &Rect::new(-200., 980., BAR.0, BAR.1));
        let inside = place(&monitor, off, BAR);
        assert_eq!((inside.x, inside.bottom()), (16., 936.));
    }

    #[test]
    fn monitors_are_found_by_pointer_then_by_distance() {
        let monitors = [frame_monitor(), left_monitor()];
        assert_eq!(monitor_at(&monitors, (800., 500.)), Some(0));
        assert_eq!(monitor_at(&monitors, (-10., 500.)), Some(1));
        // Below the frame's monitor (no screen there): the nearest one.
        assert_eq!(monitor_at(&monitors, (800., 1200.)), Some(0));
        assert_eq!(monitor_at(&monitors, (-100., 2300.)), Some(1));
        assert_eq!(monitor_at(&[], (0., 0.)), None);
    }

    #[test]
    fn margins_and_magnet_scale_with_the_monitor() {
        let monitors = [frame_monitor(), left_monitor()];
        let bar_size = (BAR.0 * 1.5, BAR.1 * 1.5);
        // On the 150% monitor the margin is 24 device pixels and the magnet 72.
        let guide = monitors[1].guide();
        assert_eq!((guide.x, guide.y), (-3840. + 24., 24.));
        let near = Rect::new(guide.x + 70., 1000., bar_size.0, bar_size.1);
        let target = resolve(&monitors, (near.x + 10., near.y + 10.), &near, (78., 360.), true).unwrap();
        assert_eq!(target.monitor, 1);
        assert_eq!(target.placement, Placement::Snapped(SnapPoint::Left));
        assert_eq!(target.rect.x, -3840. + 24.);
        let far = Rect::new(guide.x + 80., 1000., bar_size.0, bar_size.1);
        let free = resolve(&monitors, (far.x, far.y), &far, (78., 360.), true).unwrap();
        assert!(matches!(free.placement, Placement::Free { .. }));
    }

    #[test]
    fn the_window_opens_toward_the_middle_of_the_screen() {
        let monitor = frame_monitor();
        let reach = Reach { width: 400., height: 540., side: 420. };
        let bar = place(&monitor, Placement::Snapped(SnapPoint::BottomRight), BAR);
        let frame = frame(&monitor, &bar, Orientation::Horizontal, reach);
        assert_eq!((frame.side, frame.align), (Side::Up, Align::End));
        // Cards line up with the bar's right edge (the frame's panel and toast).
        assert_eq!(frame.window.right(), bar.right());
        assert_eq!(frame.window.bottom(), bar.bottom());
        assert_eq!(frame.window.w, 400.);
        assert_eq!(frame.window.y, bar.y - 540.);

        let top = place(&monitor, Placement::Snapped(SnapPoint::Top), BAR);
        let frame_top = super::frame(&monitor, &top, Orientation::Horizontal, reach);
        assert_eq!((frame_top.side, frame_top.align), (Side::Down, Align::Center));
        assert_eq!(frame_top.window.center().0, 800.);
        assert_eq!(frame_top.window.y, top.y);

        let right = place(&monitor, Placement::Snapped(SnapPoint::Right), VERTICAL);
        let side = super::frame(&monitor, &right, Orientation::Vertical, reach);
        assert_eq!(side.side, Side::Left);
        assert_eq!(side.window, Rect::new(right.x - 420., 0., 420. + 52., 952.));

        let left = place(&monitor, Placement::Snapped(SnapPoint::Left), VERTICAL);
        assert_eq!(super::frame(&monitor, &left, Orientation::Vertical, reach).side, Side::Right);
    }

    #[test]
    fn cards_stay_inside_the_guide() {
        let monitor = frame_monitor();
        let bar = place(&monitor, Placement::Snapped(SnapPoint::BottomLeft), BAR);
        assert_eq!(card_x(&monitor, &bar, 400., Align::Start), 16.);
        assert_eq!(card_x(&monitor, &bar, 400., Align::Center), 16.);
    }
}
