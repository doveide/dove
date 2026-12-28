//! The shared preference for holding isolated changes for review.

use dove_agent::isolation::{self, MergeMode};
use gpui_kit::{App, Window};

use crate::{project::NoticeLevel, workspace::notify};

/// The switch for Flock's `isolation.merge` setting.
pub(crate) const HOLD_REVIEW: &str = "Hold isolated changes for review";

/// Whether isolated workers' changes wait for review (`isolation.merge:
/// review` in the agents' `config.json`).
pub(crate) fn holding_for_review() -> bool {
    dove_agents::native::agent_dir().is_some_and(|dir| isolation::default_merge(&dir) == MergeMode::Review)
}

/// Save whether isolated workers' changes wait for review, saying so when
/// it can't be saved.
pub(crate) fn save_hold_review(hold: bool, window: &mut Window, cx: &mut App) {
    let Some(agent_dir) = dove_agents::native::agent_dir() else {
        notify(window, cx, NoticeLevel::Error, "No configuration folder for Flock's review setting");
        return;
    };
    let mode = if hold { MergeMode::Review } else { MergeMode::Patch };
    if let Err(error) = isolation::set_default_merge(&agent_dir, mode) {
        notify(window, cx, NoticeLevel::Error, format!("Couldn't save the review setting: {error:#}"));
    }
}
