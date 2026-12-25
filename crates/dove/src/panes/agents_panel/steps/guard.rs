//! A guard stepping in (cells 199924 "A teammate's agent" and 199977 "A
//! guard steps in"): the call it stopped reads "Dropped  ~~git push origin
//! main~~  never ran", and under it the guard's own line, "Guard  tests
//! before push" with what it did ("paused · needs you", "rewound the
//! edit"), why under that once it is settled. A guard's pause is answered
//! on its card over the chat box. A guard that only nudged leaves the call
//! as it ran and adds its line.

use dove_agents::{GuardAnswer, GuardFiring, GuardResponse, GuardTrigger, Item, ToolCall, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{Badge, Body, End, Kind, Object, Step, Tone, file_name, subject};
use crate::panes::agents_panel::task_view::TaskView;

pub(super) const ID: &str = "guard";

/// A guard's line: never a call's own kind, only placed after the call it
/// acted on ([`with_guards`]).
pub(super) struct Guard;

impl Kind for Guard {
    fn id(&self) -> &'static str {
        ID
    }

    fn claims(&self, _: &ToolCall) -> bool {
        false
    }

    /// Collapsed: muted one-line summary (`reason`), once settled.
    /// Expanded: full details panel showing what tripped the guard (command,
    /// arguments, matched excerpt or judge verdict, rule description, sent
    /// message, and any co-fired guards).
    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let source = body.view.source(body.at.from, cx)?;
        let session = source.read(cx);
        let firing = firing_for(step, call, session.guards())?;
        let open = step.guard_id.as_ref().is_some_and(|id| body.view.open_guards.contains(&(body.at.from, id.clone())));
        if open {
            let details = crate::panes::agent::guard_details(firing, Some(call));
            if !details.is_empty() {
                return Some(
                    div()
                        .w_full()
                        .pl(px(body.indent))
                        .child(crate::panes::agent::render_guard_details(&details, body.t))
                        .into_any_element(),
                );
            }
        }
        let reason = reason(firing)?;
        let t = body.t;
        Some(
            div()
                .w_full()
                .pl(px(body.indent))
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(t.text_muted)
                .child(reason)
                .into_any_element(),
        )
    }
}

/// Look up the exact [`GuardFiring`] for `step`, preferring its `guard_id`
/// and falling back to matching `call`.
fn firing_for<'a>(step: &Step, call: &ToolCall, firings: &'a [GuardFiring]) -> Option<&'a GuardFiring> {
    if let Some(id) = &step.guard_id
        && let Some(found) = firings.iter().find(|firing| firing.id == *id)
    {
        return Some(found);
    }
    firings.iter().find(|firing| acts_on(firing, call))
}

/// Whether `firing` acted on `call`: its step, or one it dropped.
fn acts_on(firing: &GuardFiring, call: &ToolCall) -> bool {
    firing.tool.as_ref() == Some(&call.id) || firing.dropped.as_ref().is_some_and(|dropped| dropped.items.contains(&call.id))
}

/// Whether the call `firing` acted on never ran: dropped and retried, or
/// held at its pause (unless you let it go on).
fn drops(firing: &GuardFiring) -> bool {
    match firing.response {
        GuardResponse::Nudge => false,
        GuardResponse::Rewind => true,
        GuardResponse::Pause => !matches!(firing.answer, Some(GuardAnswer::Continue)),
    }
}

/// Whether `firing` is a pause still waiting for your answer.
fn waits(firing: &GuardFiring) -> bool {
    firing.response == GuardResponse::Pause && firing.answer.is_none()
}

/// The answered pauses on the calls of `steps` (a folded log's chips): each
/// guard's name and how its pause was answered ("paused · your message
/// answered it"), so the answer stays in the chat once its log folds.
pub(super) fn answered_pauses(steps: &[Step], items: &[Item], firings: &[GuardFiring]) -> Vec<(SharedString, Badge)> {
    let mut calls: Vec<&ToolCall> = Vec::new();
    for step in steps.iter().filter(|step| step.kind == ID) {
        if let Some(Item::Tool(call)) = items.get(step.item)
            && !calls.iter().any(|known| known.id == call.id)
        {
            calls.push(call);
        }
    }
    calls
        .into_iter()
        .flat_map(|call| {
            firings
                .iter()
                .filter(move |firing| firing.response == GuardResponse::Pause && firing.answer.is_some() && acts_on(firing, call))
                .map(move |firing| {
                    (firing.name.clone().into(), Badge::pill(crate::panes::agent::guard_outcome(firing, Some(call)), Tone::Quiet))
                })
        })
        .collect()
}

/// Why it stepped in: a judge's verdict, a teammate's overlap as the
/// correction words it ("…would conflict with Alice's work"), else the
/// reason every place gives ([`crate::panes::agent::guard_reason`]). A
/// pause still open says it on its card instead.
fn reason(firing: &GuardFiring) -> Option<SharedString> {
    if waits(firing) {
        return None;
    }
    let text = match &firing.trigger {
        GuardTrigger::Judge { verdict, .. } => verdict.clone(),
        GuardTrigger::Behaviour { detector: dove_agents::Detector::TeamOverlap, .. } if !firing.message.trim().is_empty() => {
            firing.message.trim().lines().next().unwrap_or_default().trim_start_matches("Live Share: ").to_string()
        }
        _ => crate::panes::agent::guard_reason(firing),
    };
    let text = text.trim();
    (!text.is_empty()).then(|| SharedString::from(text.to_string()))
}

/// What a dropped call would have done, struck through: its command, else
/// its tool and what it names ("edit gutter.rs").
fn struck(call: &ToolCall) -> String {
    if call.kind == ToolKind::Execute {
        return subject(call);
    }
    let tool = call.title.split_once(": ").map_or(call.title.as_str(), |(tool, _)| tool).trim();
    // `subject` already names a diff's or location's file; a file tool's
    // call with only its title ("edit: crates/dove-git/src/gutter.rs")
    // names the file by its name too.
    let what = subject(call);
    let file_tool = matches!(call.kind, ToolKind::Edit | ToolKind::Read | ToolKind::Delete | ToolKind::Move);
    let what = if file_tool && call.diff.is_none() && call.locations.is_empty() { file_name(std::path::Path::new(&what)) } else { what };
    if what.is_empty() || what == tool { tool.to_string() } else { format!("{tool} {what}") }
}

/// `steps` with the guards that acted on their calls: a call a guard
/// dropped reads "Dropped" and never ran, and each firing's line follows
/// its call.
pub(super) fn with_guards(steps: Vec<Step>, items: &[Item], firings: &[GuardFiring]) -> Vec<Step> {
    if firings.is_empty() {
        return steps;
    }
    let mut out = Vec::with_capacity(steps.len());
    for mut step in steps {
        let call = match items.get(step.item) {
            Some(Item::Tool(call)) if step.kind != super::thought::ID => call,
            _ => {
                out.push(step);
                continue;
            }
        };
        let acting: Vec<&GuardFiring> = firings.iter().filter(|firing| acts_on(firing, call)).collect();
        if acting.is_empty() {
            out.push(step);
            continue;
        }
        if acting.iter().any(|firing| drops(firing)) {
            step = dropped(step, call);
        }
        let item = step.item;
        out.push(step);
        out.extend(acting.into_iter().map(|firing| line(item, firing, call)));
    }
    out
}

/// The call's line once a guard dropped it.
fn dropped(step: Step, call: &ToolCall) -> Step {
    Step {
        icon: IconName::Undo2,
        verb: "Dropped".into(),
        object: Object::Struck(struck(call).into()),
        detail: None,
        range: None,
        counts: None,
        badge: None,
        end: End::NeverRan,
        opens: false,
        shows_body: false,
        opened: None,
        ..step
    }
}

/// A firing's line: "Guard  tests before push  paused · needs you".
fn line(item: usize, firing: &GuardFiring, call: &ToolCall) -> Step {
    let tone = if waits(firing) { Tone::Needs } else { Tone::Quiet };
    let opens = !crate::panes::agent::guard_details(firing, Some(call)).is_empty();
    Step {
        item,
        kind: ID,
        icon: IconName::ShieldQuestionMark,
        verb: "Guard".into(),
        object: Object::Name(firing.name.clone().into()),
        detail: None,
        range: None,
        counts: None,
        badge: Some(Badge::pill(crate::panes::agent::guard_outcome(firing, Some(call)), tone)),
        end: End::Took(None),
        opens,
        shows_body: reason(firing).is_some(),
        opened: None,
        time: None,
        guard_id: Some(firing.id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use std::sync::Arc;

    use dove_agents::{DroppedPartial, GuardKind, GuardOrigin, GuardSource, GuardStream, ToolStatus};

    use super::*;

    fn call(id: &str, kind: ToolKind, title: &str, status: ToolStatus, output: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind,
            title: title.into(),
            status,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        }
    }

    fn step(item: usize, end: End) -> Step {
        Step {
            item,
            kind: "console",
            icon: IconName::SquareTerminal,
            verb: "Ran".into(),
            object: Object::Code("git push origin main".into()),
            detail: None,
            range: None,
            counts: None,
            badge: None,
            end,
            opens: true,
            shows_body: false,
            opened: None,
            time: None,
            guard_id: None,
        }
    }

    fn firing(tool: Option<&str>, response: GuardResponse, answer: Option<GuardAnswer>) -> GuardFiring {
        GuardFiring {
            id: "f1".into(),
            guard: "tests-before-push".into(),
            name: "tests before push".into(),
            kind: GuardKind::Pattern,
            source: GuardSource { origin: GuardOrigin::Project, pack: None, path: None },
            trigger: GuardTrigger::Pattern { stream: GuardStream::Tool, excerpt: "git push".into(), tool: Some("bash".into()), path: None },
            summary: "matched `git push`".into(),
            response,
            message: String::new(),
            why: "2 tests fail on this branch.".into(),
            tool: tool.map(Arc::from),
            dropped: None,
            pause: None,
            answer,
            auto_continued_secs: None,
            agent: None,
            tokens_saved: None,
            tokens_wasted: 0,
            at: 0,
            also: Vec::new(),
        }
    }

    fn lines(steps: &[Step]) -> Vec<(String, Option<String>, End)> {
        steps
            .iter()
            .map(|step| (step.verb.to_string(), step.badge.as_ref().map(|badge| badge.label.to_string()), step.end.clone()))
            .collect()
    }

    #[test]
    fn a_held_push_is_dropped_and_its_guard_waits_on_you() {
        let push = call("c1", ToolKind::Execute, "$ git push origin main", ToolStatus::Pending, "");
        let items = vec![Item::Tool(push)];
        let steps = with_guards(vec![step(0, End::NeedsYou)], &items, &[firing(Some("c1"), GuardResponse::Pause, None)]);
        assert_eq!(
            lines(&steps),
            vec![("Dropped".into(), None, End::NeverRan), ("Guard".into(), Some("paused · needs you".into()), End::Took(None))]
        );
        assert_eq!(steps[0].object, Object::Struck("git push origin main".into()));
        assert!(super::super::waits_on_you(&steps[1]), "the log says it waits for you");
        assert!(!steps[1].shows_body, "the pause's card says why");
        assert!(steps[1].opens, "the guard step can expand to show what triggered it");
        assert_eq!(steps[1].guard_id.as_deref(), Some("f1"));
    }

    #[test]
    fn a_push_you_let_go_on_ran_and_its_guard_says_so() {
        let push = call("c1", ToolKind::Execute, "$ git push origin main", ToolStatus::Done, "");
        let items = vec![Item::Tool(push)];
        let steps =
            with_guards(vec![step(0, End::Took(None))], &items, &[firing(Some("c1"), GuardResponse::Pause, Some(GuardAnswer::Continue))]);
        assert_eq!(
            lines(&steps),
            vec![("Ran".into(), None, End::Took(None)), ("Guard".into(), Some("paused · you let it go on".into()), End::Took(None))]
        );
        assert!(steps[1].shows_body, "why it paused, once answered");
        assert!(!super::super::waits_on_you(&steps[1]));
    }

    #[test]
    fn a_rewound_edit_names_its_tool_and_file_and_others_stay() {
        let edit =
            call("c2", ToolKind::Edit, "edit: crates/dove-git/src/gutter.rs", ToolStatus::Failed, "Dropped by a guard before it ran.");
        let read = call("c3", ToolKind::Read, "read: a.rs", ToolStatus::Done, "");
        let items = vec![Item::Tool(read), Item::Tool(edit)];
        let mut rewind = firing(None, GuardResponse::Rewind, None);
        rewind.dropped = Some(DroppedPartial { items: vec!["c2".into()], tokens: 10 });
        let steps = with_guards(vec![step(0, End::Took(None)), step(1, End::Failed(None))], &items, &[rewind]);
        assert_eq!(lines(&steps)[0].0, "Ran", "a call it didn't touch stays as it was");
        assert_eq!(steps[1].object, Object::Struck("edit gutter.rs".into()));
        assert_eq!(steps[1].end, End::NeverRan);
        assert_eq!(steps[2].badge.as_ref().map(|badge| badge.label.to_string()), Some("rewound the edit".into()));
        assert_eq!(steps[2].item, 1, "the guard's line is its call's");
    }

    #[test]
    fn a_nudge_leaves_its_call_as_it_ran() {
        let run = call("c1", ToolKind::Execute, "$ cargo test", ToolStatus::Done, "ok");
        let items = vec![Item::Tool(run)];
        let steps = with_guards(vec![step(0, End::Took(None))], &items, &[firing(Some("c1"), GuardResponse::Nudge, None)]);
        assert_eq!(lines(&steps), vec![("Ran".into(), None, End::Took(None)), ("Guard".into(), Some("nudged".into()), End::Took(None))]);
        assert!(steps[1].shows_body, "why it nudged");
    }

    #[test]
    fn a_pause_your_message_answered_stays_in_the_folded_log() {
        let push = call("c1", ToolKind::Execute, "$ git push origin main", ToolStatus::Failed, "Dropped by a guard before it ran.");
        let items = vec![Item::Tool(push)];
        let waiting = [firing(Some("c1"), GuardResponse::Pause, None)];
        let steps = with_guards(vec![step(0, End::NeedsYou)], &items, &waiting);
        assert!(answered_pauses(&steps, &items, &waiting).is_empty(), "a pause still open shows on its card");
        let answered = [firing(Some("c1"), GuardResponse::Pause, Some(GuardAnswer::Message))];
        let steps = with_guards(vec![step(0, End::Failed(None))], &items, &answered);
        assert_eq!(lines(&steps)[1].1.as_deref(), Some("paused · your message answered it"));
        let chips: Vec<(String, String)> = answered_pauses(&steps, &items, &answered)
            .into_iter()
            .map(|(name, badge)| (name.to_string(), badge.label.to_string()))
            .collect();
        assert_eq!(chips, [("tests before push".to_owned(), "paused · your message answered it".to_owned())]);
    }
}
