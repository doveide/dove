//! The outline around the driven window (`design/agent-tools/computer-use-
//! driving.png`): clay, with a glow, and a label above it saying what the
//! agent does; Flock's cursor with its name tag where the agent points
//! (it glides there, then ripples on a click). Before the agent starts, the
//! heads-up's dashed outline (`computer-use-heads-up.png`): "Flock will use
//! this window"; Show flashes it.
//!
//! Its window lies over the driven one, takes no input and never the focus
//! ([`crate::desktop_dock::platform::input_transparent`]); it draws only while something
//! moves.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::place::{PAD_SIDE, PAD_TOP};
use crate::{motion, theme::tokens};

/// How far the outline sits outside the window's frame, and its corners.
const OUTSET: f32 = 7.;
const RADIUS: f32 = 12.;
/// The label (as wide as its text): its height and its gap to the outline.
const LABEL_HEIGHT: f32 = 22.;
const LABEL_GAP: f32 = 6.;
/// The cursor's glide and the click's ripple.
const GLIDE: Duration = Duration::from_millis(260);
const RIPPLE: Duration = Duration::from_millis(420);
const RIPPLE_REACH: f32 = 26.;
/// Show's flash: three blinks.
const FLASH: Duration = Duration::from_millis(900);
const FLASH_BLINKS: f32 = 3.;

/// What the outline says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Before the agent starts: dashed, "Flock will use this window".
    HeadsUp,
    /// While it drives: solid, glowing.
    Driving,
}

/// The cursor's glide from one point to the next, and its last click.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Glide {
    from: (f32, f32),
    to: (f32, f32),
    started: Instant,
    clicks: u32,
    /// When the ripple of the latest click starts (after the glide).
    ripple: Option<Instant>,
}

/// Ease-out cubic.
fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// Where a glide is at `now` taking `glide` long, and whether it still moves.
fn glide_at(glide: &Glide, now: Instant, length: Duration) -> ((f32, f32), bool) {
    if length.is_zero() {
        return (glide.to, false);
    }
    let t = now.saturating_duration_since(glide.started).as_secs_f32() / length.as_secs_f32();
    let e = ease_out(t);
    let at = (glide.from.0 + (glide.to.0 - glide.from.0) * e, glide.from.1 + (glide.to.1 - glide.from.1) * e);
    (at, t < 1.)
}

/// The ripple's progress at `now` (0..1), `None` before it starts or after.
fn ripple_at(start: Instant, now: Instant, length: Duration) -> Option<f32> {
    if length.is_zero() || now < start {
        return None;
    }
    let t = (now - start).as_secs_f32() / length.as_secs_f32();
    (t < 1.).then_some(t)
}

/// The outline's opacity `elapsed` into Show's flash (1 after it).
fn flash_opacity(elapsed: Duration, length: Duration) -> f32 {
    if length.is_zero() || elapsed >= length {
        return 1.;
    }
    let t = elapsed.as_secs_f32() / length.as_secs_f32();
    0.25 + 0.75 * (t * FLASH_BLINKS * std::f32::consts::PI).cos().abs()
}

/// The overlay's view.
pub struct DriveOverlay {
    pub mode: Mode,
    /// The driven window's frame size, logical pixels (it sits at
    /// [`PAD_SIDE`], [`PAD_TOP`] in this window).
    pub frame: (f32, f32),
    /// The label's text.
    pub label: SharedString,
    /// The label goes inside the outline (the window's top is at the top
    /// of its monitor: above it would be off screen).
    pub label_inside: bool,
    /// The cursor's tag.
    pub name: SharedString,
    glide: Option<Glide>,
    flash: Option<Instant>,
}

impl DriveOverlay {
    pub fn new(mode: Mode, frame: (f32, f32)) -> Self {
        Self {
            mode,
            frame,
            label: SharedString::default(),
            label_inside: false,
            name: "Flock".into(),
            glide: None,
            flash: None,
        }
    }

    /// The agent points at `at` (logical pixels of the driven window's
    /// frame) having clicked `clicks` times there in this op so far.
    pub fn point(&mut self, at: (f32, f32), clicks: u32, cx: &mut Context<Self>) {
        let now = Instant::now();
        let at = (at.0 + PAD_SIDE, at.1 + PAD_TOP);
        let length = motion::duration(GLIDE, cx);
        let glide = match self.glide {
            Some(glide) if glide.to == at && glide.clicks == clicks => return,
            Some(glide) if glide.to == at => Glide { clicks, ripple: Some(now.max(glide.started + length)), ..glide },
            Some(glide) => {
                let (from, _) = glide_at(&glide, now, length);
                Glide { from, to: at, started: now, clicks, ripple: (clicks > glide.clicks).then_some(now + length) }
            },
            // The first point: the cursor appears there.
            None => Glide { from: at, to: at, started: now, clicks, ripple: (clicks > 0).then_some(now) },
        };
        self.glide = Some(glide);
        cx.notify();
    }

    /// A new op: its clicks count from zero again.
    pub fn new_op(&mut self) {
        if let Some(glide) = &mut self.glide {
            glide.clicks = 0;
        }
    }

    /// Show: blink the outline.
    pub fn flash(&mut self, cx: &mut Context<Self>) {
        self.flash = Some(Instant::now());
        cx.notify();
    }
}

/// Flock's pointer: the arrow, filled in clay with a dark edge.
fn arrow(fill: Hsla, edge: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let o = bounds.origin;
            let at = |x: f32, y: f32| point(o.x + px(x), o.y + px(y));
            let outline = [at(1., 1.), at(1., 18.), at(5.5, 14.), at(8.5, 21.), at(11.5, 19.8), at(8.6, 13.), at(14.5, 13.)];
            let mut shape = PathBuilder::fill();
            shape.move_to(outline[0]);
            for corner in &outline[1..] {
                shape.line_to(*corner);
            }
            shape.close();
            if let Ok(path) = shape.build() {
                window.paint_path(path, fill);
            }
            let mut stroke = PathBuilder::stroke(px(1.2));
            stroke.move_to(outline[0]);
            for corner in &outline[1..] {
                stroke.line_to(*corner);
            }
            stroke.close();
            if let Ok(path) = stroke.build() {
                window.paint_path(path, edge);
            }
        },
    )
    .size(px(22.))
}

impl Render for DriveOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let now = Instant::now();
        let mut moving = false;

        let opacity = match self.flash {
            Some(started) => {
                let length = motion::duration(FLASH, cx);
                let elapsed = now.saturating_duration_since(started);
                if elapsed >= length {
                    self.flash = None;
                    1.
                } else {
                    moving = true;
                    flash_opacity(elapsed, length)
                }
            },
            None => 1.,
        };

        let (w, h) = (self.frame.0 + 2. * OUTSET, self.frame.1 + 2. * OUTSET);
        let (left, top) = (PAD_SIDE - OUTSET, PAD_TOP - OUTSET);
        let outline = div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(w))
            .h(px(h))
            .rounded(px(RADIUS))
            .opacity(opacity)
            .map(|outline| match self.mode {
                Mode::HeadsUp => outline.border(px(1.5)).border_dashed().border_color(t.accent),
                // The glow only where a drop shadow stays outside its element
                // (DirectX): Metal and wgpu would fill the driven window
                // with it.
                Mode::Driving => outline.border_2().border_color(t.accent).when(cfg!(windows), |outline| {
                    outline.shadow(vec![BoxShadow {
                        color: t.accent.opacity(0.45),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(16.),
                        spread_radius: px(1.),
                        inset: false,
                    }])
                }),
            });

        let label_top = if self.label_inside { top + 8. } else { top - LABEL_GAP - LABEL_HEIGHT };
        let label_left = if self.label_inside { left + 8. } else { left };
        let lead = match self.mode {
            Mode::HeadsUp => Icon::new(IconName::Sparkles).size(px(12.)).text_color(t.on_primary).into_any_element(),
            Mode::Driving => div().size(px(5.)).rounded_full().bg(t.on_primary).into_any_element(),
        };
        let label = h_flex()
            .absolute()
            .left(px(label_left))
            .top(px(label_top))
            .h(px(LABEL_HEIGHT))
            .px(px(8.))
            .gap(px(6.))
            .rounded(px(6.))
            .bg(t.accent)
            .opacity(opacity)
            .child(lead)
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.on_primary)
                    .whitespace_nowrap()
                    .child(self.label.clone()),
            );

        let cursor = self.glide.as_ref().map(|glide| {
            let length = motion::duration(GLIDE, cx);
            let ((x, y), glides) = glide_at(glide, now, length);
            moving |= glides;
            let ripple = glide.ripple.and_then(|start| {
                let progress = ripple_at(start, now, motion::duration(RIPPLE, cx));
                if progress.is_some() || now < start {
                    moving = true;
                }
                progress
            });
            let reach = ripple.map(|p| 6. + RIPPLE_REACH * ease_out(p));
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .children(ripple.zip(reach).map(|(p, reach)| {
                    div()
                        .absolute()
                        .left(px(-reach))
                        .top(px(-reach))
                        .size(px(reach * 2.))
                        .rounded_full()
                        .border_2()
                        .border_color(t.accent.opacity(1. - p))
                }))
                .child(div().absolute().left(px(-1.)).top(px(-1.)).child(arrow(t.accent, t.on_primary)))
                .child(
                    div()
                        .absolute()
                        .left(px(16.))
                        .top(px(18.))
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .bg(t.accent)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.on_primary)
                        .whitespace_nowrap()
                        .child(self.name.clone()),
                )
        });

        if moving {
            window.request_animation_frame();
        }
        div().size_full().relative().child(outline).child(label).children(cursor)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_cursor_glides_and_lands() {
        let started = Instant::now();
        let glide = Glide { from: (0., 0.), to: (100., 50.), started, clicks: 0, ripple: None };
        assert_eq!(glide_at(&glide, started, GLIDE), ((0., 0.), true));
        let ((x, y), moving) = glide_at(&glide, started + GLIDE / 2, GLIDE);
        assert!(moving && x > 50. && x < 100. && (y - x / 2.).abs() < 0.01, "eased past halfway: {x},{y}");
        assert_eq!(glide_at(&glide, started + GLIDE, GLIDE), ((100., 50.), false));
        // Reduced motion: it is there at once.
        assert_eq!(glide_at(&glide, started, Duration::ZERO), ((100., 50.), false));
    }

    #[test]
    fn a_ripple_runs_once_after_it_starts() {
        let start = Instant::now() + Duration::from_millis(100);
        assert_eq!(ripple_at(start, start - Duration::from_millis(50), RIPPLE), None);
        assert_eq!(ripple_at(start, start, RIPPLE), Some(0.));
        assert!(ripple_at(start, start + RIPPLE / 2, RIPPLE).is_some_and(|p| (p - 0.5).abs() < 0.01));
        assert_eq!(ripple_at(start, start + RIPPLE, RIPPLE), None);
        assert_eq!(ripple_at(start, start, Duration::ZERO), None, "none under reduced motion");
    }

    #[test]
    fn show_blinks_the_outline_then_leaves_it() {
        assert_eq!(flash_opacity(Duration::ZERO, FLASH), 1.);
        let dim = flash_opacity(FLASH / 6, FLASH);
        assert!(dim < 0.3, "half a blink in: {dim}");
        assert_eq!(flash_opacity(FLASH, FLASH), 1.);
        assert_eq!(flash_opacity(Duration::from_millis(10), Duration::ZERO), 1.);
    }
}
