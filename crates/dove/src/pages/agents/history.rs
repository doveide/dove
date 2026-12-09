//! Tasks that ran before: the project's saved chats in `dove.db`. Those no
//! open task shows sit in Done by the day they last changed (today's under
//! Done today, the days before behind "Show 6 earlier tasks"); for the
//! open ones the board takes the same time, so a task dove reopened on
//! start keeps its day.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agent::{Entry, EntryBody};
use dove_llm::{Content, Message};
use gpui_kit::SharedString;

use super::board::CameTo;
use crate::{kit::Role, panes::agent::history::Chat, tasks::Outcome};

/// The most chats read: a project's history, not every chat ever.
const CHAT_LIMIT: usize = 300;

/// A task that ran before, as its done card shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    /// Its chat's id in `dove.db`.
    pub id: Arc<str>,
    pub title: SharedString,
    pub cwd: PathBuf,
    /// Unix milliseconds of its last change.
    pub updated_at: i64,
    pub outcome: Outcome,
    /// The agents' roles, in the order they started; AI's for an answer.
    pub roles: Vec<Role>,
    /// What a follow-up carries: its first prompt, its plan, the files it
    /// changed, its latest compaction notes and its last answer.
    pub brief: Option<String>,
    pub plan: Vec<(String, bool)>,
    pub files: Vec<String>,
    pub notes: Option<String>,
    pub report: Option<String>,
}

impl Past {
    /// Whether every word of `query` is in its title, its chat (its first
    /// prompt, latest notes and last answer) or the files it changed, as
    /// the board's search says it looks.
    pub fn matches(&self, query: &str) -> bool {
        let haystack = [Some(self.title.as_ref()), self.brief.as_deref(), self.notes.as_deref(), self.report.as_deref()]
            .into_iter()
            .flatten()
            .chain(self.files.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();
        query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
    }
}

/// The project's chats as read: the ones to show as past tasks (newest
/// first) and every chat's last change, by id.
#[derive(Default)]
pub struct Loaded {
    pub past: Vec<Past>,
    pub times: HashMap<Arc<str>, Times>,
}

/// When a chat was created and last changed (Unix ms): an open task's
/// age and day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Times {
    pub created: i64,
    pub updated: i64,
}

/// Read the chats of the project at `root` (it or a folder inside it, or
/// its task worktrees). `known` are the tasks read before: one that didn't
/// change since is not read again. Blocking (SQLite): call it off the UI
/// thread.
pub fn load(root: &Path, known: &[Past]) -> anyhow::Result<Loaded> {
    let store = dove_agents::native::sessions()?;
    let ours = crate::tasks::in_project(root);
    let mut loaded = Loaded::default();
    for summary in store.chats(CHAT_LIMIT)? {
        if !ours(&summary.session.cwd) {
            continue;
        }
        loaded.times.insert(summary.session.id.clone(), Times { created: summary.session.created_at, updated: summary.session.updated_at });
        if let Some(past) = known.iter().find(|past| past.id == summary.session.id && past.updated_at == summary.session.updated_at) {
            loaded.past.push(past.clone());
            continue;
        }
        let chat = Chat::new(summary);
        let entries = store.branch(&chat.id)?;
        let mut came = came_to(&entries);
        // Its agents' edits are in their own transcripts.
        for (name, _) in &came.agents {
            let Ok(items) = dove_agents::native::worker_transcript(&chat.id, name) else { continue };
            for (item, _) in items {
                if let dove_agents::Item::Tool(call) = item
                    && call.status == dove_agents::ToolStatus::Done
                    && matches!(call.kind, dove_agents::ToolKind::Edit | dove_agents::ToolKind::Delete | dove_agents::ToolKind::Move)
                {
                    for path in call.locations {
                        let path = path.strip_prefix(&chat.cwd).map(Path::to_path_buf).unwrap_or(path);
                        came.files.insert(path.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        let said = said(&entries);
        loaded.past.push(past(chat, came, said));
    }
    Ok(loaded)
}

/// A saved transcript's first prompt, latest compaction notes and last
/// answer.
fn said(entries: &[Entry]) -> (Option<String>, Option<String>, Option<String>) {
    let text = |content: &[Content]| {
        let text: String = content
            .iter()
            .filter_map(|part| match part {
                Content::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        Some(text).filter(|text| !text.trim().is_empty())
    };
    let brief = entries.iter().find_map(|entry| match &entry.body {
        EntryBody::Message { message: Message::User(message) } => text(&message.content),
        _ => None,
    });
    let notes = entries.iter().rev().find_map(|entry| match &entry.body {
        EntryBody::Compaction { summary, .. } => Some(summary.clone()),
        _ => None,
    });
    let report = entries.iter().rev().find_map(|entry| match &entry.body {
        EntryBody::Message { message: Message::Assistant(message) } => text(&message.content),
        _ => None,
    });
    (brief, notes, report)
}

/// What the calls of a saved transcript came to.
fn came_to(entries: &[Entry]) -> CameTo {
    let failed: Vec<&str> = entries
        .iter()
        .filter_map(|entry| match &entry.body {
            EntryBody::Message { message: Message::ToolResult(result) } if result.is_error => Some(result.tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    let mut came = CameTo::default();
    for entry in entries {
        if let EntryBody::Message { message: Message::Assistant(message) } = &entry.body {
            for content in &message.content {
                if let Content::ToolCall { id, name, arguments, .. } = content {
                    came.call(name, arguments, !failed.contains(&id.as_str()));
                }
            }
        }
    }
    came
}

fn past(chat: Chat, came: CameTo, (brief, notes, report): (Option<String>, Option<String>, Option<String>)) -> Past {
    let mut roles = Vec::new();
    for (_, kind) in &came.agents {
        let role = Role::of_agent(kind);
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    let answer = roles.is_empty() && came.files.is_empty();
    if answer {
        roles.push(Role::Ai);
    }
    Past {
        id: chat.id,
        title: chat.title,
        cwd: chat.cwd,
        updated_at: chat.updated_at,
        outcome: Outcome::of(answer, came.files.len(), false, false, false),
        roles,
        brief,
        plan: came.plan,
        files: came.files.into_iter().collect(),
        notes,
        report,
    }
}

#[cfg(test)]
mod tests {
    use super::Past;
    use crate::tasks::Outcome;

    #[test]
    fn a_past_task_is_found_by_its_chat_and_files_not_only_its_title() {
        let past = Past {
            id: "c1".into(),
            title: "gutter debounce".into(),
            cwd: "/code/dove".into(),
            updated_at: 0,
            outcome: Outcome::of(false, 1, false, false, false),
            roles: Vec::new(),
            brief: Some("The gutter flickers while typing".into()),
            plan: Vec::new(),
            files: vec!["crates/dove-git/src/gutter.rs".into()],
            notes: None,
            report: Some("Debounced the diff by 150 ms".into()),
        };
        assert!(past.matches("gutter"));
        assert!(past.matches("flickers typing"), "its first prompt");
        assert!(past.matches("150 ms"), "its last answer");
        assert!(past.matches("gutter.rs"), "a file it changed");
        assert!(!past.matches("minimap"));
    }
}
