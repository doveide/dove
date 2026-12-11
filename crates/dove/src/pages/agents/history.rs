//! Tasks that ran before: the project's saved chats in `dove.db`. Those no
//! open task shows sit in Done by the day they last changed (today's under
//! Done today, the days before behind "Show 6 earlier tasks"); for the
//! open ones the board takes the same time, so a task dove reopened on
//! start keeps its day. One dove's closing cut off is no past task: the
//! project reopens it when it opens ([`reopen_cut_off`]), and until then
//! its card says where it stopped, not what it came to.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use dove_agent::{Entry, EntryBody, SessionStore};
use dove_llm::{Content, Message};
use gpui_kit::{App, AppContext as _, SharedString, Subscription};

use super::board::CameTo;
use crate::{
    agents::{AgentStore, AgentStoreEvent, Interruption},
    kit::Role,
    panes::agent::history::Chat,
    tasks::Outcome,
};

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
    /// What dove's closing cut off, for a chat that waits for a Resume.
    pub interrupted: Option<Interruption>,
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

    /// What its card says it came to: where dove's closing cut it off, or
    /// its outcome ("Kept · 4 files").
    pub fn label(&self) -> String {
        self.interrupted.map_or_else(|| self.outcome.label(), Interruption::line)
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
        let interrupted = interruption(&store, &chat.id, &entries)?;
        loaded.past.push(past(chat, came, said, interrupted));
    }
    Ok(loaded)
}

/// What dove's closing cut off in chat `id` whose branch is `entries`: its
/// own turn, or agents it had started; `None` when it ended.
fn interruption(store: &SessionStore, id: &str, entries: &[Entry]) -> anyhow::Result<Option<Interruption>> {
    let agents = store.interrupted_agents(id)?;
    Ok((agents > 0 || dove_agent::session::interrupted_turn(entries)).then_some(Interruption { agents }))
}

/// The chats in `store` dove's closing cut off whose folder `keep` takes,
/// with the folder each ran in. Blocking (SQLite): call it off the UI
/// thread.
fn cut_off(store: &SessionStore, keep: impl Fn(&Path) -> bool) -> anyhow::Result<Vec<(Arc<str>, PathBuf)>> {
    let mut found = Vec::new();
    for summary in store.chats(CHAT_LIMIT)? {
        let session = summary.session;
        if keep(&session.cwd) && interruption(store, &session.id, &store.branch(&session.id)?)?.is_some() {
            found.push((session.id, session.cwd));
        }
    }
    Ok(found)
}

/// Every chat in `store` dove's closing cut off, any project's, with the
/// folder it ran in (still there): what waits on you in projects not opened
/// yet ([`crate::projects::unopened`]). Blocking (SQLite): call it off the
/// UI thread.
pub fn cut_off_chats(store: &SessionStore) -> anyhow::Result<Vec<(Arc<str>, PathBuf)>> {
    cut_off(store, Path::is_dir)
}

/// The project at `root` opens: the tasks dove's closing cut off in it go
/// on as tasks again, each in the folder it ran in, as the ones its agents
/// panel kept do (a task started while another project was shown isn't in
/// that panel's layout). Each waits in Needs you with Resume (or goes on by
/// itself, with Resume interrupted tasks on), counted wherever tasks are,
/// whether the board was ever opened or not. A chat a task already shows,
/// or whose folder is gone, is left alone.
pub fn reopen_cut_off(root: PathBuf, cx: &mut App) {
    if root.as_os_str().is_empty() {
        return;
    }
    let read = cx.background_spawn(async move { cut_off(&*dove_agents::native::sessions()?, crate::tasks::in_project(&root)) });
    cx.spawn(async move |cx| match read.await {
        Ok(found) if !found.is_empty() => cx.update(|cx| reopen_once_startable(found, cx)),
        Ok(_) => {}
        Err(error) => log::warn!("reading the project's interrupted tasks failed: {error:#}"),
    })
    .detach();
}

/// Reopen `found` now when an agent can start, else once one can.
fn reopen_once_startable(found: Vec<(Arc<str>, PathBuf)>, cx: &mut App) {
    if reopen(&found, cx) {
        return;
    }
    let waiting: Rc<RefCell<Option<Subscription>>> = Rc::default();
    let held = waiting.clone();
    let store = AgentStore::global(cx);
    *waiting.borrow_mut() = Some(cx.subscribe(&store, move |_, event: &AgentStoreEvent, cx| {
        if matches!(event, AgentStoreEvent::Changed) && reopen(&found, cx) {
            held.borrow_mut().take();
        }
    }));
}

/// Start each of `found` no task shows yet; false while no agent can start.
fn reopen(found: &[(Arc<str>, PathBuf)], cx: &mut App) -> bool {
    let store = AgentStore::global(cx);
    let Some(info) = store.read(cx).startable().cloned() else { return false };
    for (id, cwd) in found {
        if cwd.is_dir() && store.read(cx).session_of_chat(id, cx).is_none() {
            store.update(cx, |store, cx| store.start_restored(&info, cwd.clone(), Some(id.clone()), cx));
        }
    }
    true
}

/// A saved transcript's first prompt (without the project digest opening
/// it), latest compaction notes and last answer.
fn said(entries: &[Entry]) -> (Option<String>, Option<String>, Option<String>) {
    let text = |content: &[Content]| {
        let text: String = content
            .iter()
            .filter_map(|part| match part {
                Content::Text { text, .. } if !dove_agent::prompt::digest::is_digest(text) && !dove_agent::memory::is_memory(text) => {
                    Some(text.as_str())
                }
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

fn past(
    chat: Chat,
    came: CameTo,
    (brief, notes, report): (Option<String>, Option<String>, Option<String>),
    interrupted: Option<Interruption>,
) -> Past {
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
        interrupted,
    }
}

#[cfg(test)]
mod tests {
    use super::Past;
    use crate::{agents::Interruption, tasks::Outcome};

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
            interrupted: None,
        };
        assert!(past.matches("gutter"));
        assert!(past.matches("flickers typing"), "its first prompt");
        assert!(past.matches("150 ms"), "its last answer");
        assert!(past.matches("gutter.rs"), "a file it changed");
        assert!(!past.matches("minimap"));
    }

    /// A task dove's closing cut off says so, not that it kept what its
    /// agents had edited in their own copies.
    #[test]
    fn a_past_task_cut_off_says_so_not_what_it_kept() {
        let mut past = Past {
            id: "c1".into(),
            title: "Make the engine stronger".into(),
            cwd: "/code/chess".into(),
            updated_at: 0,
            outcome: Outcome::of(false, 4, false, false, false),
            roles: Vec::new(),
            brief: None,
            plan: Vec::new(),
            files: Vec::new(),
            notes: None,
            report: None,
            interrupted: None,
        };
        assert_eq!(past.label(), "Kept · 4 files");
        past.interrupted = Some(Interruption { agents: 2 });
        assert_eq!(past.label(), "Interrupted when dove closed, with 2 agents at work");
    }

    #[test]
    fn a_first_prompt_leaves_the_project_digest_out() {
        use dove_agent::{Entry, EntryBody};
        use dove_llm::{Content, Message, UserMessage};
        let text = |text: &str| Content::Text { text: text.into(), text_signature: None };
        let digest = format!("{}\nsrc/\n</project-digest>", dove_agent::prompt::digest::OPEN);
        let opening = Message::User(UserMessage { content: vec![text(&digest), text("Make the engine stronger")], timestamp: 0 });
        let entry = Entry { id: "e1".into(), parent_id: None, seq: 0, created_at: 0, body: EntryBody::Message { message: opening } };
        assert_eq!(super::said(&[entry]).0.as_deref(), Some("Make the engine stronger"));
    }

    /// A project opening finds what dove's closing cut off in it (its own
    /// turn, or an agent still at work), not what ended or another
    /// project's.
    #[test]
    fn a_project_finds_the_tasks_dove_closing_cut_off_in_it() {
        use dove_agent::{
            EntryBody, SessionStore,
            session::context::{TURN_END, TURN_START},
        };
        use dove_llm::{Content, Message, UserMessage};
        let dir = std::env::temp_dir().join(format!("dove-cut-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (project, other) = (dir.join("project"), dir.join("other"));
        for folder in [&project, &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let (project, other) = (std::fs::canonicalize(project).unwrap(), std::fs::canonicalize(other).unwrap());
        let store = SessionStore::open(&dir.join("agent")).unwrap();
        let turn = |kind: &str| EntryBody::Custom { custom_type: kind.into(), data: serde_json::Value::Null };
        let asked = |text: &str| EntryBody::Message {
            message: Message::User(UserMessage { content: vec![Content::Text { text: text.into(), text_signature: None }], timestamp: 0 }),
        };
        let chat = |cwd: &std::path::Path, entries: Vec<EntryBody>| {
            let id = store.create(cwd).unwrap().id;
            for entry in entries {
                store.append(&id, entry).unwrap();
            }
            id
        };
        let cut = chat(&project, vec![turn(TURN_START), asked("build it")]);
        chat(&project, vec![turn(TURN_START), asked("fix it"), turn(TURN_END)]);
        chat(&other, vec![turn(TURN_START), asked("elsewhere")]);
        let found: Vec<_> = super::cut_off(&store, crate::tasks::in_project(&project)).unwrap().into_iter().map(|(id, _)| id).collect();
        assert_eq!(found, [cut]);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
