//! When it needs you, stops or struggles (cells 200026–200156): an `ask`
//! question's step ("Asking you", needs you; its card is
//! `crate::approvals::ask_card`); the card under a log you stopped
//! ("Stopped by you · gutter.rs keeps its 4 new lines", Undo them,
//! Continue), under a stopped run's last log what the turn left in the
//! project (Review, Undo them), each stopped agent's saved change (Apply)
//! and Resume; and the model not answering: "Anthropic is busy. Retrying in
//! 4s (attempt 2 of 5)" with Retry now and Switch model while it waits,
//! "Couldn't reach Anthropic after 5 tries · Your work is saved" with Try
//! again and Switch model once it gave up.

use std::{collections::HashMap, ops::Range, path::PathBuf, time::Duration};

use dove_agent::isolation::{self, SavedChange};
use dove_agents::{Item, NoticeLevel, ToolCall};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{End, Kind, Object, Step, count, file_name, is_intent, tool_is};
use crate::{
    agents::AgentSession,
    changes::edits::{FileChanges, turn_changes},
    kit::Btn,
    panes::agents_panel::{
        chat::{From, provider_of, retry_delay},
        task_view::{TaskView, turn_runs, undo_files},
    },
    project::NoticeLevel as Level,
    theme::{Tokens, with_alpha},
    workspace::notify,
};

pub(super) struct Asks;

impl Kind for Asks {
    fn id(&self) -> &'static str {
        "asks"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        tool_is(call, "ask")
    }

    /// "Asking you" while its card waits, "Asked you" and what you said.
    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        if is_intent(call.title.lines().next().unwrap_or_default().trim()) {
            return step;
        }
        step.icon = IconName::MessageCircle;
        let answered = matches!(step.end, End::Took(_));
        step.verb = if answered { "Asked you" } else { "Asking you" }.into();
        step.object = answered.then(|| answer(&call.output)).flatten().map_or(Object::Nothing, |answer| Object::Note(answer.into()));
        step
    }
}

/// What you answered, from an `ask`'s output ("store: SQLite"); several
/// questions' answers joined.
fn answer(output: &str) -> Option<String> {
    let answers: Vec<&str> = output
        .lines()
        .filter_map(|line| line.split_once(": ").map(|(_, answer)| answer.trim()))
        .filter(|answer| !answer.is_empty())
        .collect();
    (!answers.is_empty()).then(|| answers.join(" · "))
}

/// What a stopped log's changes come to: "gutter.rs keeps its 4 new
/// lines.", "3 files keep their changes."; `None` when it changed nothing.
fn kept(files: &[FileChanges]) -> Option<String> {
    match files {
        [] => None,
        [file] => {
            let name = file_name(&file.path);
            Some(match (file.before.is_none(), file.added) {
                (true, _) => format!("{name} stays, as it wrote it."),
                (false, 0) => format!("{name} keeps its changes."),
                (false, 1) => format!("{name} keeps its new line."),
                (false, added) => format!("{name} keeps its {added} new lines."),
            })
        }
        files => Some(format!("{} files keep their changes.", files.len())),
    }
}

/// The logs whose changes Undo them put back, by session and first item,
/// holding each file's pre-undo snapshot so "Put them back" can undo the undo.
#[derive(Default)]
struct Undone(HashMap<(EntityId, usize), Vec<(PathBuf, Option<String>)>>);

impl Global for Undone {}

/// Restore a pre-undo file snapshot (writing back text or removing files that
/// did not exist before the undo), returning any errors.
fn restore_snapshot(snapshot: &[(PathBuf, Option<String>)]) -> Vec<String> {
    let mut errors = Vec::new();
    for (path, content) in snapshot {
        let result = match content {
            Some(text) => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(path, text)
            }
            None => match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            },
        };
        if let Err(error) = result {
            errors.push(format!("{}: {error}", file_name(path)));
        }
    }
    errors
}

/// A retry's notice read: why, its wait, and which attempt of how many
/// ("overloaded. Retrying in 4 s (attempt 2 of 5).").
#[derive(Debug, PartialEq)]
pub(super) struct Retry {
    pub error: String,
    pub attempt: u32,
    pub of: u32,
}

pub(super) fn retry_of(text: &str) -> Option<Retry> {
    let (error, rest) = text.split_once(". Retrying in ")?;
    let attempt = rest.split_once("(attempt ")?.1;
    let (attempt, of) = attempt.split_once(" of ")?;
    let of = of.trim_end_matches(['.', ')']);
    Some(Retry { error: error.trim().to_string(), attempt: attempt.trim().parse().ok()?, of: of.trim().parse().ok()? })
}

/// The title of a pause the retries gave up into, from its notice and the
/// last retry before it: "Couldn't reach Fake after 10 tries" of "Paused:
/// can't reach Fake. Its work so far is kept.", "The answer from Venice
/// broke off 10 times" of "Paused: the answer from Venice broke off. …".
/// `None` for another pause (a key, offline).
pub(super) fn gave_up(text: &str, retry: &Retry) -> Option<String> {
    let kind = dove_llm::failure_kind(&retry.error);
    let reason = text.strip_prefix("Paused: ")?.split_once(". Its work so far is kept")?.0;
    kind.provider_in(reason).map(|provider| kind.gave_up(provider, retry.of))
}

/// Whether pause notice `ix` is over before its turn is: it paused again
/// on the same (after you tried again, or the provider seemed back), or
/// the turn failed on it. Only the latest word of a pause shows.
pub(in crate::panes::agents_panel) fn pause_said_again(items: &[Item], ix: usize) -> bool {
    let Some(Item::Notice { text, .. }) = items.get(ix) else { return false };
    text.starts_with("Paused: ")
        && items[ix + 1..].iter().take_while(|item| !matches!(item, Item::User { .. })).any(|item| match item {
            Item::Notice { level: NoticeLevel::Error, .. } => true,
            Item::Notice { text: later, .. } => later == text,
            _ => false,
        })
}

/// What the retried request ran into, as [`dove_llm::FailureKind`] reads
/// it: "Anthropic is busy.", "Can't reach Anthropic." when no connection
/// opened, "The answer from Venice broke off.", "Venice timed out after
/// 300 s."
fn trouble(error: &str, provider: &str) -> String {
    format!("{}.", dove_llm::failure_kind(error).headline(provider))
}

/// A notice's frame: tinted `hue`, its icon and title, an optional line
/// under it, then its buttons (6 apart, 2 below the text), on more lines
/// when one is too short.
fn notice(hue: Hsla, icon: IconName, icon_size: f32, title: String, line: Option<String>, buttons: Vec<Btn>, t: &Tokens) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(6.))
        .py(px(8.))
        .px(px(10.))
        .rounded(px(8.))
        .bg(with_alpha(hue, 0x12))
        .border_1()
        .border_color(with_alpha(hue, 0x4d))
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px(7.))
                .child(div().flex_none().h(px(16.)).flex().items_center().child(Icon::new(icon).size(px(icon_size)).text_color(hue)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(title),
                ),
        )
        .children(line.map(|line| div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_secondary).child(line)))
        .when(!buttons.is_empty(), |this| this.child(h_flex().flex_wrap().pt(px(2.)).gap(px(6.)).children(buttons)))
        .into_any_element()
}

impl TaskView {
    /// The card under a log you stopped, while nothing came after it: what
    /// it kept, Undo them (its changes) and Continue. Under the last log of
    /// a stopped run (`run`) it says what the whole turn left in the project
    /// (Review, Undo them), where each stopped agent's unfinished change is
    /// saved (Apply it), and Resume.
    pub(in crate::panes::agents_panel) fn stopped_card(
        &mut self,
        from: From,
        range: Range<usize>,
        run: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if from != From::Shown {
            return None;
        }
        let shown = self.shown().clone();
        let files = {
            let session = shown.read(cx);
            let items = session.items();
            if turn_runs(session) || items[range.end.min(items.len())..].iter().any(|item| matches!(item, Item::User { .. })) {
                return None;
            }
            // A stopped run: everything its turn changed, from its prompt on.
            let changed = if run { turn_start(items, range.start)..items.len() } else { range.clone() };
            turn_changes(items, changed, session.worker_edits(), session.cwd())
        };
        let key = (shown.entity_id(), range.start);
        let undone_snapshot = cx.try_global::<Undone>().and_then(|undone| undone.0.get(&key).cloned());
        let undone = undone_snapshot.is_some();
        let saved = if run { self.saved_changes(key, &shown, cx) } else { Vec::new() };
        let mut lines: Vec<String> = Vec::new();
        if undone {
            lines.push("Its changes are undone.".into());
        } else if run && !files.is_empty() {
            lines.push(format!("{} changed in the project.", count(files.len(), "file", "files")));
        } else {
            lines.extend(kept(&files));
        }
        lines.extend(saved.iter().map(saved_line));
        let mut buttons = Vec::new();
        if run && !undone && !files.is_empty() {
            let session = self.session.clone();
            buttons.push(
                Btn::new(SharedString::from(format!("chat-stopped-review-{}", range.start)), "Review")
                    .on_click(move |_, window, cx| crate::pages::changes::review_task(session.clone(), None, window, cx)),
            );
        }
        if !undone && !files.is_empty() {
            buttons.push(Btn::new(SharedString::from(format!("chat-stopped-undo-{}", range.start)), "Undo them").on_click(cx.listener(
                move |_, _, window, cx| {
                    let view = cx.entity().downgrade();
                    undo_files(&files, window, cx, move |snapshot, all, _, cx| {
                        if all {
                            cx.default_global::<Undone>().0.insert(key, snapshot);
                        }
                        let _ = view.update(cx, |_, cx| cx.notify());
                    });
                },
            )));
        } else if let Some(snapshot) = undone_snapshot
            && !snapshot.is_empty()
        {
            buttons.push(Btn::new(SharedString::from(format!("chat-stopped-redo-{}", range.start)), "Put them back").on_click(
                cx.listener(move |_, _, window, cx| {
                    let errors = restore_snapshot(&snapshot);
                    if !errors.is_empty() {
                        notify(window, cx, Level::Error, format!("Couldn't restore {}", errors.join("; ")));
                    } else {
                        cx.default_global::<Undone>().0.remove(&key);
                    }
                    cx.notify();
                }),
            ));
        }
        for change in saved {
            let id = SharedString::from(format!("chat-stopped-apply-{}-{}", range.start, change.worker));
            let label = format!("Apply {}'s change", change.worker);
            buttons.push(
                Btn::new(id, label).on_click(cx.listener(move |this, _, window, cx| this.apply_saved(key, &change.worker, window, cx))),
            );
        }
        // In an agent's own chat the agent goes on, not the task.
        let go_on = if run { "Resume" } else { "Continue" };
        buttons.push(
            Btn::new(SharedString::from(format!("chat-stopped-continue-{}", range.start)), go_on)
                .on_click(cx.listener(|this, _, _, cx| this.go_on(cx))),
        );
        let line = (!lines.is_empty()).then(|| lines.join("\n"));
        Some(notice(t.text_secondary, IconName::CircleStop, 15., "Stopped by you".into(), line, buttons, t))
    }

    /// The card under the lead's log at work while you paused the task
    /// (#349): "Paused by you", what that means, and Resume.
    pub(in crate::panes::agents_panel) fn paused_card(
        &mut self,
        from: From,
        paused: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !paused || from != From::Shown || self.agent.is_some() {
            return None;
        }
        let resume =
            Btn::new("chat-paused-resume", "Resume").primary().on_click(cx.listener(|this, _, window, cx| this.resume_all(window, cx)));
        let line = "Its agents stop before their next step and go on from there when you resume.".to_string();
        Some(notice(t.text_secondary, IconName::Pause, 15., "Paused by you".into(), Some(line), vec![resume], t))
    }

    /// The unfinished changes `shown`'s stopped agents saved, read the
    /// first time the card of stop `key` asks.
    fn saved_changes(&mut self, key: (EntityId, usize), shown: &Entity<AgentSession>, cx: &App) -> Vec<SavedChange> {
        if let Some(saved) = self.saved.get(&key) {
            return saved.clone();
        }
        let saved = match (dove_agents::native::agent_dir(), shown.read(cx).session_id()) {
            (Some(agent_dir), Some(session)) => isolation::saved_changes(&agent_dir, session),
            _ => Vec::new(),
        };
        self.saved.insert(key, saved.clone());
        saved
    }

    /// Apply `worker`'s saved change to the project, off the UI thread;
    /// the card drops it once applied, a notice says how it went.
    fn apply_saved(&mut self, key: (EntityId, usize), worker: &str, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.shown().read(cx);
        let (Some(agent_dir), Some(id)) = (dove_agents::native::agent_dir(), session.session_id().cloned()) else { return };
        let (cwd, worker) = (session.cwd().to_path_buf(), worker.to_string());
        let job = cx.background_executor().spawn({
            let worker = worker.clone();
            async move { isolation::apply_saved(&agent_dir, &id, &worker, &cwd) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let applied = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match applied {
                    Ok(files) => {
                        if let Some(saved) = this.saved.get_mut(&key) {
                            saved.retain(|change| change.worker != worker);
                        }
                        let text = format!("Applied {worker}'s change: {} in the project", count(files.len(), "file", "files"));
                        notify(window, cx, Level::Info, text);
                    }
                    Err(error) => notify(window, cx, Level::Error, error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Row [`super::super::chat::Row::Retrying`]: the retry still waiting,
    /// its countdown, Retry now and Switch model.
    pub(in crate::panes::agents_panel) fn retry_card(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        self.redraw_in(Duration::from_secs(1), cx);
        let session = self.shown().read(cx);
        let Some(Item::Notice { text, .. }) = session.items().get(item) else {
            return div().into_any_element();
        };
        let (provider, _) = provider_of(session.models().0.as_deref());
        let delay = retry_delay(text).unwrap_or_default();
        let since = session.times().get(item).and_then(|at| at.elapsed().ok()).unwrap_or_default();
        let left = delay.saturating_sub(since);
        let wait = if left.is_zero() {
            "Retrying now".to_string()
        } else {
            format!("Retrying in {}", super::clock(left + Duration::from_millis(999)))
        };
        let title = match retry_of(text) {
            Some(retry) => format!("{} {wait} (attempt {} of {}).", trouble(&retry.error, provider), retry.attempt, retry.of),
            None => format!("{} {wait}.", trouble(text, provider)),
        };
        // An agent's own chat: neither reaches the agent (it waits out its
        // own retry, on the model it was given).
        let shown = self.shown().clone();
        let buttons = match self.agent {
            Some(_) => Vec::new(),
            None => vec![
                Btn::new("chat-retry-now", "Retry now").on_click(move |_, _, cx| shown.update(cx, |session, cx| session.retry_now(cx))),
                Btn::new("chat-switch-model", "Switch model").on_click(cx.listener(|this, _, window, cx| this.open_model_menu(window, cx))),
            ],
        };
        notice(t.yellow, IconName::TriangleAlert, 12., title, None, buttons, t)
    }

    /// The notice that the retries gave up, saying what every try ran into
    /// ("Couldn't reach Anthropic after 5 tries", "The answer from Venice
    /// broke off 10 times"), that nothing was lost, and Try again and
    /// Switch model while they still help: on the pause it left the agent
    /// in (the request goes again at once, or on the model you pick), or on
    /// the error that ended the turn while it is the chat's last word.
    /// `None`: a notice no retries came before.
    pub(in crate::panes::agents_panel) fn failed_card(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.shown().read(cx);
        let items = session.items();
        let (level, text) = match items.get(item) {
            Some(Item::Notice { level, text, .. }) => (level, text.as_str()),
            _ => return None,
        };
        // This turn's retries, the latest first.
        let retries = || {
            items[..item].iter().rev().take_while(|earlier| !matches!(earlier, Item::User { .. })).filter_map(|earlier| match earlier {
                Item::Notice { level: NoticeLevel::Warning, text: retried, .. } => retry_of(retried),
                _ => None,
            })
        };
        let (title, paused) = match level {
            NoticeLevel::Warning => {
                let title = gave_up(text, &retries().next()?)?;
                (title, Some(session.approvals().any(|approval| crate::flow_runs::paused::is_pause(&approval.id))))
            }
            NoticeLevel::Error => {
                let tries = retries().find(|retry| retry.error == text.trim())?.of;
                (dove_llm::failure_kind(text).gave_up(provider_of(session.models().0.as_deref()).0, tries), None)
            }
            _ => return None,
        };
        let mut buttons = Vec::new();
        let shown = self.shown().clone();
        match paused {
            Some(true) if self.agent.is_none() => buttons.push(
                Btn::new(SharedString::from(format!("chat-try-again-{item}")), "Try again")
                    .on_click(move |_, _, cx| shown.update(cx, |session, cx| session.retry_now(cx))),
            ),
            Some(_) => {}
            None if !turn_runs(session) && !items[item + 1..].iter().any(|later| matches!(later, Item::User { .. })) => {
                buttons.push(
                    Btn::new(SharedString::from(format!("chat-try-again-{item}")), "Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.go_on(cx))),
                );
            }
            None => {}
        }
        // The model is the task's to switch, not an agent's.
        if !buttons.is_empty() && self.agent.is_none() {
            buttons.push(
                Btn::new(SharedString::from(format!("chat-failed-switch-{item}")), "Switch model")
                    .on_click(cx.listener(|this, _, window, cx| this.open_model_menu(window, cx))),
            );
        }
        Some(notice(t.red, IconName::CircleX, 15., title, Some("Your work is saved. Nothing was lost.".into()), buttons, t))
    }
}

/// Where the turn that item `ix` is part of began: just after its prompt.
fn turn_start(items: &[Item], ix: usize) -> usize {
    items[..ix.min(items.len())].iter().rposition(|item| matches!(item, Item::User { .. })).map_or(0, |user| user + 1)
}

/// "SearchOrdering's unfinished change (2 files) is saved as …/SearchOrdering.patch."
fn saved_line(change: &SavedChange) -> String {
    format!(
        "{}'s unfinished change ({}) is saved as {}.",
        change.worker,
        count(change.files.len(), "file", "files"),
        change.patch.display()
    )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use std::path::PathBuf;

    use dove_agents::{ToolKind, ToolStatus};

    use super::*;

    fn changes(path: &str, before: Option<&str>, added: usize, removed: usize) -> FileChanges {
        FileChanges {
            path: PathBuf::from(path),
            before: before.map(str::to_owned),
            restorable: true,
            after: Some(String::new()),
            added,
            removed,
            agents: Vec::new(),
        }
    }

    #[test]
    fn a_stopped_log_says_what_it_kept() {
        assert_eq!(kept(&[]), None);
        assert_eq!(kept(&[changes("/p/src/gutter.rs", Some("x"), 4, 1)]).as_deref(), Some("gutter.rs keeps its 4 new lines."));
        assert_eq!(kept(&[changes("/p/a.rs", Some("x"), 1, 0)]).as_deref(), Some("a.rs keeps its new line."));
        assert_eq!(kept(&[changes("/p/a.rs", Some("x"), 0, 3)]).as_deref(), Some("a.rs keeps its changes."));
        assert_eq!(kept(&[changes("/p/new.rs", None, 9, 0)]).as_deref(), Some("new.rs stays, as it wrote it."));
        assert_eq!(
            kept(&[changes("/p/a.rs", Some("x"), 1, 0), changes("/p/b.rs", Some("y"), 2, 0)]).as_deref(),
            Some("2 files keep their changes.")
        );
    }

    #[test]
    fn a_retry_says_why_and_which_attempt() {
        assert_eq!(
            retry_of("HTTP 529: overloaded. Retrying in 4 s (attempt 2 of 5)."),
            Some(Retry { error: "HTTP 529: overloaded".into(), attempt: 2, of: 5 })
        );
        assert_eq!(retry_of("Something else happened."), None);
        assert_eq!(trouble("HTTP 529: overloaded", "Anthropic"), "Anthropic is busy.");
        assert_eq!(trouble("error sending request: connection refused (os error 10061): connect", "Anthropic"), "Can't reach Anthropic.");
        assert_eq!(trouble("stream ended early", "Anthropic"), "Anthropic didn't answer.");
        assert_eq!(
            trouble(
                "OpenAI-compatible stream error: server_error: stream failed: the response ended before it completed; retry the request",
                "Venice"
            ),
            "The answer from Venice broke off."
        );
    }

    #[test]
    fn a_pause_the_retries_gave_up_into_says_what_every_try_ran_into() {
        let retry = |error: &str| Retry { error: error.into(), attempt: 10, of: 10 };
        let kept = |reason: &str| format!("Paused: {reason}. Its work so far is kept.");
        let cut =
            retry("OpenAI-compatible stream error: server_error: stream failed: the response ended before it completed; retry the request");
        assert_eq!(
            gave_up(&kept("can't reach Fake"), &retry("network error: host not found")).as_deref(),
            Some("Couldn't reach Fake after 10 tries")
        );
        assert_eq!(gave_up(&kept("the answer from Venice broke off"), &cut).as_deref(), Some("The answer from Venice broke off 10 times"));
        assert_eq!(
            gave_up(&kept("rate limited by Venice"), &retry("HTTP 429: rate_limit_error: Slow down")).as_deref(),
            Some("Rate limited by Venice, 10 tries")
        );
        assert_eq!(
            gave_up(&kept("Venice answered HTTP 503"), &retry("HTTP 503: service unavailable")).as_deref(),
            Some("Venice answered HTTP 503, 10 tries")
        );
        // Another pause, or one whose reason isn't what the retries ran into.
        assert_eq!(gave_up(&kept("offline"), &retry("network error: host not found")), None);
        assert_eq!(gave_up(&kept("Venice key not valid"), &cut), None);
        assert_eq!(gave_up(&kept("can't reach Venice"), &cut), None);
    }

    #[test]
    fn only_the_latest_word_of_a_pause_shows() {
        let notice = |id: &str, level, text: &str| Item::Notice { id: id.into(), level, text: text.into() };
        let paused = "Paused: can't reach Fake. Its work so far is kept.";
        let retry = "HTTP 500: Internal server error. Retrying in 1 s (attempt 10 of 10).";
        let items = vec![
            notice("r1", NoticeLevel::Warning, retry),
            notice("p1", NoticeLevel::Warning, paused),
            notice("r2", NoticeLevel::Warning, retry),
            notice("p2", NoticeLevel::Warning, paused),
        ];
        // You tried again and it paused again: the first pause steps aside.
        assert!(pause_said_again(&items, 1));
        assert!(!pause_said_again(&items, 3));
        // The turn ended on it: the error's card says it.
        let mut ended = items.clone();
        ended.push(notice("e", NoticeLevel::Error, "HTTP 500: Internal server error"));
        assert!(pause_said_again(&ended, 3));
        // A pause of an earlier turn stays.
        let mut later = items[..2].to_vec();
        later.push(Item::User { id: "u".into(), text: "go on".into(), attachments: Vec::new() });
        later.push(notice("p3", NoticeLevel::Warning, paused));
        assert!(!pause_said_again(&later, 1));
        // Not a pause.
        assert!(!pause_said_again(&items, 0));
    }

    #[test]
    fn a_question_you_answered_says_what_you_said() {
        let call = |status, output: &str| ToolCall {
            id: "q".into(),
            kind: ToolKind::Other,
            title: "ask".into(),
            status,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        };
        let step = |end| Step {
            item: 0,
            kind: "asks",
            icon: IconName::Wrench,
            verb: "Used".into(),
            object: Object::Code("ask".into()),
            detail: None,
            range: None,
            counts: None,
            badge: None,
            end,
            opens: false,
            shows_body: false,
            opened: None,
            time: None,
            guard_id: None,
        };
        let waiting = Asks.step(&call(ToolStatus::Running, ""), step(End::NeedsYou));
        assert_eq!((waiting.verb.to_string(), waiting.object), ("Asking you".into(), Object::Nothing));
        let answered = Asks.step(&call(ToolStatus::Done, "zero: Yes, 0 means off\nstore: SQLite"), step(End::Took(None)));
        assert_eq!((answered.verb.to_string(), answered.object), ("Asked you".into(), Object::Note("Yes, 0 means off · SQLite".into())));
    }

    /// Several stopped agents' Apply buttons go on to more lines instead of
    /// off the card (#905).
    #[test]
    fn a_notices_buttons_stay_inside_it() {
        const BUTTONS: [(&str, &str); 6] = [
            ("notice-review", "Review"),
            ("notice-undo", "Undo them"),
            ("notice-apply-1", "Apply CClosureHeader's change"),
            ("notice-apply-2", "Apply EnvGameProxy-2's change"),
            ("notice-apply-3", "Apply NICallLuaTarget-2's change"),
            ("notice-resume", "Resume"),
        ];
        struct Card(f32);
        impl Render for Card {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let t = crate::theme::tokens(cx);
                let buttons = BUTTONS.map(|(id, label)| Btn::new(id, label).debug_selector(|| id.into())).into();
                let card = notice(t.text_secondary, IconName::CircleStop, 15., "Stopped by you".into(), None, buttons, &t);
                div().size_full().child(div().w(px(self.0)).child(card))
            }
        }
        for width in [625., 360.] {
            let cx = gpui_test::TestAppContext::single();
            let window = cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::init(crate::theme::ThemeKey::dark(), cx);
                cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Card(width))).expect("the test platform opens windows")
            });
            let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            for (id, _) in BUTTONS {
                let button = cx.debug_bounds(id).expect("the button is drawn");
                assert!(button.right() <= px(width - 10.), "width={width}: {id} runs off the card, {button:?}");
            }
        }
    }

    #[test]
    fn restore_snapshot_puts_undone_files_back() {
        let dir = std::env::temp_dir().join(format!("dove-undo-redo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let edited = dir.join("notes.py");
        let removed = dir.join("created.txt");
        std::fs::write(&edited, "before").unwrap();
        std::fs::write(&removed, "temporary").unwrap();

        let errors = restore_snapshot(&[(edited.clone(), Some("agent edit".into())), (removed.clone(), None)]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "agent edit");
        assert!(!removed.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
