//! The test explorer: [`explorer::TestsPanel`] lists every test of the
//! workspace folder (project › package › module › test) for whatever runners
//! its projects use, with live status while they run; [`detail::TestDetailPanel`]
//! shows one test's result (the assertion's expected and actual values, where
//! it failed, its captured output) or a project's run log.
//!
//! The runners, their discovery and their output parsers live in
//! `dove_tests`; [`store::TestStore`] holds what they report.

mod debug;
pub mod detail;
pub mod explorer;
mod form;
pub mod format;
pub mod store;

use std::{path::Path, time::Duration};

use dove_tests::{Kind, tree::State};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::*;

use crate::{motion, panes::file_icon, theme::Tokens};

pub use store::{failed_count, file_saved, is_running, store};

/// How long the running spinner takes to turn once (before the pace).
const SPIN: Duration = Duration::from_millis(900);

/// The icon of a test's (or group's) state, `size` square.
pub(crate) fn status_icon(id: impl Into<ElementId>, state: State, size: f32, t: &Tokens, cx: &App) -> AnyElement {
    let (name, color) = match state {
        State::Passed => (IconName::CircleCheck, t.status_done),
        State::Failed => (IconName::CircleX, t.danger),
        State::Skipped => (IconName::CircleDashed, t.text_muted),
        State::NotRun => (IconName::Circle, t.line_number),
        State::Queued => (IconName::CircleDashed, t.accent),
        State::Running => (IconName::LoaderCircle, t.accent),
    };
    let icon = Icon::new(name).size(px(size)).text_color(color);
    if state != State::Running {
        return div().flex_none().child(icon).into_any_element();
    }
    let period = motion::duration(SPIN, cx);
    if period.is_zero() {
        return div().flex_none().child(icon).into_any_element();
    }
    div()
        .flex_none()
        .child(icon.with_animation(id, Animation::new(period).repeat(), |icon, t| {
            icon.rotate(radians(t * std::f32::consts::TAU))
        }))
        .into_any_element()
}

/// What the workspace's chips and top strip show of the tests: whether they
/// run, how many failed, the run's progress and whether watch mode is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    pub running: bool,
    pub failed: usize,
    pub progress: Option<(u32, u32)>,
    pub watching: bool,
}

/// The tests' [`Signals`] now.
pub fn signals(cx: &App) -> Signals {
    store::read_store(cx).map_or_else(Signals::default, |store| Signals {
        running: store.is_running(),
        failed: store.counts().failed as usize,
        progress: store.progress(),
        watching: store.watch,
    })
}

/// The top strip's watch pill while watch mode is on: an eye and the
/// runners being watched ("cargo test · go test · ctest"); clicking it
/// turns watch mode off.
pub fn watch_pill(t: &Tokens, cx: &App) -> Option<AnyElement> {
    let store = store::read_store(cx).filter(|store| store.watch)?;
    let labels = store.runner_labels();
    let label = SharedString::from(if labels.is_empty() { "tests".to_owned() } else { labels });
    Some(
        h_flex()
            .id("tests-watch-pill")
            .flex_none()
            .gap(px(6.))
            .px(px(10.))
            .py(px(3.))
            .rounded(px(20.))
            .bg(t.pill_bg)
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .text_size(px(12.5))
            .text_color(t.text_secondary)
            .child(Icon::new(IconName::Eye).size(px(14.)).text_color(t.text_secondary))
            .child(label)
            .tooltip(|window, cx| Tooltip::new("Watching: saving a file reruns its tests. Click to stop watching").build(window, cx))
            .on_click(|_, _, cx| {
                let store = store::store(cx);
                store.update(cx, |store, cx| store.set_watch(false, cx));
            })
            .into_any_element(),
    )
}

/// The icon of a runner's projects: its language's file icon.
pub(crate) fn kind_icon(kind: Kind, t: &Tokens) -> Icon {
    let sample = match kind {
        Kind::Cargo => "lib.rs",
        Kind::Go => "main.go",
        Kind::CTest => "CMakeLists.txt",
        Kind::Pytest => "test.py",
        Kind::Vitest | Kind::Jest | Kind::NodeTest => "test.js",
        Kind::Dotnet => "Tests.cs",
        Kind::Custom => return Icon::new(IconName::SquareTerminal).text_color(t.text_muted),
    };
    file_icon(Path::new(sample), t.text_muted, t)
}
