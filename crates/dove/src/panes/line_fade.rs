//! Line backgrounds that fade: a [`LineBackgroundCollection`] whose fills
//! fade in when they appear, fade out when they go and blend when their
//! colour changes, at the Motion pace (instantly under reduced motion).
//!
//! Each step re-sets the collection with eased colours; the editor tracks
//! the ranges through edits as it does for any line background.

use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::component::input::{LineBackground, LineBackgroundCollection};
use gpui_kit::*;

use super::{HOVER_EASE, SELECT_EASE, mix};
use crate::motion;

/// Between two steps of a fade (about a frame).
const STEP: Duration = Duration::from_millis(16);

/// A line background collection whose fills fade. Clones share it.
#[derive(Clone)]
pub(crate) struct LineFade {
    state: Rc<RefCell<State>>,
}

struct State {
    collection: LineBackgroundCollection,
    lines: Vec<Line>,
    /// A task is stepping the fades.
    running: bool,
    /// The owner let go: once every fill has faded out the collection is
    /// released, and nothing more is shown.
    disposed: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    range: Range<usize>,
    from: Hsla,
    to: Hsla,
    started: Instant,
    duration: Duration,
    /// Fading out: dropped once gone.
    leaving: bool,
}

impl Line {
    fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.;
        }
        (now.saturating_duration_since(self.started).as_secs_f32() / self.duration.as_secs_f32()).min(1.)
    }

    fn color(&self, now: Instant) -> Hsla {
        mix(self.from, self.to, ease_in_out(self.progress(now)))
    }

    fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.
    }
}

/// How long fills take: appearing and going like a selection, a change of
/// colour (the band in focus) like a hover.
#[derive(Clone, Copy, Debug)]
struct Timing {
    fade: Duration,
    retint: Duration,
}

impl LineFade {
    pub(crate) fn new(collection: LineBackgroundCollection) -> Self {
        Self {
            state: Rc::new(RefCell::new(State {
                collection,
                lines: Vec::new(),
                running: false,
                disposed: false,
            })),
        }
    }

    /// Show `backgrounds`: new lines fade in, lines left out fade out, and
    /// lines whose colour changed blend to it.
    pub(crate) fn set(&self, backgrounds: Vec<LineBackground>, cx: &mut App) {
        let timing = Timing {
            fade: motion::duration(SELECT_EASE, cx),
            retint: motion::duration(HOVER_EASE, cx),
        };
        let ranges = self.state.borrow().collection.get_ranges(cx);
        {
            let mut state = self.state.borrow_mut();
            if state.disposed {
                return;
            }
            // Where the editor moved the lines since (edits shift them).
            if ranges.len() == state.lines.len() {
                for (line, range) in state.lines.iter_mut().zip(ranges) {
                    line.range = range;
                }
            }
            state.lines = retarget(std::mem::take(&mut state.lines), backgrounds, Instant::now(), timing);
        }
        self.step(cx);
    }

    /// Fade every line out, then release the collection. Later calls do
    /// nothing.
    pub(crate) fn dispose(&self, cx: &mut App) {
        self.set(Vec::new(), cx);
        self.state.borrow_mut().disposed = true;
        self.step(cx);
    }

    /// Draw the fades as they are now; start the task stepping them while
    /// any is under way.
    fn step(&self, cx: &mut App) {
        if self.draw(cx) && !self.state.borrow().running {
            self.state.borrow_mut().running = true;
            let fade = self.clone();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(STEP).await;
                    if !cx.update(|cx| fade.draw(cx)) {
                        break;
                    }
                }
                fade.state.borrow_mut().running = false;
            })
            .detach();
        }
    }

    /// Put the current colours in the editor. Returns whether a fade is
    /// still under way.
    fn draw(&self, cx: &mut App) -> bool {
        let (collection, backgrounds, animating, release) = {
            let mut state = self.state.borrow_mut();
            let now = Instant::now();
            state.lines.retain(|line| !(line.leaving && line.done(now)));
            let animating = state.lines.iter().any(|line| !line.done(now));
            let backgrounds: Vec<LineBackground> = state
                .lines
                .iter()
                .map(|line| LineBackground::new(line.range.clone(), line.color(now)))
                .collect();
            let release = state.disposed && state.lines.is_empty();
            (state.collection.clone(), backgrounds, animating, release)
        };
        // Not borrowed: the editor's observers may set this again.
        if release {
            collection.dispose(cx);
        } else {
            collection.set(backgrounds, cx);
        }
        animating
    }
}

/// The lines after asking for `backgrounds` at `now`, given the current ones.
fn retarget(current: Vec<Line>, backgrounds: Vec<LineBackground>, now: Instant, timing: Timing) -> Vec<Line> {
    let mut by_start: HashMap<usize, Line> = current.into_iter().map(|line| (line.range.start, line)).collect();
    let mut shown = Vec::with_capacity(backgrounds.len());
    for background in backgrounds {
        let range = background.range().clone();
        let to = background.color();
        let line = match by_start.remove(&range.start) {
            // Already on its way there.
            Some(line) if !line.leaving && line.to == to => Line { range, ..line },
            // A shown line changes colour; a leaving one comes back.
            Some(line) => Line {
                range,
                from: line.color(now),
                to,
                started: now,
                duration: if line.leaving { timing.fade } else { timing.retint },
                leaving: false,
            },
            None => Line {
                range,
                from: transparent(to),
                to,
                started: now,
                duration: timing.fade,
                leaving: false,
            },
        };
        shown.push(line);
    }
    // Lines no longer asked for fade out, under the others.
    let mut leaving: Vec<Line> = by_start
        .into_values()
        .map(|line| {
            if line.leaving {
                return line;
            }
            let from = line.color(now);
            Line {
                from,
                to: transparent(from),
                started: now,
                duration: timing.fade,
                leaving: true,
                ..line
            }
        })
        .collect();
    leaving.sort_by_key(|line| line.range.start);
    leaving.extend(shown);
    leaving
}

/// `color` with no opacity, so fading to or from it changes only that.
fn transparent(color: Hsla) -> Hsla {
    Hsla { a: 0., ..color }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const TIMING: Timing = Timing {
        fade: Duration::from_millis(100),
        retint: Duration::from_millis(60),
    };

    fn color(h: f32, a: f32) -> Hsla {
        Hsla { h, s: 0.5, l: 0.5, a }
    }

    #[test]
    fn new_lines_fade_in_and_dropped_lines_fade_out() {
        let start = Instant::now();
        let fade = TIMING.fade;
        let a = color(0.1, 0.2);
        let b = color(0.6, 0.2);
        let lines = retarget(Vec::new(), vec![LineBackground::new(0..5, a)], start, TIMING);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].color(start).a, 0., "starts transparent");
        assert_eq!(lines[0].color(start + fade), a, "ends at its colour");

        // Halfway, line 0 is dropped and line 6 is asked for.
        let mid = start + fade / 2;
        let shown = lines[0].color(mid);
        assert!(shown.a > 0. && shown.a < a.a);
        let lines = retarget(lines, vec![LineBackground::new(6..9, b)], mid, TIMING);
        assert_eq!(lines.len(), 2);
        let (gone, new) = (&lines[0], &lines[1]);
        assert!(gone.leaving && !new.leaving, "the leaving line draws underneath");
        assert_eq!(gone.color(mid), shown, "no jump where the fade turns round");
        assert_eq!(gone.color(mid + fade).a, 0.);
        assert!(gone.done(mid + fade));

        // Asking again for the same colour keeps the fade under way.
        let again = retarget(lines.clone(), vec![LineBackground::new(6..9, b)], mid + fade / 4, TIMING);
        assert_eq!(again.iter().find(|line| !line.leaving), Some(new));
    }

    #[test]
    fn a_change_of_colour_blends_at_the_hover_pace() {
        let start = Instant::now();
        let (a, b) = (color(0.1, 0.2), color(0.1, 0.4));
        let lines = retarget(Vec::new(), vec![LineBackground::new(0..5, a)], start, TIMING);
        let later = start + TIMING.fade;
        let lines = retarget(lines, vec![LineBackground::new(0..5, b)], later, TIMING);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].color(later), a, "starts where it was");
        assert_eq!(lines[0].duration, TIMING.retint);
        assert_eq!(lines[0].color(later + TIMING.retint), b);
    }

    #[test]
    fn no_motion_is_instant() {
        let now = Instant::now();
        let instant = Timing {
            fade: Duration::ZERO,
            retint: Duration::ZERO,
        };
        let a = color(0.1, 0.2);
        let lines = retarget(Vec::new(), vec![LineBackground::new(0..5, a)], now, instant);
        assert_eq!(lines[0].color(now), a);
        let lines = retarget(lines, Vec::new(), now, instant);
        assert!(lines.iter().all(|line| line.leaving && line.done(now)));
    }
}
