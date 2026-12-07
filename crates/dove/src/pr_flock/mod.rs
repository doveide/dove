//! Flock on pull requests (`design/app/pr-3-flock.png`):
//!
//! - [`sheet`]: Open pull request (Ctrl K "Open pull request…", the Pull
//!   requests block's New), its description written from the branch's
//!   commits or, given a run's facts, by [`describe`].
//! - [`run`] and [`jobs`]: ask agents to address a PR's review (the Pull
//!   requests block's F, the PR header's button): every unresolved thread is
//!   one job for a worker on the PR's branch, checked out in a worktree of
//!   dove's own so the user's checkout never changes; each finished job is
//!   committed, pushed to the PR's branch and answered on its thread. The
//!   run is a task like any other ("Address review on #N").

pub mod describe;
pub mod jobs;
pub mod run;
pub mod sheet;

use gpui_kit::App;

/// The sheet's keys and layer. Call once at startup, before the first
/// window.
pub fn init(cx: &mut App) {
    sheet::init(cx);
}
