//! What the agents' chats share: the chat box ([`composer`]), code sent to
//! it ([`code_context`]), the transcript read as turns ([`turns`]), the
//! agents of a run ([`flock`]), guards firing ([`guards`]) and the earlier
//! chats of the project ([`history`]). The agents panel
//! (`panes::agents_panel`) draws a task's chat with them.

pub mod composer;

pub(crate) mod code_context;
pub mod flock;
mod guards;
#[cfg(automation)]
pub(crate) use guards::automation_targets as guard_targets;
pub(crate) use guards::{
    countdown_label as guard_countdown_label, details as guard_details, fallback_details as guard_fallback_details,
    now_unix_ms as guard_now_ms, outcome as guard_outcome, probe as guard_probe, reason as guard_reason,
    render_details_box as render_guard_details, subject as guard_subject,
};
pub(crate) mod history;
pub(crate) mod turns;

use gpui_kit::*;

/// The first non-empty line of `text`.
fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default()
}

/// `text` cut to `max` characters, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> SharedString {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()).into(),
        None => SharedString::from(text.to_string()),
    }
}
