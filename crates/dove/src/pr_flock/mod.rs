//! Flock on pull requests (`design/app/pr-3-flock.png`):
//!
//! - [`sheet`]: Open pull request, after a Flock run (the Flock card's
//!   Open PR, the description written from the run by [`describe`]), from
//!   the Git panel, the inbox's New and the palette.
//! - [`run`] and [`jobs`]: Ask Flock to address a PR's review (the inbox's
//!   F, the PR header's button): every unresolved thread is one job for a
//!   worker on the PR's branch, checked out in a worktree of dove's own so
//!   the user's checkout never changes; each finished job is committed,
//!   pushed to the PR's branch and answered on its thread. The agent block
//!   draws the run's card (`panes::agent::review`).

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
