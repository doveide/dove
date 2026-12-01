//! dove patch (frame sources): what made each window draw. While recording
//! is on ([`record_frame_sources`]), every request that takes a clean window
//! to dirty (a `notify` of an entity it shows, `Window::refresh`,
//! `App::refresh_windows`, an animation frame) is counted under what asked
//! (the notifying entity's type, or the kind of request) and the source line
//! that asked; [`take_frame_sources`] hands them out. A window at rest draws
//! nothing, so whatever shows up here while nothing changes on screen is a
//! leak, named by its line. Off, recording costs one thread-local read.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    panic::Location,
};

use crate::WindowId;

type Key = (WindowId, &'static str, &'static Location<'static>);

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static SOURCES: RefCell<HashMap<Key, u32>> = RefCell::new(HashMap::new());
}

/// One cause of frames: who asked, from where, and how many frames it
/// started since the last [`take_frame_sources`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSource {
    /// The notifying entity's type, or the kind of request
    /// (`"Window::refresh"`, `"animation frame"`, ...).
    pub what: &'static str,
    /// The source line that asked.
    pub at: &'static Location<'static>,
    /// How many times it took the window from clean to dirty.
    pub count: u32,
}

/// Start or stop recording frame sources (on the UI thread). Stopping drops
/// what was recorded.
pub fn record_frame_sources(enabled: bool) {
    ENABLED.with(|on| on.set(enabled));
    if !enabled {
        SOURCES.with(|sources| sources.borrow_mut().clear());
    }
}

pub(crate) fn recording() -> bool {
    ENABLED.with(Cell::get)
}

/// Count `what` at `at` as the cause of a frame of `window`.
pub(crate) fn record(window: WindowId, what: &'static str, at: &'static Location<'static>) {
    if !recording() {
        return;
    }
    SOURCES.with(|sources| *sources.borrow_mut().entry((window, what, at)).or_default() += 1);
}

/// The sources recorded for `window` since the last call, most frequent
/// first; they are forgotten, so two calls bracket an interval.
pub fn take_frame_sources(window: WindowId) -> Vec<FrameSource> {
    SOURCES.with(|sources| {
        let mut taken = Vec::new();
        sources.borrow_mut().retain(|&(id, what, at), &mut count| {
            if id != window {
                return true;
            }
            taken.push(FrameSource { what, at, count });
            false
        });
        taken.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.at.file().cmp(b.at.file()))
                .then_with(|| a.at.line().cmp(&b.at.line()))
        });
        taken
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_only_while_on_and_takes_per_window() {
        let (first, second) = (WindowId::from(1), WindowId::from(2));
        let here = Location::caller();
        record(first, "Off", here);
        record_frame_sources(true);
        record(first, "Blink", here);
        record(first, "Blink", here);
        record(first, "Clock", here);
        record(second, "Dock", here);
        let taken = take_frame_sources(first);
        assert_eq!(
            taken.iter().map(|s| (s.what, s.count)).collect::<Vec<_>>(),
            [("Blink", 2), ("Clock", 1)]
        );
        assert!(take_frame_sources(first).is_empty());
        assert_eq!(take_frame_sources(second).len(), 1);
        record(first, "Blink", here);
        record_frame_sources(false);
        assert!(take_frame_sources(first).is_empty());
    }
}
