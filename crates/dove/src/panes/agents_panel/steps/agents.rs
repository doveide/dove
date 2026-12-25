//! Agents working together (cells 199871 "Agents asking each other" and
//! 199924 "A teammate's agent"): a question to another agent reads "Asked
//! 👁 Reviewer  18s" over the question in quotes and "↳ the answer"; while
//! it waits, "Asking ⚗ Tester ◌" and "Waiting for an answer · 6s". A
//! teammate's agent (Live Share) is a laptop and "Alice's agent". Its
//! inbox, waits for its agents, answers, hand-offs and the run's board each
//! read as what they did. Handing work out is the plan card's (`is_work`);
//! guards are [`super::guard`]'s.

use dove_agents::{Subagent, ToolCall};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::{Body, End, Kind, Object, Step, clock, is_intent, tool_is};
use crate::{kit::Role, panes::agents_panel::task_view::TaskView};

pub(super) const ID: &str = "agents";

/// The run's coordination tools (`dove_agent::tools::message`), and a
/// result an agent tried to hand in.
const TOOLS: [&str; 13] = [
    "ask_agent",
    "answer",
    "inbox",
    "ack",
    "agents",
    "wait_agents",
    "handoff",
    "tasks",
    "task_add",
    "task_claim",
    "task_done",
    "task_release",
    "yield",
];

pub(super) struct Agents;

impl Kind for Agents {
    fn id(&self) -> &'static str {
        ID
    }

    fn claims(&self, call: &ToolCall) -> bool {
        TOOLS.iter().any(|tool| tool_is(call, tool))
    }

    fn step(&self, call: &ToolCall, step: Step) -> Step {
        let title = call.title.lines().next().unwrap_or_default().trim();
        if is_intent(title) {
            return step;
        }
        let (tool, rest) = title.split_once(": ").unwrap_or((title, ""));
        let running = step.end == End::Running;
        let done = matches!(step.end, End::Took(_));
        let pick = |now: &'static str, then: &'static str| if running { now } else { then };
        let line =
            |icon: IconName, verb: &str, object: Object| Step { icon, verb: SharedString::from(verb.to_string()), object, ..step.clone() };
        match tool {
            "ask_agent" => {
                let (to, question) = asked(rest);
                let mut step = line(IconName::MessageCircle, pick("Asking", "Asked"), to.map_or(Object::Nothing, agent));
                step.shows_body = question.is_some() || !call.output.trim().is_empty();
                step
            }
            "answer" => line(
                IconName::MessageCircle,
                pick("Answering", "Answered"),
                mentioned(&call.output).map_or_else(|| Object::Note("a question".into()), agent),
            ),
            "inbox" if running => line(IconName::Clock, "Waiting for messages", Object::Nothing),
            "inbox" if done => {
                let output = call.output.trim();
                if output.starts_with("No message arrived") {
                    line(IconName::Clock, "Waited for messages", Object::Note("none came".into()))
                } else if output.starts_with("No ") || output.starts_with("Nothing ") {
                    line(IconName::MessageCircle, "Checked its messages", Object::Note("none".into()))
                } else {
                    line(IconName::MessageCircle, "Read", Object::Note(super::count(messages(output), "message", "messages").into()))
                }
            }
            "wait_agents" => {
                let object = match rest.split(", ").filter(|name| !name.is_empty()).collect::<Vec<_>>().as_slice() {
                    [] => Object::Note("its agents".into()),
                    [one] => agent(one),
                    _ => Object::Note(rest.to_string().into()),
                };
                line(IconName::Clock, pick("Waiting for", "Waited for"), object)
            }
            "handoff" => line(
                IconName::MessageCircle,
                pick("Handing over to", "Handed over to"),
                if rest.is_empty() { Object::Nothing } else { agent(rest) },
            ),
            "ack" => line(IconName::MessageCircle, pick("Acknowledging", "Acknowledged"), Object::Note("a message".into())),
            "agents" => line(IconName::Users, pick("Listing", "Listed"), Object::Note("the agents".into())),
            "tasks" => line(IconName::ListChecks, pick("Reading", "Read"), Object::Note("the board".into())),
            "task_add" | "task_claim" | "task_done" | "task_release" => {
                let verb = match tool {
                    "task_add" => pick("Adding to the board", "Added to the board"),
                    "task_claim" => pick("Taking", "Took"),
                    "task_done" => pick("Marking done", "Marked done"),
                    _ => pick("Giving back", "Gave back"),
                };
                let what = quoted(&call.output).map_or(Object::Nothing, |title| Object::Note(format!("“{title}”").into()));
                line(IconName::ListChecks, verb, what)
            }
            _ => step,
        }
    }

    /// A question's body: the question in quotes, then the answer ("↳
    /// …"), or how long it has waited.
    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        if !tool_is(call, "ask_agent") {
            return None;
        }
        let t = body.t;
        let (_, question) = asked(call.title.split_once(": ").map_or("", |(_, rest)| rest));
        let quote = question.map(|question| {
            div()
                .w_full()
                .pl(px(9.))
                .border_l_1()
                .border_color(t.border_strong)
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(t.text_secondary)
                .child(SharedString::from(format!("\u{201c}{question}\u{201d}")))
        });
        let under: Option<AnyElement> = match (&step.end, reply(&call.output)) {
            (End::Running | End::NeedsYou, _) => {
                let waited = body
                    .view
                    .source(body.at.from, cx)
                    .and_then(|source| source.read(cx).times().get(body.at.item).and_then(|at| at.elapsed().ok()))
                    .unwrap_or_default();
                Some(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("Waiting for an answer · {}", clock(waited))))
                        .into_any_element(),
                )
            }
            (_, Reply::Answer(answer)) => Some(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(6.))
                    .child(Icon::new(IconName::CornerDownRight).size(px(15.)).text_color(t.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.text)
                            .child(SharedString::from(format!("\u{201c}{answer}\u{201d}"))),
                    )
                    .into_any_element(),
            ),
            (_, Reply::NoAnswer) => {
                Some(div().text_size(px(11.)).text_color(t.text_muted).child("No answer in time; it went on").into_any_element())
            }
            (_, Reply::Other(text)) => Some(
                div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(SharedString::from(text)).into_any_element(),
            ),
            (_, Reply::Nothing) => None,
        };
        if quote.is_none() && under.is_none() {
            return None;
        }
        Some(v_flex().w_full().pl(px(body.indent)).gap(px(5.)).children(quote).children(under).into_any_element())
    }
}

/// Whom an `ask_agent` asked and what, from its title's rest
/// ("Reviewer: Is 0 ms allowed?").
fn asked(rest: &str) -> (Option<&str>, Option<&str>) {
    let rest = rest.trim();
    if rest.is_empty() {
        return (None, None);
    }
    match rest.split_once(": ") {
        Some((to, question)) if !question.trim().is_empty() => (Some(to.trim()), Some(question.trim())),
        Some((to, _)) => (Some(to.trim()), None),
        None => (Some(rest), None),
    }
}

/// What came back to a question.
#[derive(Debug, PartialEq)]
enum Reply {
    /// Its answer's text.
    Answer(String),
    /// None came within its wait.
    NoAnswer,
    /// Something else (an error).
    Other(String),
    Nothing,
}

/// "@Reviewer answered question #3 (answer #4):\n0 means off." → its text.
fn reply(output: &str) -> Reply {
    const LONGEST: usize = 280;
    let output = output.trim();
    if output.is_empty() {
        return Reply::Nothing;
    }
    if output.starts_with("No answer from") {
        return Reply::NoAnswer;
    }
    match output.split_once('\n') {
        Some((head, answer)) if head.starts_with('@') && head.contains(" answered question") => {
            let answer = answer.trim();
            Reply::Answer(match answer.char_indices().nth(LONGEST) {
                Some((cut, _)) => format!("{}…", answer[..cut].trim_end()),
                None => answer.to_string(),
            })
        }
        _ => Reply::Other(output.lines().next().unwrap_or_default().to_string()),
    }
}

/// The first agent an output names ("… to @Worker (delivered).").
fn mentioned(output: &str) -> Option<&str> {
    let at = output.find('@')?;
    let name = output[at + 1..].split(|c: char| c.is_whitespace() || matches!(c, '(' | ',' | '.' | ':' | ')')).next()?;
    (!name.is_empty()).then_some(name)
}

/// How many messages an inbox read ("#4 from @Worker", "Question #5 …"),
/// one block each.
fn messages(output: &str) -> usize {
    output
        .split("\n\n")
        .filter(|block| {
            let head = block.trim_start();
            head.starts_with('#') || ["Question #", "Answer #", "Handoff #", "Result #"].iter().any(|kind| head.starts_with(kind))
        })
        .count()
        .max(1)
}

/// The first "quoted" title in an output (`You hold T-3 "Cover 0 ms".`).
fn quoted(output: &str) -> Option<&str> {
    let start = output.find('"')? + 1;
    let len = output[start..].find('"')?;
    Some(&output[start..start + len]).filter(|title| !title.is_empty())
}

/// An agent by how a call names it: "@Reviewer" and "Reviewer" are the
/// run's own (its role a guess until [`name_agents`] looks it up),
/// "@parent" its lead, "@alice" or "@alice/Worker" a teammate's ("Alice's
/// agent", "Alice's Worker").
fn agent(to: &str) -> Object {
    let to = to.trim().trim_start_matches('@');
    if to == "parent" {
        return Object::Agent { name: "its lead".into(), role: Some(Role::Worker) };
    }
    match to.split_once('/') {
        Some((handle, name)) => Object::Agent { name: teammate(handle, Some(name)).into(), role: None },
        None => Object::Agent { name: SharedString::from(to.to_string()), role: Some(Role::of_agent(to)) },
    }
}

/// "Alice's agent", "Alice's Worker".
fn teammate(handle: &str, agent: Option<&str>) -> String {
    let mut chars = handle.chars();
    let person: String = chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default();
    match agent.filter(|agent| !agent.is_empty() && !matches!(agent.to_ascii_lowercase().as_str(), "flock" | "agent" | "lead")) {
        Some(agent) => format!("{person}'s {agent}"),
        None => format!("{person}'s agent"),
    }
}

/// The agents `steps` name, by the run's agents (`agents`, the task's): a
/// name the run gave reads with its role's mark; one it doesn't know that
/// reads as a handle (lowercase, "alice") is a teammate's agent.
pub(super) fn name_agents(steps: &mut [Step], agents: &[Subagent]) {
    for step in steps.iter_mut().filter(|step| step.kind == ID) {
        let Object::Agent { name, role: role @ Some(_) } = &mut step.object else { continue };
        let said: &str = name;
        if said == "its lead" {
            continue;
        }
        match crate::tasks::find_agent(agents, said) {
            Some(found) => {
                *role = Some(crate::tasks::agent_role(found));
                *name = SharedString::from(found.name.clone());
            }
            None if said.chars().next().is_some_and(char::is_lowercase) => {
                *name = teammate(said, None).into();
                *role = None;
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::{ToolKind, ToolStatus};

    use super::*;

    fn call(title: &str, status: ToolStatus, output: &str) -> ToolCall {
        ToolCall {
            id: "c".into(),
            kind: ToolKind::Other,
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

    fn step(end: End) -> Step {
        Step {
            item: 0,
            kind: ID,
            icon: IconName::Wrench,
            verb: "Used".into(),
            object: Object::Nothing,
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
        }
    }

    fn line(title: &str, end: End, output: &str) -> (String, Object) {
        let status = if end == End::Running { ToolStatus::Running } else { ToolStatus::Done };
        let step = Agents.step(&call(title, status, output), step(end));
        (step.verb.to_string(), step.object)
    }

    fn who(name: &str, role: Option<Role>) -> Object {
        Object::Agent { name: name.to_string().into(), role }
    }

    #[test]
    fn a_question_to_an_agent_names_it_and_shows_the_answer() {
        assert_eq!(
            line("ask_agent: Tester: Which test covers it?", End::Running, ""),
            ("Asking".into(), who("Tester", Some(Role::Tester)))
        );
        assert_eq!(
            line("ask_agent: @Reviewer: Is 0 allowed?", End::Took(None), ""),
            ("Asked".into(), who("Reviewer", Some(Role::Reviewer)))
        );
        assert_eq!(
            line("ask_agent: @alice/Flock: Can I take lines 40–52?", End::Took(None), ""),
            ("Asked".into(), who("Alice's agent", None))
        );
        assert_eq!(line("ask_agent: @bob/Worker", End::Running, ""), ("Asking".into(), who("Bob's Worker", None)));
        assert_eq!(line("ask_agent: @parent: Which one?", End::Took(None), ""), ("Asked".into(), who("its lead", Some(Role::Worker))));
        assert_eq!(
            asked("Reviewer: Is 0 ms allowed: or 1?"),
            (Some("Reviewer"), Some("Is 0 ms allowed: or 1?")),
            "the question keeps its own colons"
        );
        assert_eq!(asked("Reviewer"), (Some("Reviewer"), None));
        assert_eq!(
            reply("@Reviewer answered question #3 (answer #4):\n0 means off. Don't clamp.\n"),
            Reply::Answer("0 means off. Don't clamp.".into())
        );
        assert_eq!(reply("No answer from @Tester within 120s (question #5). Its answer will reach you…"), Reply::NoAnswer);
        assert_eq!(reply("No agent named Testr."), Reply::Other("No agent named Testr.".into()));
        assert_eq!(reply(""), Reply::Nothing);
        let long = format!("@R answered question #1 (answer #2):\n{}", "word ".repeat(100));
        assert!(matches!(reply(&long), Reply::Answer(text) if text.ends_with('…') && text.chars().count() <= 281));
    }

    #[test]
    fn a_run_s_agents_are_named_with_their_roles_and_strangers_are_teammates() {
        let parser = Subagent {
            id: "a1".into(),
            name: "Parser".into(),
            task: String::new(),
            status: dove_agents::Status::Working,
            usage: Default::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: Some("runner".into()),
            node: None,
            isolated: false,
            ran_ms: None,
        };
        let mut steps = vec![
            Step { object: who("Parser", Some(Role::Worker)), ..step(End::Took(None)) },
            Step { object: who("alice", Some(Role::Worker)), ..step(End::Took(None)) },
            Step { object: who("Reviewer", Some(Role::Reviewer)), ..step(End::Took(None)) },
            Step { object: who("its lead", Some(Role::Worker)), ..step(End::Took(None)) },
        ];
        name_agents(&mut steps, &[parser]);
        let objects: Vec<Object> = steps.into_iter().map(|step| step.object).collect();
        assert_eq!(
            objects,
            vec![
                who("Parser", Some(Role::Tester)),
                who("Alice's agent", None),
                who("Reviewer", Some(Role::Reviewer)),
                who("its lead", Some(Role::Worker))
            ]
        );
    }

    #[test]
    fn its_inbox_waits_and_board_read_as_what_they_did() {
        assert_eq!(line("inbox", End::Running, ""), ("Waiting for messages".into(), Object::Nothing));
        assert_eq!(
            line("inbox", End::Took(None), "No message arrived within 30s."),
            ("Waited for messages".into(), Object::Note("none came".into()))
        );
        assert_eq!(line("inbox", End::Took(None), "No unread messages."), ("Checked its messages".into(), Object::Note("none".into())));
        let two = "#4 from @Worker\nfound it\n\nQuestion #5 from @Tester (reply with `answer`, question_id 5)\nwhich test?";
        assert_eq!(line("inbox", End::Took(None), two), ("Read".into(), Object::Note("2 messages".into())));
        assert_eq!(line("wait_agents: Worker", End::Running, ""), ("Waiting for".into(), who("Worker", Some(Role::Worker))));
        assert_eq!(line("wait_agents", End::Took(None), ""), ("Waited for".into(), Object::Note("its agents".into())));
        assert_eq!(
            line("answer", End::Took(None), "Answered question #3: #4 to @Worker (delivered)."),
            ("Answered".into(), who("Worker", Some(Role::Worker)))
        );
        assert_eq!(
            line("task_claim", End::Took(None), "You hold T-3 \"Cover 0 ms\".\nmore"),
            ("Took".into(), Object::Note("“Cover 0 ms”".into()))
        );
        assert_eq!(line("handoff: Tester", End::Took(None), ""), ("Handed over to".into(), who("Tester", Some(Role::Tester))));
        assert_eq!(line("Ask the reviewer", End::Took(None), "").0, "Used", "the model's own words stay the core's");
    }
}
