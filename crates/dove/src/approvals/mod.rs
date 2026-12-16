//! An agent asking permission, wherever it is answered (frame "Code view ·
//! an agent asks permission", sheet "Agent asks permission · every kind of
//! request"): the card that says what it wants, why in its own words and
//! what it would change, with the answers its kind takes (Deny and say
//! why, Always allow at a width you pick, Allow once, Install without
//! scripts, See the changes, Push and open PR); the toast that says which
//! rule Always allow added, with Undo; and, in the chat, what came of a
//! request you said no to or a Never rule stopped.
//!
//! The runtime describes each request (`dove_agent::permissions::request`);
//! rules go to `dove_agent::permissions::rules`' files, which every agent
//! reads before its next call.

mod ask;
mod binary;
mod card;
mod chat;
mod needs;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent::permissions::rules::{self, Effect, Rule, Target};
use dove_agents::{Approval, PermissionRequest, RequestKind};
use gpui_kit::component::input::TextareaState;
use gpui_kit::*;
use serde_json::json;

pub use ask::card as ask_card;
pub use card::card;
pub use chat::{next_program, outcome, program, render_outcome};
pub use needs::{cards_or_one, guard_pause, needs, render_needs};

use crate::{
    agents::AgentSession,
    kit::Role,
    settings::store::{self, Scope},
    tasks,
};

/// A request, by its task and id.
type Key = (EntityId, Arc<str>);

fn key(session: &Entity<AgentSession>, approval: &Approval) -> Key {
    (session.entity_id(), approval.id.clone())
}

/// Where a card is drawn: in the Agents panel (`standalone`: with who asks
/// above it, where no plan step names its agent; `keyboard`: the window's
/// last input was the keyboard, so the request Alt A answers shows its
/// keys), or on a task's card on the board (42906's width; the board has
/// keys of its own).
#[derive(Clone, Copy)]
pub enum At {
    Panel { standalone: bool, keyboard: bool },
    Board,
}

/// What the cards remember between frames. A field or menu is open on one
/// card of a request (on the board, or in the panel), never on both.
#[derive(Default)]
struct Ui {
    /// When each request was first shown ("waiting 2 min").
    seen: HashMap<Key, Instant>,
    /// The request being denied with a reason, whether on the board, and
    /// its field.
    why: Option<(Key, bool, Entity<TextareaState>)>,
    /// The request whose Always allow menu is open, whether on the board.
    menu: Option<(Key, bool)>,
    /// The menu a press outside it just closed, and when.
    closed: Option<((Key, bool), Instant)>,
    /// The requests whose cards showed their keys: they keep them until
    /// answered, so a click never re-lays a card out.
    keyed: HashSet<Key>,
    /// How wide each panel card's answers are, and were with key chips.
    fit: HashMap<Key, card::Fit>,
}

impl Global for Ui {}

/// How long `approval` has waited, as its card says it: "just now", "2 min".
fn waited(session: &Entity<AgentSession>, approval: &Approval, cx: &mut App) -> Option<Duration> {
    let key = key(session, approval);
    let ui = cx.default_global::<Ui>();
    let since = *ui.seen.entry(key).or_insert_with(Instant::now);
    Some(since.elapsed())
}

/// [`waited`] where nothing may be noted: unknown until a card showed it.
fn waited_so_far(session: &Entity<AgentSession>, approval: &Approval, cx: &App) -> Option<Duration> {
    cx.try_global::<Ui>()?.seen.get(&key(session, approval)).map(Instant::elapsed)
}

/// "just now" under a minute, else "2 min" / "1 h".
fn ago(waited: Duration) -> String {
    let minutes = waited.as_secs() / 60;
    match minutes {
        0 => "just now".to_owned(),
        1..60 => format!("{minutes} min"),
        _ => format!("{} h", minutes / 60),
    }
}

/// Who asks: the agent's role and name (the lead when no agent is named).
fn asker(session: &Entity<AgentSession>, approval: &Approval, cx: &App) -> (Role, String) {
    let parts = tasks::request_parts(&approval.title, approval.detail.as_deref());
    match parts.agent.as_deref().and_then(|name| tasks::find_agent(session.read(cx).subagents(), name)) {
        Some(agent) => (tasks::agent_role(agent), agent.name.clone()),
        None => (Role::Ai, "AI".to_owned()),
    }
}

/// The project a task works in, and its name.
fn project(session: &Entity<AgentSession>, cx: &App) -> (PathBuf, String) {
    let root = session.read(cx).cwd().to_path_buf();
    let name = root.file_name().map_or_else(|| "this project".to_owned(), |name| name.to_string_lossy().into_owned());
    (root, name)
}

/// The words a card's request gives, by kind.
pub fn title(request: &PermissionRequest) -> String {
    match request.kind {
        RequestKind::Run => "Wants to run a command".to_owned(),
        RequestKind::Install => "Wants to install a package".to_owned(),
        RequestKind::Edit => "Wants to edit a file".to_owned(),
        RequestKind::EditOutside => format!("Wants to edit a file outside {}", request.project.as_deref().unwrap_or("the project")),
        RequestKind::Delete if request.files.len() == 1 => "Wants to delete a file".to_owned(),
        RequestKind::Delete => format!("Wants to delete {} files", request.files.len()),
        RequestKind::Internet => "Wants to use the internet".to_owned(),
        RequestKind::Push => match request.push.as_ref().map(|push| (!push.target.is_empty(), push.pull_request.is_some())) {
            Some((true, true)) => "Wants to push and open a pull request".to_owned(),
            Some((false, true)) => "Wants to open a pull request".to_owned(),
            Some((true, false)) => "Wants to push".to_owned(),
            _ => "Wants to publish".to_owned(),
        },
        RequestKind::Mcp => {
            request.server.as_ref().map_or_else(|| "Wants to use a tool".to_owned(), |server| format!("Wants to use {server}"))
        }
        RequestKind::Computer => "Wants to use your computer".to_owned(),
        RequestKind::Other => format!("Wants to use {}", request.subject),
    }
}

/// What a request is, in a few words after the asker ("run cargo bench",
/// "delete 3 files"): the status bar's list and the notifications.
pub fn short(request: &PermissionRequest) -> (String, Option<String>) {
    let (verb, what) = match request.kind {
        RequestKind::Run | RequestKind::Install => ("run", Some(request.subject.clone())),
        RequestKind::Delete if request.files.len() == 1 => ("delete 1 file", None),
        RequestKind::Delete => return (format!("delete {} files", request.files.len()), None),
        RequestKind::Internet => ("open", Some(request.subject.trim_start_matches("GET ").to_owned())),
        RequestKind::Edit | RequestKind::EditOutside => ("edit", Some(request.subject.clone())),
        // "push feat/gutter-debounce → origin"; a pull request alone, its title.
        RequestKind::Push => match request.push.as_ref() {
            Some(push) if !push.target.is_empty() => ("push", Some(push.target.clone())),
            Some(push) => ("open a pull request", push.pull_request.clone()),
            None => ("publish", Some(request.subject.clone())),
        },
        RequestKind::Mcp => ("use", Some(request.subject.clone())),
        RequestKind::Computer => ("use your computer", None),
        RequestKind::Other => ("use", Some(request.subject.clone())),
    };
    (verb.to_owned(), what)
}

/// Answer `approval` with the runtime's option `option`.
fn respond(session: &Entity<AgentSession>, approval: &Approval, option: String, cx: &mut App) {
    let id = approval.id.clone();
    clear(session, approval, cx);
    let ui = cx.default_global::<Ui>();
    let key = key(session, approval);
    ui.keyed.remove(&key);
    ui.fit.remove(&key);
    session.update(cx, |session, cx| session.respond(id, option.into(), cx));
}

/// Forget a request's open menu and field.
fn clear(session: &Entity<AgentSession>, approval: &Approval, cx: &mut App) {
    let key = key(session, approval);
    let ui = cx.default_global::<Ui>();
    if ui.menu.as_ref().is_some_and(|(open, _)| *open == key) {
        ui.menu = None;
    }
    if ui.why.as_ref().is_some_and(|(open, _, _)| *open == key) {
        ui.why = None;
    }
    cx.refresh_windows();
}

pub fn allow(session: &Entity<AgentSession>, approval: &Approval, cx: &mut App) {
    respond(session, approval, dove_agent::approval::ALLOW_ONCE.to_owned(), cx);
}

/// Allow it as `command` instead (an install without its scripts).
pub fn allow_with(session: &Entity<AgentSession>, approval: &Approval, command: &str, cx: &mut App) {
    respond(session, approval, dove_agent::approval::allow_with(command), cx);
}

/// Allow it, and its kind for the rest of the task.
pub fn allow_for_task(session: &Entity<AgentSession>, approval: &Approval, cx: &mut App) {
    respond(session, approval, dove_agent::approval::ALLOW_ALWAYS.to_owned(), cx);
}

/// Open Always allow's menu on the card of `session`'s request `approval`
/// in the Agents panel, to pick how far it goes; false when it has no card
/// (another runtime's request, answered with its own options).
pub fn open_always(session: &Entity<AgentSession>, approval: &str, cx: &mut App) -> bool {
    let Some(approval) = session.read(cx).approvals().find(|pending| &*pending.id == approval && has_card(pending)).cloned() else {
        return false;
    };
    let ui = cx.default_global::<Ui>();
    ui.menu = Some((key(session, &approval), false));
    ui.why = None;
    cx.refresh_windows();
    true
}

/// Deny it, telling the agent why when there is a reason.
pub fn deny(session: &Entity<AgentSession>, approval: &Approval, reason: Option<&str>, cx: &mut App) {
    let option = match reason.map(str::trim).filter(|reason| !reason.is_empty()) {
        Some(reason) => dove_agent::approval::deny_saying(reason),
        None => dove_agent::approval::REJECT_ONCE.to_owned(),
    };
    respond(session, approval, option, cx);
}

/// Open the field that says why, on `approval`'s card (the board's when
/// `board`).
fn ask_why(session: &Entity<AgentSession>, approval: &Approval, board: bool, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6));
    input.update(cx, |input, cx| input.focus(window, cx));
    let ui = cx.default_global::<Ui>();
    ui.why = Some((key(session, approval), board, input));
    ui.menu = None;
    cx.refresh_windows();
}

/// One way Always allow can go.
#[derive(Clone)]
pub struct Choice {
    pub icon: gpui_kit::assets::IconName,
    pub label: String,
    pub detail: Option<String>,
    pub action: ChoiceAction,
}

#[derive(Clone)]
pub enum ChoiceAction {
    /// Add this rule to this file.
    Rule { file: PathBuf, rule: Rule, scope: String },
    /// Set a kind of action to Allow (Settings › Agents) in this scope.
    Policy { id: &'static str, scope: Scope, what: String },
    /// Allow its kind for the rest of the task.
    Task,
}

/// Always allow's menu for `request` (`approval`'s card): its header's
/// scope ("in dove") and its choices, narrowest first. For this task is
/// there only when the runtime offers it, named by all it allows.
pub fn choices(
    session: &Entity<AgentSession>,
    approval: &Approval,
    request: &PermissionRequest,
    cx: &App,
) -> (Option<String>, Vec<Choice>) {
    use gpui_kit::assets::IconName;
    let (root, name) = project(session, cx);
    let from = Some(crate::tasks::title(session.read(cx)).to_string());
    let offered = approval.options.iter().any(|option| option.kind == dove_agents::ApprovalKind::AllowAlways);
    let task = || {
        offered.then(|| Choice {
            icon: IconName::ListChecks,
            label: task_label(request).to_owned(),
            detail: Some("until it's done".to_owned()),
            action: ChoiceAction::Task,
        })
    };
    let agent_dir = dove_agents::native::agent_dir();
    // A rule picked here for the project is the user's own: it applies to
    // them at once and isn't shared with the project.
    let here = |rule: Rule| agent_dir.as_deref().map(|dir| rules::for_project(dir, &root, rule));
    match request.kind {
        RequestKind::Run => {
            let widths = rules::command_widths(&request.subject);
            let mut out: Vec<Choice> = widths
                .into_iter()
                .enumerate()
                .filter_map(|(ix, (label, patterns))| {
                    let detail = (ix > 0).then(|| patterns.join(", "));
                    let (file, rule) = here(Rule::new(Target::Command, Effect::Allow, patterns, from.clone()))?;
                    Some(Choice { icon: IconName::Terminal, label, detail, action: ChoiceAction::Rule { file, rule, scope: name.clone() } })
                })
                .collect();
            out.extend(task());
            (Some(format!("in {name}")), out)
        }
        RequestKind::Internet => {
            let Some(host) = rules::host(request.subject.trim_start_matches("GET ").trim_start_matches("Open ")) else {
                return (None, task().into_iter().collect());
            };
            let mut out: Vec<Choice> = here(Rule::new(Target::Site, Effect::Allow, vec![host.clone()], from.clone()))
                .map(|(file, rule)| Choice {
                    icon: IconName::Globe,
                    label: format!("{host}, in {name}"),
                    detail: None,
                    action: ChoiceAction::Rule { file, rule, scope: name.clone() },
                })
                .into_iter()
                .collect();
            if let Some(dir) = &agent_dir {
                out.push(Choice {
                    icon: IconName::Globe,
                    label: format!("{host}, in all projects"),
                    detail: None,
                    action: ChoiceAction::Rule {
                        file: rules::user_file(dir),
                        rule: Rule::new(Target::Site, Effect::Allow, vec![host], from),
                        scope: "all projects".to_owned(),
                    },
                });
            }
            out.extend(task());
            (None, out)
        }
        RequestKind::Edit | RequestKind::Delete | RequestKind::Push => {
            let (id, what, noun, icon) = match request.kind {
                RequestKind::Edit => (crate::ai::ids::ALLOW_EDIT, "Editing files", "Edits", IconName::Pencil),
                RequestKind::Delete => (crate::ai::ids::ALLOW_DELETE, "Deleting files", "Deletes", IconName::Trash),
                _ => (crate::ai::ids::ALLOW_PUSH, "Pushing or publishing", "Pushes and publishing", IconName::ArrowUp),
            };
            let out: Vec<Choice> = [
                Choice {
                    icon,
                    label: format!("{noun}, in {name}"),
                    detail: None,
                    action: ChoiceAction::Policy { id, scope: Scope::Project(root), what: format!("{what} in {name}") },
                },
                Choice {
                    icon,
                    label: format!("{noun}, in all projects"),
                    detail: None,
                    action: ChoiceAction::Policy { id, scope: Scope::User, what: what.to_owned() },
                },
            ]
            .into_iter()
            .chain(task())
            .collect();
            (None, out)
        }
        _ => (None, task().into_iter().collect()),
    }
}

/// What allowing `request`'s kind for the rest of the task lets run
/// unasked, as the runtime grants it: every website, or every call of
/// the tool that asked (a command's: any command).
fn task_label(request: &PermissionRequest) -> &'static str {
    match request.kind {
        RequestKind::Internet => "Any website, for this task only",
        RequestKind::Run | RequestKind::Install | RequestKind::Push => "Any command, for this task only",
        // A delete names its files; one that names a command line is a command's.
        RequestKind::Delete if !request.files.contains(&request.subject) => "Any command, for this task only",
        RequestKind::Edit | RequestKind::EditOutside | RequestKind::Delete => "Any change to files, for this task only",
        RequestKind::Computer => "Using your computer, for this task only",
        _ => "This tool, for this task only",
    }
}

/// Take choice `choice` for `approval`: add its rule (and say so, with
/// Undo) or grant it for the task, then allow the call.
pub fn always(session: &Entity<AgentSession>, approval: &Approval, choice: &Choice, window: &mut Window, cx: &mut App) {
    match &choice.action {
        ChoiceAction::Task => allow_for_task(session, approval, cx),
        ChoiceAction::Rule { file, rule, scope } => {
            if let Err(error) = rules::add(file, rule.clone()) {
                crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Couldn't save the rule: {error}"));
                return;
            }
            allow(session, approval, cx);
            rule_added(file.clone(), rule.clone(), scope.clone(), window, cx);
        }
        ChoiceAction::Policy { id, scope, what } => {
            store::set(id, scope, Some(json!("allow")), cx);
            allow(session, approval, cx);
            let notice = format!("{what}: allowed without asking. Settings › Agents changes it.");
            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Success, notice);
            if let Scope::Project(root) = scope {
                crate::pages::flows::project_trust::check(root, window, cx);
            }
        }
    }
}

/// "Always allowed in dove: `cargo bench *`  Undo  See rules". Toasts are
/// all one width: what doesn't fit on the line (a long rule) goes under it.
fn rule_added(file: PathBuf, rule: Rule, scope: String, window: &mut Window, cx: &mut App) {
    use gpui_kit::component::{WindowExt as _, notification::Notification};
    let pattern: SharedString = rule.patterns.join("  ·  ").into();
    let notification = Notification::new().autohide(true).content(move |_, _, cx| {
        let t = crate::theme::tokens(cx);
        let (file, rule) = (file.clone(), rule.clone());
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(10.))
            .gap_y(px(6.))
            .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::CircleCheck).size(px(12.)).text_color(t.green))
            .child(div().text_size(px(12.5)).text_color(t.text).child(format!("Always allowed in {scope}:")))
            .child(card::code_chip(pattern.clone(), &t))
            .child(crate::kit::Btn::new("rule-added-undo", "Undo").on_click(move |_, window, cx| {
                let _ = rules::remove(&file, &rule);
                crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, "The rule was removed.");
            }))
            .child(
                div()
                    .id("rule-added-see")
                    .text_size(px(12.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .child("See rules")
                    .on_click(|_, window, cx| crate::pages::settings::rules::open(None, window, cx)),
            )
            .into_any_element()
    });
    window.push_notification(notification, cx);
}

/// Whether `approval` has its own card (a call asking permission; not a
/// question, a guard's pause or a budget).
pub fn has_card(approval: &Approval) -> bool {
    approval.request.is_some()
}

/// The request Alt A, Alt D and Alt W answer from the Agents panel: the
/// one of the task it shows, whose card is on screen. None when it shows
/// no request; a request out of sight is never answered by a key.
pub fn answered_by_keys(cx: &App) -> Option<(Entity<AgentSession>, Arc<str>)> {
    let task = crate::panes::agents_panel::shown_task(cx)?;
    Some((task.session, task.request?.id))
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn waits_read_in_minutes() {
        assert_eq!(ago(Duration::from_secs(20)), "just now");
        assert_eq!(ago(Duration::from_secs(125)), "2 min");
        assert_eq!(ago(Duration::from_secs(7300)), "2 h");
    }

    #[test]
    fn pushes_name_what_they_do() {
        let mut request = PermissionRequest { kind: RequestKind::Push, ..Default::default() };
        assert_eq!(title(&request), "Wants to publish");
        request.push = Some(dove_agents::PushInfo { target: "feat/x → origin".into(), stats: None, pull_request: Some("T".into()) });
        assert_eq!(title(&request), "Wants to push and open a pull request");
        request.kind = RequestKind::Delete;
        request.files = vec!["a".into(), "b".into(), "c".into()];
        assert_eq!(title(&request), "Wants to delete 3 files");
    }

    #[test]
    fn for_this_task_names_all_it_allows() {
        let request = |kind, subject: &str, files: &[&str]| PermissionRequest {
            kind,
            subject: subject.into(),
            files: files.iter().map(|file| (*file).to_owned()).collect(),
            ..Default::default()
        };
        assert_eq!(task_label(&request(RequestKind::Run, "cargo bench", &[])), "Any command, for this task only");
        assert_eq!(task_label(&request(RequestKind::Delete, "rm old.txt", &["old.txt"])), "Any command, for this task only");
        assert_eq!(task_label(&request(RequestKind::Delete, "old.txt", &["old.txt"])), "Any change to files, for this task only");
        assert_eq!(task_label(&request(RequestKind::Internet, "GET https://docs.rs", &[])), "Any website, for this task only");
        assert_eq!(task_label(&request(RequestKind::Mcp, "create issue", &[])), "This tool, for this task only");
    }
}
