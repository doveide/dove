//! The test explorer: [`explorer::TestsPanel`] lists every test of the
//! workspace folder (project › package › module › test) for whatever runners
//! its projects use, with live status while they run; [`detail::TestDetailPanel`]
//! shows one test's result (the assertion's expected and actual values, where
//! it failed, its captured output) or a project's run log.
//!
//! The runners, their discovery and their output parsers live in
//! `dove_tests`; [`store::TestStore`] holds what they report.

pub mod debug;
pub mod detail;
pub mod explorer;
mod form;
pub mod format;
pub mod store;

use std::path::Path;

use dove_tests::{Kind, tree::State};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use crate::{kit::spinner, panes::file_icon, theme::Tokens};

pub use store::{failed_count, file_saved, is_running, store};

/// The icon of a test's (or group's) state, `size` square.
pub(crate) fn status_icon(state: State, size: f32, t: &Tokens) -> AnyElement {
    let (name, color) = match state {
        State::Passed => (IconName::CircleCheck, t.status_done),
        State::Failed => (IconName::CircleX, t.danger),
        State::Skipped => (IconName::CircleDashed, t.text_muted),
        State::NotRun => (IconName::Circle, t.line_number),
        State::Queued => (IconName::CircleDashed, t.accent),
        State::Running => return spinner(size, t.accent).into_any_element(),
    };
    div().flex_none().child(Icon::new(name).size(px(size)).text_color(color)).into_any_element()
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
