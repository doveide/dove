//! A task's chat as the agents panel draws it (frames "Dove IDE · Code
//! view", "· scrolled up, plan pinned", "Agents panel · a long task" and
//! "Chat · message interactions"): your messages as blue bubbles on the
//! right, the AI's replies as plain text (markdown, with code blocks under
//! a file-and-lines header and Copy, and ```` ```mermaid ```` blocks drawn
//! as diagrams), a day line where a conversation
//! picks up again, the Plan card where the work was handed out, the files
//! a turn changed ("✓ gutter.rs +6 −2 kept"), and folded rows for work:
//! "› read settings.rs, gutter.rs  6k". An agent's finished work shows in
//! the task's chat with its role's mark; its own chat ("Click an agent in
//! the plan") shows every row of it, the one running "now".
//!
//! While the lead works its steps show live ("✓ Read gutter.rs", "◌
//! Reading settings.rs 4 s") over a skeleton of the reply to come. A
//! provider that doesn't answer shows "Can't reach Anthropic" with the
//! retry's countdown; a message that never left is marked with Retry and
//! Edit. Near a full context a card offers to compact.
//!
//! The rows are rebuilt from the session's items whenever its structure
//! changes ([`build`], pure); streamed text only grows a reply's markdown.

use std::{
    ops::Range,
    path::Path,
    rc::Rc,
    time::{Duration, SystemTime},
};

use dove_agents::{Item, NoticeLevel, Status, ToolCall, ToolKind, ToolStatus};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    text::{TextView, TextViewMotion, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::task_view::{TaskView, turn_runs};
use crate::{
    agents::AgentSession,
    chrome::hover_card::{CodeLine, highlight_lines},
    diagram::Diagram,
    kit::{Btn, Control as _, Role, ring, role_icon, skeleton},
    panes::agent::{
        code_context::{self, Quote},
        composer::quote_chip,
        turns::{self, Part},
    },
    theme::{Tokens, with_alpha},
};

/// Where a row's items come from: the session shown, or (in the task's
/// chat) one of its agents' own transcripts, by its index among the
/// session's subagents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum From {
    Shown,
    Agent(usize),
}

/// One row of the chat.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Row {
    /// "Today 10:42": a conversation picks up again.
    Day(SharedString),
    /// Your message; `user` counts the session's user messages (rewinds
    /// name it).
    User { item: usize, user: usize },
    /// What you wrote to an agent, where it read it: a line of the briefing
    /// the runtime handed it over in.
    Said(SharedString),
    Reply { item: usize },
    /// A folded run of work: tool calls and thinking.
    Work { from: From, range: Range<usize> },
    /// The lead's steps while it works, over a skeleton of its reply.
    Thinking { range: Range<usize> },
    /// The files turn `range` changed.
    Changes { range: Range<usize> },
    Plan,
    /// An agent's chat starts with what the plan gave it.
    Brief(SharedString),
    Notice(usize),
    /// The provider didn't answer: the retry's notice.
    Retrying(usize),
    Image(usize),
    /// The context is almost full.
    Context,
    /// A rewind that can still be undone.
    Rewound,
    /// A request you said no to, or a call a Never rule stopped: item
    /// `item` of `from`'s transcript.
    Outcome { from: From, item: usize },
}

/// What the rows are built from, read off the sessions.
pub(super) struct Inputs<'a> {
    pub items: &'a [Item],
    pub times: &'a [SystemTime],
    pub working: bool,
    /// The task's chat (with the plan and its agents' work); else one
    /// agent's.
    pub task: bool,
    /// Its agents' transcripts (task chat), by subagent index: their items
    /// and when each arrived.
    pub agents: Vec<(&'a [Item], &'a [SystemTime], bool)>,
    /// The context used, 0..=1.
    pub context: f32,
    /// A rewind waiting to be undone or kept: the items from here on hide.
    pub rewound_from: Option<usize>,
    /// The agent's brief, in an agent's chat.
    pub brief: Option<SharedString>,
    /// What you wrote to the agent whose chat this is.
    pub said: &'a [String],
    pub now: SystemTime,
}

/// The chat's rows.
pub(super) fn build(inputs: &Inputs) -> Vec<Row> {
    let end = inputs.rewound_from.unwrap_or(inputs.items.len()).min(inputs.items.len());
    let items = &inputs.items[..end];
    let shapes = turns::shapes(items);
    let parts = turns::turns(&shapes);
    // Each row with the time it belongs at, so agents' work can go between.
    let mut rows: Vec<(SystemTime, Row)> = Vec::new();
    let time = |ix: usize| inputs.times.get(ix).copied().unwrap_or(inputs.now);
    let mut user = 0;
    let mut plan_shown = false;
    let mut last_time: Option<SystemTime> = None;
    let turn_count = parts.len();
    // Whether the end of the chat already shows the lead at work: its
    // reply streaming, the run it is on, a card, a retry or agents it
    // handed the work to.
    let mut live = false;
    for (turn_ix, turn) in parts.iter().enumerate() {
        let last_turn = turn_ix + 1 == turn_count;
        let mut turn_changed = false;
        for part in &turn.parts {
            match part {
                Part::User(ix) => {
                    // An agent's first message is its assignment, which the
                    // brief over its chat shows.
                    if user == 0 && inputs.brief.is_some() {
                        user += 1;
                        continue;
                    }
                    if let Some(label) = last_time.and_then(|before| day_line(before, time(*ix), inputs.now)) {
                        rows.push((time(*ix), Row::Day(label)));
                    }
                    rows.push((time(*ix), Row::User { item: *ix, user }));
                    user += 1;
                }
                Part::Work(range) => {
                    let calls: Vec<&ToolCall> = items[range.clone()]
                        .iter()
                        .filter_map(|item| match item {
                            Item::Tool(call) => Some(call),
                            _ => None,
                        })
                        .collect();
                    turn_changed |= calls.iter().any(|call| changes_files(call));
                    // Handing work out is the plan card's.
                    if calls.iter().any(|call| call.kind == ToolKind::Task) && inputs.task && !plan_shown {
                        plan_shown = true;
                        rows.push((time(range.start), Row::Plan));
                    }
                    let live_run = last_turn && inputs.working && range.end == end;
                    // The runs and your messages among them, in item order.
                    let mut found: Vec<(usize, Row)> = Vec::new();
                    for run in work_runs(items, range.clone()) {
                        let calls = items[run.clone()].iter().filter_map(|item| match item {
                            Item::Tool(call) => Some(call),
                            _ => None,
                        });
                        // The run it is on now: its steps over the skeleton
                        // of its reply (only thinking so far: the skeleton
                        // alone), unless it handed the work to agents, whose
                        // plan shows them at it.
                        if live_run && run.end == range.end && inputs.task {
                            live = true;
                            let waits_on_agents = calls.clone().any(|call| hands_out(call) && matches!(call.status, ToolStatus::Running | ToolStatus::Pending));
                            if !waits_on_agents {
                                found.push((run.end, Row::Thinking { range: run.clone() }));
                            }
                            continue;
                        }
                        // A finished run that only edited files is the
                        // changes chip under the reply ("gutter.rs +6 −2"),
                        // not a row of its own.
                        let only_edits = inputs.task && calls.clone().all(changes_files);
                        if only_edits || !calls.clone().any(is_work) {
                            continue;
                        }
                        found.push((run.start, Row::Work { from: From::Shown, range: run.clone() }));
                    }
                    for ix in range.clone() {
                        if let Item::User { text, .. } = &items[ix] {
                            found.extend(said_in(text, inputs.said).into_iter().map(|said| (ix, Row::Said(said))));
                        }
                    }
                    for ix in range.clone() {
                        if let Item::Tool(call) = &items[ix]
                            && crate::approvals::outcome(call).is_some()
                        {
                            found.push((ix, Row::Outcome { from: From::Shown, item: ix }));
                        }
                    }
                    found.sort_by_key(|(ix, _)| *ix);
                    rows.extend(found.into_iter().map(|(ix, row)| (time(ix), row)));
                }
                Part::Prose(ix) => {
                    live = last_turn;
                    rows.push((time(*ix), Row::Reply { item: *ix }));
                }
                Part::Image(ix) => rows.push((time(*ix), Row::Image(*ix))),
                Part::Plan(ix) => {
                    if inputs.task && !plan_shown {
                        plan_shown = true;
                        rows.push((time(*ix), Row::Plan));
                    }
                }
                Part::Notice(ix) => {
                    let retrying = matches!(&items[*ix], Item::Notice { level: NoticeLevel::Warning, text, .. } if retry_delay(text).is_some());
                    // Only the retry still waiting shows; a later answer
                    // ends it.
                    if retrying {
                        if inputs.working && *ix + 1 == end {
                            live = true;
                            rows.push((time(*ix), Row::Retrying(*ix)));
                        }
                    } else {
                        live = false;
                        rows.push((time(*ix), Row::Notice(*ix)));
                    }
                }
                Part::Card(ix) => {
                    live = last_turn;
                    rows.push((time(*ix), Row::Work { from: From::Shown, range: *ix..*ix + 1 }));
                }
            }
            if let Some((at, _)) = rows.last() {
                last_time = Some(*at);
            }
        }
        // A finished turn that changed files lists them under its reply.
        if turn_changed && inputs.task && !(last_turn && inputs.working) {
            rows.push((time(turn.range.end.saturating_sub(1)), Row::Changes { range: turn.range.clone() }));
        }
    }
    // At work with nothing to show for it yet (only your message so far):
    // the skeleton of its reply, as 76810's "thinking" draws it, so the
    // chat doesn't sit empty over the Stop button.
    if inputs.task && inputs.working && !live && inputs.rewound_from.is_none() {
        rows.push((inputs.now, Row::Thinking { range: end..end }));
    }
    // Rewound: the agents came after what stays (the kept part would have
    // drawn their plan), so their plan and work go with the rest.
    if inputs.task && !plan_shown && !inputs.agents.is_empty() && inputs.rewound_from.is_none() {
        rows.push((inputs.now, Row::Plan));
    }
    let cut = inputs.rewound_from.map(|_| time(end));
    // Agents' finished runs, each where it happened. A run that only
    // edited files is the plan's "4 lines to keep" and the changes, not a
    // row of its own.
    for (agent, (agent_items, agent_times, agent_working)) in inputs.agents.iter().enumerate() {
        let shapes = turns::shapes(agent_items);
        let runs: Vec<Range<usize>> = turns::turns(&shapes)
            .into_iter()
            .flat_map(|turn| turn.parts)
            .filter_map(|part| match part {
                Part::Work(range) => Some(range),
                _ => None,
            })
            .collect();
        let count = runs.len();
        for (ix, range) in runs.into_iter().enumerate() {
            // What came of its requests shows where they were, whatever
            // it does next.
            for item in range.clone() {
                if let Item::Tool(call) = &agent_items[item]
                    && crate::approvals::outcome(call).is_some()
                {
                    let at = agent_times.get(item).copied().unwrap_or(inputs.now);
                    if cut.is_none_or(|cut| at < cut) {
                        let place = rows.partition_point(|(time, _)| *time <= at);
                        rows.insert(place, (at, Row::Outcome { from: From::Agent(agent), item }));
                    }
                }
            }
            // The run it is on now is the plan's to show.
            if *agent_working && ix + 1 == count && range.end == agent_items.len() {
                continue;
            }
            let work: Vec<&ToolCall> = agent_items[range.clone()]
                .iter()
                .filter_map(|item| match item {
                    Item::Tool(call) if is_work(call) => Some(call),
                    _ => None,
                })
                .collect();
            if work.is_empty() || work.iter().all(|call| changes_files(call)) {
                continue;
            }
            let at = agent_times.get(range.start).copied().unwrap_or(inputs.now);
            if cut.is_some_and(|cut| at >= cut) {
                continue;
            }
            let place = rows.partition_point(|(time, _)| *time <= at);
            rows.insert(place, (at, Row::Work { from: From::Agent(agent), range }));
        }
    }
    let mut rows: Vec<Row> = rows.into_iter().map(|(_, row)| row).collect();
    if let Some(brief) = &inputs.brief {
        rows.insert(0, Row::Brief(brief.clone()));
    }
    if inputs.rewound_from.is_some() {
        rows.push(Row::Rewound);
    }
    // From "Warn me when context reaches" on, the chat's end offers to compact.
    if inputs.task && inputs.context >= crate::ai::context_warning() {
        rows.push(Row::Context);
    }
    rows
}

/// Your messages among the lines of a `<flock-briefing>` ("- Message #4
/// from @Flock: …"): the ones that are what you wrote (`said`), in the
/// briefing's order. The runtime hands them over as the lead's mail, cut
/// short when long and with their whitespace folded.
fn said_in(text: &str, said: &[String]) -> Vec<SharedString> {
    const CUT: &str = "… (cut; `inbox` has the rest)";
    if said.is_empty() || !text.trim_start().starts_with("<flock-briefing>") {
        return Vec::new();
    }
    let folded: Vec<String> = said.iter().map(|said| said.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("- Message #")?;
            // "[ack requested: `ack` 5]" holds a ": " of its own.
            let body = match rest.split_once(" [ack requested: ") {
                Some((_, ack)) => ack.split_once("]: ")?.1,
                None => rest.split_once(": ")?.1,
            };
            Some(body.trim())
        })
        .filter_map(|body| {
            let ix = folded.iter().position(|said| {
                !said.is_empty()
                    && match body.strip_suffix(CUT) {
                        Some(start) => said.starts_with(start),
                        None => body.starts_with(said.as_str()),
                    }
            })?;
            Some(SharedString::from(said[ix].trim().to_string()))
        })
        .collect()
}

/// What you wrote to an agent, in its chat: your message's blue bubble at
/// the right (it was sent through the task, so it has no Edit or Rewind).
fn said_bubble(text: SharedString, t: &Tokens) -> AnyElement {
    // As your bubble in the task chat: the lines it carried show as chips,
    // the selection it named (the box's "gutter.rs 46–48") not at all.
    let (said, quotes) = code_context::sent(&text);
    let said = SharedString::from(without_selection(&said).to_string());
    v_flex()
        .w_full()
        .items_end()
        .child(
            v_flex()
                .w(px(240.))
                .gap(px(4.))
                .py(px(8.))
                .px(px(11.))
                .rounded(px(10.))
                .bg(with_alpha(t.blue, 0x29))
                .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(said))
                .when(!quotes.is_empty(), |this| {
                    this.child(h_flex().flex_wrap().gap(px(4.)).pt(px(2.)).children(quotes.iter().map(|quote| sent_chip(quote, t))))
                }),
        )
        .into_any_element()
}

/// Whether a call shows as work in the task chat: handing work out and
/// setting the plan are the plan card's, and a call you said no to (or a
/// Never rule stopped) is its outcome row ("You said no to cargo bench"),
/// not a run that failed.
fn is_work(call: &ToolCall) -> bool {
    // A message to an agent hands work out, as a task does: the plan card
    // and the agents' own rows show it.
    !hands_out(call) && call.kind != ToolKind::Think && crate::approvals::outcome(call).is_none()
}

/// Whether a call hands work to agents: a task, or a message to one.
fn hands_out(call: &ToolCall) -> bool {
    call.kind == ToolKind::Task || (call.kind == ToolKind::Other && (call.title == "message" || call.title.starts_with("message:")))
}

/// Whether a call changed files.
fn changes_files(call: &ToolCall) -> bool {
    matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) && call.status == ToolStatus::Done
}

/// "Today 10:42" between two messages an hour or more apart, or on
/// different days; "Yesterday 18:05", "Mon 3 Dec 10:42" further back.
pub(super) fn day_line(before: SystemTime, at: SystemTime, now: SystemTime) -> Option<SharedString> {
    let gap = at.duration_since(before).unwrap_or_default();
    let (before, at_local, now) = (local(before), local(at), local(now));
    if gap < Duration::from_secs(3600) && before.date_naive() == at_local.date_naive() {
        return None;
    }
    let day = match (now.date_naive() - at_local.date_naive()).num_days() {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        _ => at_local.format("%a %-d %b").to_string(),
    };
    Some(format!("{day} {}", at_local.format("%H:%M")).into())
}

fn local(time: SystemTime) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::<chrono::Local>::from(time)
}

/// The wait of a retry's notice ("… Retrying in 8 s (attempt 1 of 5)."),
/// in seconds.
pub(super) fn retry_delay(text: &str) -> Option<Duration> {
    let rest = text.split("Retrying in ").nth(1)?;
    let amount: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let value: f64 = amount.parse().ok()?;
    let unit = rest[amount.len()..].trim_start();
    let seconds = if unit.starts_with("ms") {
        value / 1000.
    } else if unit.starts_with('m') && !unit.starts_with("ms") {
        value * 60.
    } else {
        value
    };
    Some(Duration::from_secs_f64(seconds))
}

/// Whether a tool call's title is what the model said it does (its
/// `intent`), rather than dove's "read: path" or "$ command".
fn is_intent(title: &str) -> bool {
    if title.starts_with("$ ") {
        return false;
    }
    match title.split_once(": ") {
        Some((head, _)) => !head.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
        None => !title.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
    }
}

/// What a call names: its file's name, or its command.
fn subject(call: &ToolCall) -> String {
    if let Some(path) = call.diff.as_ref().map(|diff| diff.path.as_path()).or_else(|| call.locations.first().map(|path| path.as_path())) {
        return file_name(path);
    }
    let title = call.title.strip_prefix("$ ").unwrap_or(&call.title);
    let title = title.split_once(": ").map_or(title, |(_, rest)| rest);
    title.lines().next().unwrap_or_default().trim().to_string()
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned())
}

/// A run of work split where what it does changes: reads, then edits, then
/// commands each get their own row ("read settings.rs, gutter.rs", "edited
/// settings.rs · +18 −2", "ran cargo check · passed"), as the design's
/// Worker chat shows. A run the model named ("built a 48k-file test
/// repo") stays one row.
fn work_runs(items: &[Item], range: Range<usize>) -> Vec<Range<usize>> {
    let class = |call: &ToolCall| match call.kind {
        ToolKind::Read => 0u8,
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => 1,
        ToolKind::Execute => 2,
        _ => 3,
    };
    if items[range.clone()].iter().any(|item| matches!(item, Item::Tool(call) if is_intent(&call.title))) {
        return vec![range];
    }
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut current: Option<u8> = None;
    for ix in range {
        let this = match &items[ix] {
            Item::Tool(call) => Some(class(call)),
            _ => None,
        };
        match runs.last_mut() {
            Some(_) if this.is_some() && current.is_some() && this != current => {
                runs.push(ix..ix + 1);
                current = this;
            }
            Some(run) => {
                run.end = ix + 1;
                current = current.or(this);
            }
            None => {
                runs.push(ix..ix + 1);
                current = this;
            }
        }
    }
    runs
}

/// A work row's line: what the run did ("read settings.rs, gutter.rs",
/// "edited settings.rs · +18 −2", "ran cargo check · passed"), what it is
/// doing while it runs ("editing gutter.rs"), or the model's own words for
/// a single step.
pub(super) fn summary(calls: &[&ToolCall], counts: (usize, usize)) -> String {
    let Some(last) = calls.last() else { return String::new() };
    if matches!(last.status, ToolStatus::Running | ToolStatus::Pending) {
        return match last.kind {
            ToolKind::Read => format!("reading {}", subject(last)),
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => format!("editing {}", subject(last)),
            ToolKind::Execute => format!("running {}", subject(last)),
            ToolKind::Search => format!("searching {}", subject(last)),
            _ if is_intent(&last.title) => lowercase_first(&last.title),
            _ => format!("running {}", subject(last)),
        };
    }
    if let [only] = calls
        && is_intent(&only.title)
    {
        return lowercase_first(&only.title);
    }
    let kinds = |kinds: &[ToolKind]| calls.iter().all(|call| kinds.contains(&call.kind));
    let mut names: Vec<String> = Vec::new();
    for call in calls {
        let name = subject(call);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let (added, removed) = counts;
    if kinds(&[ToolKind::Read]) {
        return if names.len() <= 2 { format!("read {}", names.join(", ")) } else { format!("read {} files", names.len()) };
    }
    if kinds(&[ToolKind::Edit, ToolKind::Delete, ToolKind::Move, ToolKind::Read]) && calls.iter().any(|call| call.kind != ToolKind::Read) {
        let edited: Vec<&String> = calls
            .iter()
            .filter(|call| call.kind != ToolKind::Read)
            .map(|call| subject(call))
            .fold(Vec::new(), |mut seen, name| {
                if !seen.contains(&name) {
                    seen.push(name);
                }
                seen
            })
            .iter()
            .map(|name| names.iter().find(|known| *known == name).expect("every subject is named"))
            .collect();
        let what = if edited.len() == 1 { edited[0].clone() } else { format!("{} files", edited.len()) };
        return format!("edited {what} · +{added} −{removed}");
    }
    if kinds(&[ToolKind::Execute]) {
        if let [only] = calls {
            let verdict = if only.status == ToolStatus::Failed { "failed" } else { "passed" };
            return format!("ran {} · {verdict}", subject(only));
        }
        return format!("ran {} commands", calls.len());
    }
    if let Some(intent) = calls.iter().rev().find(|call| is_intent(&call.title)) {
        return lowercase_first(&intent.title);
    }
    match calls {
        [only] => lowercase_first(&only.title),
        _ => format!("{} steps", calls.len()),
    }
}

pub(super) fn lowercase_first(text: &str) -> String {
    let text = text.lines().next().unwrap_or_default().trim();
    let mut chars = text.chars();
    match chars.next() {
        // "Read GutterWatcher" keeps its capital only where the second
        // letter is one too ("CI", "API").
        Some(first) if chars.next().is_some_and(|second| second.is_lowercase()) => {
            first.to_lowercase().chain(text[first.len_utf8()..].chars()).collect()
        }
        _ => text.to_string(),
    }
}

/// How many tokens a run put in the context, as its row says it: what its
/// calls returned and wrote, roughly four characters a token. "6k".
pub(super) fn tokens_label(calls: &[&ToolCall]) -> String {
    let chars: usize = calls
        .iter()
        .map(|call| call.output.len() + call.diff.as_ref().map_or(0, |diff| diff.new_text.len().min(8_000)) + call.title.len())
        .sum();
    format_tokens((chars / 4) as u64)
}

/// `950`, `6k`, `188k`, `1.2M`.
pub(super) fn format_tokens(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", (tokens + 500) / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.),
    }
}

/// A reply split into markdown and fenced code blocks, ready to draw.
#[derive(Default)]
pub(super) struct Reply {
    /// The text the segments were made from.
    applied: String,
    pub segments: Vec<Segment>,
}

pub(super) enum Segment {
    Text { state: Entity<TextViewState>, applied: String },
    Code(Rc<CodeBlock>),
}

/// A fenced block: its header's file and lines ("gutter.rs", "36–41"), its
/// language and its highlighted lines. A closed ```` ```mermaid ```` block
/// that parses carries its diagram, drawn instead of the code.
pub(super) struct CodeBlock {
    pub name: Option<SharedString>,
    pub lines: Option<SharedString>,
    pub code: SharedString,
    pub highlighted: Vec<CodeLine>,
    /// The fence is still open (the reply is streaming).
    pub open: bool,
    pub diagram: Option<Diagram>,
}

/// A span of a reply: markdown, or a fence with its info string.
#[derive(Debug, PartialEq)]
enum Span<'a> {
    Text(&'a str),
    Code { info: &'a str, code: &'a str, open: bool },
}

fn spans(text: &str) -> Vec<Span<'_>> {
    let mut spans = Vec::new();
    let mut text_start = 0;
    let mut offset = 0;
    let mut open: Option<(usize, &str, usize, usize)> = None; // fence len, info, start of fence line, start of body
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        match open {
            None => {
                let fence = trimmed.chars().take_while(|c| *c == '`').count();
                if fence >= 3 {
                    if text_start < offset {
                        spans.push(Span::Text(&text[text_start..offset]));
                    }
                    open = Some((fence, trimmed[fence..].trim(), offset, offset + line.len()));
                }
            }
            Some((fence, info, _, body)) => {
                if trimmed.len() >= fence && trimmed.chars().all(|c| c == '`') {
                    spans.push(Span::Code { info, code: text[body..offset].trim_end_matches('\n'), open: false });
                    open = None;
                    text_start = offset + line.len();
                }
            }
        }
        offset += line.len();
    }
    match open {
        Some((_, info, _, body)) => spans.push(Span::Code { info, code: text[body.min(text.len())..].trim_end_matches('\n'), open: true }),
        None if text_start < text.len() => spans.push(Span::Text(&text[text_start..])),
        None => {}
    }
    spans.retain(|span| !matches!(span, Span::Text(text) if text.trim().is_empty()));
    spans
}

/// A fence's info string read for its header: ```` ```rust gutter.rs:36-41 ````
/// is Rust, "gutter.rs", "36–41".
fn fence_label(info: &str) -> (String, Option<String>, Option<String>) {
    let mut language = String::new();
    let mut name = None;
    let mut lines = None;
    for word in info.split_whitespace() {
        let word = word.trim_start_matches("title=").trim_matches('"');
        if word.contains('.') || word.contains('/') {
            let (path, range) = match word.rsplit_once(':') {
                Some((path, range)) if range.chars().all(|c| c.is_ascii_digit() || c == '-') && !range.is_empty() => (path, Some(range)),
                _ => (word, None),
            };
            name = Some(path.rsplit('/').next().unwrap_or(path).to_string());
            lines = range.map(|range| range.replace('-', "–"));
            if language.is_empty() {
                language = crate::panes::language_for(Path::new(path)).to_string();
            }
        } else if language.is_empty() {
            language = word.to_ascii_lowercase();
        }
    }
    (language, name, lines)
}

/// A block's language, header name and lines. An unnamed mermaid block's
/// header says what it is while its source shows: "Drawing a diagram…" as
/// it streams, "mermaid" when dove can't draw it.
fn block_label(info: &str, open: bool) -> (String, Option<String>, Option<String>) {
    let (language, name, lines) = fence_label(info);
    let name = name.or_else(|| (language == "mermaid").then(|| if open { "Drawing a diagram…" } else { "mermaid" }.to_string()));
    (language, name, lines)
}

impl Reply {
    /// Bring the segments in line with `text`: markdown that only grew is
    /// pushed to its view; code blocks are highlighted again when they
    /// change.
    pub fn sync(&mut self, text: &str, fade: &TextViewMotion, cx: &mut App) {
        if self.applied == text {
            return;
        }
        let theme = gpui_kit::component::ActiveTheme::theme(cx).highlight_theme.clone();
        let spans = spans(text);
        self.segments.truncate(spans.len());
        for (ix, span) in spans.iter().enumerate() {
            match (span, self.segments.get_mut(ix)) {
                (Span::Text(body), Some(Segment::Text { state, applied })) => {
                    if applied.as_str() != *body {
                        match body.strip_prefix(applied.as_str()) {
                            Some(delta) => {
                                let delta = delta.to_string();
                                state.update(cx, |state, cx| state.push_str(&delta, cx));
                            }
                            None => state.update(cx, |state, cx| state.set_text(body, cx)),
                        }
                        *applied = body.to_string();
                    }
                }
                (Span::Code { info, code, open }, Some(Segment::Code(block))) if block.code.as_ref() == *code && block.open == *open && block_label(info, *open).1 == block.name.as_ref().map(|name| name.to_string()) => {}
                (span, _) => {
                    let segment = match span {
                        Span::Text(body) => Segment::Text {
                            state: cx.new(|cx| TextViewState::markdown(body, cx).motion(fade.clone())),
                            applied: body.to_string(),
                        },
                        Span::Code { info, code, open } => {
                            let (language, name, lines) = block_label(info, *open);
                            let mermaid = language == "mermaid";
                            Segment::Code(Rc::new(CodeBlock {
                                name: name.map(SharedString::from),
                                lines: lines.map(SharedString::from),
                                code: SharedString::from(code.to_string()),
                                highlighted: highlight_lines(code, &language, &theme),
                                open: *open,
                                diagram: (mermaid && !*open).then(|| Diagram::parse(code)).flatten(),
                            }))
                        }
                    };
                    if ix < self.segments.len() {
                        self.segments[ix] = segment;
                    } else {
                        self.segments.push(segment);
                    }
                }
            }
        }
        self.applied = text.to_string();
    }
}

/// The text of a reply or a message, for Copy.
pub(super) fn item_text(item: &Item) -> Option<&str> {
    match item {
        Item::User { text, .. } | Item::Assistant { text, .. } => Some(text),
        _ => None,
    }
}

/// A sent message without the selection the box sent along ("`crates/
/// dove-git/src/gutter.rs:46-48`" lines at its end): the bubble shows what
/// you typed; the selection was the box's "already in" context (33355).
pub(super) fn without_selection(text: &str) -> &str {
    let mut end = text.trim_end().len();
    loop {
        let head = &text[..end];
        let start = head.rfind('\n').map_or(0, |ix| ix + 1);
        let line = head[start..].trim();
        let mention = line.len() > 2
            && line.starts_with('`')
            && line.ends_with('`')
            && line[1..line.len() - 1].rsplit_once(':').is_some_and(|(path, lines)| {
                !path.is_empty() && !path.contains('`') && !lines.is_empty() && lines.chars().all(|c| c.is_ascii_digit() || c == '-')
            });
        // A message that is only a selection keeps it: there is nothing else.
        if !mention || start == 0 {
            return &text[..end];
        }
        end = text[..start].trim_end().len();
    }
}

/// A message's text as its bubble shows it: what it quotes (a reply's
/// "> …" lines first) apart from what you wrote.
pub(super) fn split_quote(text: &str) -> (Option<String>, &str) {
    let mut quoted = Vec::new();
    let mut rest = text;
    while let Some(line) = rest.lines().next().filter(|line| line.starts_with('>')) {
        quoted.push(line.trim_start_matches('>').trim().to_string());
        rest = rest[line.len()..].trim_start_matches(['\r', '\n']);
    }
    let quoted = quoted.join(" ").trim().to_string();
    ((!quoted.is_empty()).then_some(quoted), rest.trim())
}

/// Up to `max` characters of `text`'s first line, with "…" when cut.
pub(super) fn preview(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    if line.chars().count() <= max {
        return line.to_string();
    }
    let cut: String = line.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

impl TaskView {
    /// Row `ix`, drawn.
    pub(super) fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        // A flow task's steps say what each agent does (flow_runs): no plan card.
        if row == Row::Plan && self.session.read(cx).flow().is_some_and(|flow| !flow.is_builtin()) {
            return div().into_any_element();
        }
        let t = crate::theme::tokens(cx);
        let dimmed = self.dims_row(ix, cx);
        let element = match row {
            Row::Day(label) => day_divider(label, &t),
            Row::User { item, user } => self.render_user(ix, item, user, &t, window, cx),
            Row::Said(text) => said_bubble(text, &t),
            Row::Reply { item } => self.render_reply(ix, item, &t, cx),
            Row::Work { from, range } => self.render_work(from, range, &t, cx),
            Row::Thinking { range } => self.render_thinking(range, &t, cx),
            Row::Changes { range } => self.render_changes(range, &t, cx),
            Row::Plan => {
                // Where the card was painted: the pinned plan shows once it
                // is scrolled away.
                let slot = self.plan_bounds.clone();
                div()
                    .relative()
                    .w_full()
                    .child(self.render_plan(&t, window, cx))
                    .child(canvas(move |bounds, _, _| slot.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .into_any_element()
            }
            Row::Brief(text) => self.render_brief(text, &t, cx),
            Row::Notice(item) => self.render_notice(item, &t, cx),
            Row::Retrying(item) => self.render_retrying(item, &t, cx),
            Row::Image(item) => self.render_image(item, &t, cx),
            Row::Context => self.render_context_card(&t, cx),
            Row::Rewound => self.render_rewound(&t, cx),
            Row::Outcome { from, item } => self.render_outcome(from, item, cx),
        };
        // Rows are 12px apart, inside the chat's 14px sides.
        div()
            .w_full()
            .px(px(14.))
            .pt(px(12.))
            .when(ix + 1 == self.rows.len(), |this| this.pb(px(12.)))
            .when(dimmed, |this| this.opacity(0.3))
            .child(element)
            .into_any_element()
    }

    /// Whether row `ix` fades: it is below the message being edited or
    /// asked about for a rewind.
    fn dims_row(&self, ix: usize, _: &App) -> bool {
        let below = self.editing.as_ref().map(|editing| editing.row).or(self.rewind.as_ref().map(|rewind| rewind.row));
        below.is_some_and(|row| ix > row)
    }

    fn shown_items<'a>(&self, cx: &'a App) -> &'a [Item] {
        self.shown().read(cx).items()
    }

    /// Your message: a blue bubble at the right, its actions under it on
    /// hover (the time, Copy, Edit, Rewind); while edited, a field with
    /// Cancel and Save and resend.
    fn render_user(&mut self, ix: usize, item: usize, user: usize, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(text) = self.shown_items(cx).get(item).and_then(item_text).map(str::to_string) else {
            return div().into_any_element();
        };
        if let Some(editing) = &self.editing
            && editing.item == item
        {
            return self.render_editing(editing.input.clone(), t, cx);
        }
        let (quoted, said) = split_quote(&text);
        // The quotes it carried show as chips, not as their code.
        let (said, quotes) = code_context::sent(said);
        let said = SharedString::from(without_selection(&said).to_string());
        let hovered = self.hovered == Some(ix);
        let confirming = self.rewind.as_ref().is_some_and(|rewind| rewind.item == item);
        let failed = self.unsent == Some(item);
        let width = if self.agent.is_some() { 240. } else { 250. };
        let bubble = v_flex()
            .w(px(width))
            .gap(px(4.))
            .py(px(8.))
            .px(px(11.))
            .rounded(px(if failed { 11. } else { 10. }))
            .bg(with_alpha(t.blue, if hovered { 0x38 } else { 0x29 }))
            .when(confirming, |this| this.border_1().border_color(with_alpha(t.yellow, 0x99)))
            .when(failed, |this| this.border(px(1.5)).border_color(with_alpha(t.red, 0x99)))
            .when_some(quoted, |this, quoted| {
                this.child(
                    h_flex()
                        .gap(px(6.))
                        .child(div().flex_none().w(px(2.)).h(px(14.)).rounded(px(1.)).bg(t.text_muted))
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(quoted))),
                )
            })
            // Selectable, to copy a part of it; markdown, as the agent's prose is.
            .when(!said.is_empty(), |this| {
                let text = TextView::markdown(ElementId::NamedInteger("chat-user-text".into(), item as u64), typed_lines(&said));
                this.child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(text.selectable(true)))
            })
            .when(!quotes.is_empty(), |this| {
                this.child(h_flex().flex_wrap().gap(px(4.)).pt(px(2.)).children(quotes.iter().map(|quote| sent_chip(quote, t))))
            });
        let mut column = v_flex().w_full().items_end().gap(px(12.)).child(bubble);
        if failed {
            column = column.child(self.render_unsent(item, &text, t, cx));
        } else if hovered && self.rewind.is_none() && self.editing.is_none() {
            let sent = self.shown().read(cx).times().get(item).copied();
            column = column.child(self.user_actions(item, user, &text, sent, t, cx));
        }
        if confirming {
            column = column.child(self.render_rewind_confirm(t, window, cx));
        }
        self.hover_wrapper(ix, column, cx)
    }

    /// The bar under your hovered message: "10:44  Copy  Edit  Rewind".
    fn user_actions(&self, item: usize, user: usize, text: &str, sent: Option<SystemTime>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let copy = text.to_string();
        let time = sent.map(|sent| SharedString::from(local(sent).format("%H:%M").to_string()));
        // Its height: opening the rewind card takes the bar away (ask_rewind).
        let bar_height = self.bar_height.clone();
        h_flex()
            .relative()
            .flex_none()
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1a))
            .when_some(time, |this, time| {
                this.child(div().pl(px(3.)).pr(px(4.)).text_size(px(11.)).text_color(t.text_faint).child(time))
            })
            .child(action("chat-copy", IconName::Copy, "Copy", false, t).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
            }))
            .child(action("chat-edit", IconName::Pencil, "Edit", false, t).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.start_editing(item, window, cx);
            })))
            .child(action("chat-rewind", IconName::Undo2, "Rewind", true, t).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.ask_rewind(item, user, window, cx);
            })))
            .child(canvas(move |bounds, _, _| bar_height.set(bounds.size.height), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .into_any_element()
    }

    /// "⚠ Not sent · no connection  Retry  Edit" under a message that never
    /// left.
    fn render_unsent(&self, item: usize, text: &str, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (retry_text, edit_text) = (text.to_string(), text.to_string());
        h_flex()
            .gap(px(8.))
            .mt(px(-6.))
            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
            .child(div().text_size(px(11.5)).text_color(t.red).child(SharedString::from(format!("Not sent · {}", self.unsent_reason(cx)))))
            .child(
                div()
                    .id("chat-unsent-retry")
                    .control(accesskit::Role::Button, "Retry", t)
                    .text_size(px(12.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .child("Retry")
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.resend(item, retry_text.clone(), window, cx))),
            )
            .child(
                div()
                    .id("chat-unsent-edit")
                    .control(accesskit::Role::Button, "Edit", t)
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .child("Edit")
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.take_back(item, edit_text.clone(), window, cx))),
            )
            .into_any_element()
    }

    /// The bubble being edited: the field, "Replaces everything below",
    /// Cancel and Save and resend.
    fn render_editing(&self, input: Entity<gpui_kit::component::input::TextareaState>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        // The input's own 4px padding sits outside the text column, and it
        // wraps 10px short of its right edge (its caret margin): reach past
        // both so the text wraps at the bubble's 266px, as the design's does.
        let field = div().ml(px(-4.)).mr(px(-14.)).child(
            gpui_kit::component::input::Textarea::new(&input).appearance(false).xsmall().text_size(px(12.5)).line_height(px(18.)),
        );
        h_flex()
            .w_full()
            .justify_end()
            .child(
                v_flex()
                    .w(px(290.))
                    .gap(px(8.))
                    .py(px(9.))
                    .px(px(11.))
                    .rounded(px(10.))
                    .bg(with_alpha(t.blue, 0x1f))
                    .border_1()
                    .border_color(t.blue)
                    // Esc puts the edit away, as Cancel does.
                    .on_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| this.stop_editing(window, cx)))
                    .child(field)
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child("Replaces everything below"))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .child(div().flex_1())
                            .child(Btn::new("chat-edit-cancel", "Cancel").on_click(cx.listener(|this, _, window, cx| this.stop_editing(window, cx))))
                            .child(Btn::new("chat-edit-save", "Save and resend").primary().on_click(cx.listener(|this, _, window, cx| this.save_edit(window, cx)))),
                    ),
            )
            .into_any_element()
    }

    /// A reply: its markdown and code blocks; on hover Copy, Reply, Rewind
    /// to here, Retry and ⋯.
    fn render_reply(&mut self, ix: usize, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(reply) = self.replies.get(&item) else {
            return div().into_any_element();
        };
        let streaming = self.shows_streaming(item, cx);
        let mut column = v_flex().w_full().gap(px(10.));
        for (segment_ix, segment) in reply.segments.iter().enumerate() {
            column = column.child(match segment {
                Segment::Text { state, .. } => div()
                    .w_full()
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .text_color(t.text)
                    .child(TextView::new(state).selectable(true))
                    .into_any_element(),
                Segment::Code(block) => match &block.diagram {
                    Some(diagram) => self.diagram_card(ix, (item, segment_ix), block, diagram, t, cx),
                    None => code_block(block.clone(), (item, segment_ix), t),
                },
            });
        }
        let good = self.feedback.get(&item).copied();
        let hovered = self.hovered == Some(ix) && !streaming;
        // The reply the box quotes is framed (15832 · Reply).
        let quoted = self.quoting.is_some() && self.shown_items(cx).get(item).and_then(item_text) == self.quoting.as_deref();
        let column = if quoted {
            column.py(px(6.)).px(px(8.)).rounded(px(8.)).bg(t.veil(0x0a)).border_1().border_color(t.veil(0x1a))
        } else {
            column
        };
        let mut wrapper = v_flex().w_full().gap(px(12.)).child(column);
        if let Some(good) = good.filter(|_| !hovered) {
            wrapper = wrapper.child(
                h_flex()
                    .gap(px(5.))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(Icon::new(if good { IconName::Check } else { IconName::Flag }).size(px(12.)))
                    .child(if good { "Good answer" } else { "Reported" }),
            );
        }
        if hovered {
            wrapper = wrapper.child(self.reply_actions(item, t, cx));
        }
        self.hover_wrapper(ix, wrapper, cx)
    }

    /// A ```` ```mermaid ```` block drawn: the code block's card with the
    /// diagram's title and kind ("flowchart", "sequence"), Source (the code,
    /// highlighted, instead of the drawing) and Copy over the diagram.
    fn diagram_card(&self, row: usize, key: (usize, usize), block: &Rc<CodeBlock>, diagram: &Diagram, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let source = self.diagram_source.contains(&key);
        let title = SharedString::from(diagram.title().unwrap_or("Diagram").to_string());
        let code = block.code.clone();
        let (muted, hover) = (t.text_muted, t.text);
        let header = h_flex()
            .w_full()
            .gap(px(6.))
            .pb(px(4.))
            .child(Icon::new(IconName::Workflow).size(px(12.)).text_color(t.text_muted))
            .child(div().text_size(px(11.)).text_color(t.text_muted).child(title))
            .child(div().text_size(px(11.)).text_color(t.text_faint).child(diagram.kind_label()))
            .child(div().flex_1())
            .child(
                div()
                    .id(SharedString::from(format!("chat-diagram-source-{}-{}", key.0, key.1)))
                    .control(accesskit::Role::Button, if source { "Show the diagram" } else { "Show the source" }, t)
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(if source { hover } else { muted })
                    .hover(move |this| this.text_color(hover))
                    .child(if source { "Diagram" } else { "Source" })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_diagram_source(row, key, cx))),
            )
            .child(
                div()
                    .id(SharedString::from(format!("chat-diagram-copy-{}-{}", key.0, key.1)))
                    .control(accesskit::Role::Button, "Copy the source", t)
                    .cursor_pointer()
                    .text_color(muted)
                    .hover(move |this| this.text_color(hover))
                    .child(Icon::new(IconName::Copy).size(px(13.)))
                    .managed_tooltip(|window, cx| Tooltip::new("Copy the source").build(window, cx))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()))),
            );
        let body = if source {
            v_flex()
                .w_full()
                .gap(px(2.))
                .children(block.highlighted.iter().map(|(text, highlights)| code_line(text, highlights, t)))
                .into_any_element()
        } else {
            crate::diagram::render(diagram, t, cx)
        };
        v_flex()
            .w_full()
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(t.shade(0x40))
            .border_1()
            .border_color(t.veil(0x0f))
            .child(header)
            .child(body)
            .into_any_element()
    }

    /// "Copy  Reply  Rewind to here  Retry  ⋯".
    fn reply_actions(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let text = self.shown_items(cx).get(item).and_then(item_text).unwrap_or_default().to_string();
        let copy = text.clone();
        let quote = text.clone();
        let more_bounds = self.more_bounds.clone();
        h_flex()
            .flex_none()
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1a))
            .child(action("reply-copy", IconName::Copy, "Copy", false, t).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
            }))
            .child(action("reply-reply", IconName::Reply, "Reply", false, t).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.reply_to(&quote, window, cx);
            })))
            .child(action("reply-rewind", IconName::Undo2, "Rewind to here", false, t).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.rewind_after(item, window, cx);
            })))
            .child(action("reply-retry", IconName::RotateCcw, "Retry", false, t).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.retry(item, window, cx);
            })))
            .child(
                div()
                    .id("reply-more")
                    .control(accesskit::Role::Button, "More", t)
                    .aria_expanded(self.reply_menu == Some(item))
                    .relative()
                    .flex_none()
                    .py(px(3.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(self.reply_menu == Some(item), |this| this.bg(t.veil(0x17)))
                    .hover(|this| this.bg(t.veil(0x17)))
                    .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_secondary))
                    .child(canvas(move |bounds, _, _| more_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_reply_menu(item, window, cx))),
            )
            .into_any_element()
    }

    /// A row that shows its actions while the pointer is over it.
    fn hover_wrapper(&self, ix: usize, content: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(("chat-row", ix))
            .w_full()
            .child(content)
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.hover_row(ix, *hovered, cx)))
            .into_any_element()
    }

    /// A folded run of work: "› ✎ read 3 files  22k"; opened, its steps.
    fn render_work(&mut self, from: From, range: Range<usize>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(source) = self.source(from, cx) else {
            return div().into_any_element();
        };
        let session = source.read(cx);
        let calls: Vec<&ToolCall> = session.items()[range.clone()]
            .iter()
            .filter_map(|item| match item {
                Item::Tool(call) if is_work(call) => Some(call),
                _ => None,
            })
            .collect();
        let counts = calls.iter().filter_map(|call| call.diff.as_ref()).fold((0, 0), |(added, removed), diff| {
            let (a, r) = crate::changes::edits::line_counts(diff.old_text.as_deref(), &diff.new_text);
            (added + a, removed + r)
        });
        let running = calls.last().is_some_and(|call| matches!(call.status, ToolStatus::Running | ToolStatus::Pending));
        let label = summary(&calls, counts);
        let right = if running { "now".to_string() } else { tokens_label(&calls) };
        let role = match from {
            From::Agent(agent) => self.session.read(cx).subagents().get(agent).map(crate::tasks::agent_role),
            From::Shown => None,
        };
        let key = (from, range.start);
        let open = self.open_work.contains(&key);
        let steps: Vec<(SharedString, ToolStatus)> = if open {
            calls.iter().map(|call| (SharedString::from(call.title.clone()), call.status)).collect()
        } else {
            Vec::new()
        };
        let hover = t.veil(0x0d);
        let head = h_flex()
            .id(("chat-work", range.start + 100_000 * matches!(from, From::Agent(_)) as usize))
            .control(accesskit::Role::Button, label.clone(), t)
            .aria_expanded(open)
            .w_full()
            .gap(px(7.))
            .py(px(6.))
            .pl(px(8.))
            .pr(px(9.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(t.text_muted))
            .children(role.map(|role| role_icon(role, if role == Role::Worker { 13. } else { 15. }, t)))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(label)))
            .child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(SharedString::from(right)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_work(key, cx)));
        v_flex()
            .w_full()
            .rounded(px(7.))
            .bg(t.veil(0x08))
            .border_1()
            .border_color(t.veil(0x0f))
            .overflow_hidden()
            .child(head)
            .when(open, |this| {
                this.child(
                    v_flex().w_full().gap(px(3.)).pb(px(7.)).pl(px(27.)).pr(px(9.)).children(steps.into_iter().map(|(title, status)| {
                        h_flex()
                            .gap(px(6.))
                            .child(step_mark(status, t))
                            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(title))
                    })),
                )
            })
            .into_any_element()
    }

    /// The lead's steps while it works ("✓ Read gutter.rs", "◌ Reading
    /// settings.rs  4 s"), over the skeleton of its reply.
    fn render_thinking(&self, range: Range<usize>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = self.shown().read(cx);
        let mut steps = Vec::new();
        for item in &session.items()[range.clone()] {
            let Item::Tool(call) = item else { continue };
            if !is_work(call) {
                continue;
            }
            let running = matches!(call.status, ToolStatus::Running | ToolStatus::Pending);
            let label = summary(&[call], (0, 0));
            let label = if running { label } else { capitalize(&done_label(call)) };
            let elapsed = running.then(|| session.tool_elapsed(&call.id)).flatten();
            steps.push((label, call.status, elapsed));
        }
        let rows = steps.into_iter().map(|(label, status, elapsed)| {
            let running = matches!(status, ToolStatus::Running | ToolStatus::Pending);
            h_flex()
                .gap(px(7.))
                .child(step_mark(status, t))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if running { t.text } else { t.text_muted })
                        .child(SharedString::from(capitalize(&label))),
                )
                .children(elapsed.map(|elapsed| {
                    div().flex_none().text_size(px(11.5)).text_color(t.text_faint).child(SharedString::from(format!("{} s", elapsed.as_secs())))
                }))
        });
        v_flex()
            .w_full()
            .gap(px(8.))
            .children(rows)
            .child(div().pt(px(1.)).child(skeleton("chat-skeleton-1", px(280.).into(), 9., t, cx)))
            .child(skeleton("chat-skeleton-2", px(230.).into(), 9., t, cx))
            .child(skeleton("chat-skeleton-3", px(160.).into(), 9., t, cx))
            .into_any_element()
    }

    /// The files a turn changed: "✓ gutter.rs  +6 −2  kept", or "to keep"
    /// while that turn's edits wait for Keep (a click opens the file). A
    /// file kept after this turn reads kept though a later turn edited it.
    fn render_changes(&self, range: Range<usize>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let files = crate::changes::edits::turn_changes(session.items(), range.clone(), &[], session.cwd());
        let pending: Vec<std::path::PathBuf> =
            crate::changes::sessions::existing(&self.session, cx).map(|set| set.read(cx).pending_in_turn(range, cx)).unwrap_or_default();
        let chips = files.into_iter().map(|file| {
            let kept = !pending.contains(&file.path);
            let name = SharedString::from(file_name(&file.path));
            let path = file.path.clone();
            let hover = t.veil(0x12);
            h_flex()
                .id(SharedString::from(format!("chat-file-{}", file.path.display())))
                .control(accesskit::Role::Button, format!("Open {name}, {}", if kept { "kept" } else { "to keep" }), t)
                .flex_none()
                .gap(px(7.))
                .py(px(6.))
                .pl(px(8.))
                .pr(px(9.))
                .rounded(px(7.))
                .bg(t.veil(0x0a))
                .border_1()
                .border_color(t.veil(0x0f))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(Icon::new(if kept { IconName::Check } else { IconName::FileDiff }).size(px(14.)).text_color(if kept { t.green } else { t.text_muted }))
                .child(div().text_size(px(12.)).text_color(t.text).child(name))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(format!("+{} −{}", file.added, file.removed))))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(if kept { "kept" } else { "to keep" }))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file(path.clone(), window, cx)))
        });
        h_flex().w_full().flex_wrap().gap(px(6.)).children(chips).into_any_element()
    }

    /// An agent's chat starts with its brief: "From the plan: …".
    fn render_brief(&self, text: SharedString, t: &Tokens, cx: &App) -> AnyElement {
        let role = self
            .agent
            .as_deref()
            .and_then(|agent| crate::tasks::find_agent(self.session.read(cx).subagents(), agent))
            .map(crate::tasks::agent_role)
            .unwrap_or(Role::Worker);
        h_flex()
            .w_full()
            .items_start()
            .gap(px(8.))
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(with_alpha(role.color(t), 0x12))
            .child(div().pt(px(1.)).child(Icon::new(IconName::ListChecks).size(px(15.)).text_color(role.color(t))))
            .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text).child(text))
            .into_any_element()
    }

    fn render_notice(&self, item: usize, t: &Tokens, cx: &App) -> AnyElement {
        let Some(Item::Notice { level, text, .. }) = self.shown_items(cx).get(item).cloned() else {
            return div().into_any_element();
        };
        let color = match level {
            NoticeLevel::Info => t.text_muted,
            NoticeLevel::Warning => t.yellow,
            NoticeLevel::Error => t.red,
        };
        h_flex()
            .w_full()
            .items_start()
            .gap(px(7.))
            .child(
                div()
                    .pt(px(2.))
                    .child(Icon::new(if level == NoticeLevel::Info { IconName::Info } else { IconName::TriangleAlert }).size(px(12.)).text_color(color)),
            )
            .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(SharedString::from(text)))
            .into_any_element()
    }

    /// "Can't reach Anthropic": the retry's countdown, who is paused, Retry
    /// now, Switch model and the provider's status page.
    fn render_retrying(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        self.redraw_in(Duration::from_secs(1), cx);
        let session = self.shown().read(cx);
        let Some(Item::Notice { text, .. }) = session.items().get(item) else {
            return div().into_any_element();
        };
        let delay = retry_delay(text).unwrap_or_default();
        let since = session.times().get(item).and_then(|at| at.elapsed().ok()).unwrap_or_default();
        let left = delay.saturating_sub(since).as_secs();
        let (provider, status_page) = provider_of(session.models().0.as_deref());
        let paused: Vec<&str> = session
            .subagents()
            .iter()
            .filter(|agent| matches!(agent.status, Status::Working | Status::NeedsYou))
            .map(|agent| crate::tasks::agent_role(agent).label())
            .collect();
        let who = match paused.as_slice() {
            [] => "The agents are".to_string(),
            [one] => format!("{one} is"),
            [rest @ .., last] => format!("{} and {last} are", rest.join(", ")),
        };
        let retry = if left > 0 { format!("Retrying in {left} s.") } else { "Retrying now.".to_string() };
        v_flex()
            .w_full()
            .gap(px(7.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(9.))
            .bg(with_alpha(t.yellow, 0x14))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x59))
            .child(
                h_flex()
                    .gap(px(7.))
                    .child(Icon::new(IconName::Globe).size(px(15.)).text_color(t.yellow))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(SharedString::from(format!("Can't reach {provider}"))),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.text_secondary)
                    .child(SharedString::from(format!("{retry} {who} paused and will pick up where they left off."))),
            )
            .child(
                h_flex()
                    .pt(px(2.))
                    .gap(px(6.))
                    .child(Btn::new("chat-retry-now", "Retry now").on_click(cx.listener(|this, _, window, cx| this.retry_now(window, cx))))
                    .child(Btn::new("chat-switch-model", "Switch model").on_click(cx.listener(|this, _, window, cx| this.open_model_menu(window, cx))))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("chat-status-page")
                            .control(accesskit::Role::Link, "Status page", t)
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(|this| this.underline())
                            .child("Status page")
                            .on_click(move |_, _, cx| cx.open_url(status_page)),
                    ),
            )
            .into_any_element()
    }

    fn render_image(&self, item: usize, t: &Tokens, cx: &App) -> AnyElement {
        let Some(Item::Image { path, caption, width, height, .. }) = self.shown_items(cx).get(item).cloned() else {
            return div().into_any_element();
        };
        let shown_width = (width as f32).min(316.);
        let shown_height = if width > 0 { shown_width * height as f32 / width as f32 } else { 180. };
        v_flex()
            .w_full()
            .gap(px(4.))
            .child(img(path).w(px(shown_width)).h(px(shown_height)).rounded(px(8.)).object_fit(ObjectFit::Contain))
            .when_some(caption, |this, caption| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(caption))))
            .into_any_element()
    }

    /// "94% of this task's context is used": what compacting keeps, Compact
    /// now and Continue in a new task.
    fn render_context_card(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let used = self.session.read(cx).usage().context_used.unwrap_or(0.).clamp(0., 1.);
        let compacting = self.session.read(cx).compacting().is_some();
        v_flex()
            .w_full()
            .gap(px(8.))
            .p(px(11.))
            .pt(px(10.))
            .pb(px(10.))
            .rounded(px(9.))
            .bg(with_alpha(t.yellow, 0x12))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x4d))
            .child(
                h_flex()
                    .gap(px(7.))
                    .child(ring(16., 2., used, t.yellow, t))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.yellow)
                            .child(SharedString::from(format!("{}% of this task's context is used", (used * 100.).round() as u32))),
                    ),
            )
            .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(
                "When it fills up I'll compact it automatically. The plan, your decisions and the changed files stay; old tool output gets summarized.",
            ))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        Btn::new("chat-compact-now", if compacting { "Compacting…" } else { "Compact now" })
                            .primary()
                            .disabled(compacting)
                            .on_click(cx.listener(|this, _, _, cx| this.compact(cx))),
                    )
                    .child(Btn::new("chat-continue-new", "Continue in a new task").on_click(cx.listener(|this, _, window, cx| this.continue_in_new_task(window, cx)))),
            )
            .into_any_element()
    }

    /// "↶ Rewound · 6 files restored  Undo" between two rules.
    fn render_rewound(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let restored = self.pending_rewind.as_ref().map_or(0, |rewind| rewind.restored.len());
        let label = match restored {
            0 => "Rewound".to_string(),
            1 => "Rewound · 1 file restored".to_string(),
            n => format!("Rewound · {n} files restored"),
        };
        let rule = || div().flex_1().h(px(1.)).bg(t.veil(0x1a));
        h_flex()
            .w_full()
            .gap(px(8.))
            .child(rule())
            .child(Icon::new(IconName::Undo2).size(px(11.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(label)))
            .child(
                div()
                    .id("chat-rewind-undo")
                    .control(accesskit::Role::Button, "Undo", t)
                    .flex_none()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.blue)
                    .cursor_pointer()
                    .child("Undo")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.undo_rewind(window, cx))),
            )
            .child(rule())
            .into_any_element()
    }

    /// What came of item `item`'s request (Row::Outcome).
    fn render_outcome(&self, from: From, item: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(source) = self.source(from, cx) else { return div().into_any_element() };
        let task = self.session.clone();
        // The agent whose transcript it is: none for the lead's.
        let agent = (source != task)
            .then(|| {
                let lead = task.read(cx);
                lead.subagents().iter().find(|agent| lead.worker_session(&agent.name) == Some(&source)).map(|agent| agent.name.to_string())
            })
            .flatten();
        let found = {
            let source = source.read(cx);
            match source.items().get(item) {
                Some(Item::Tool(call)) => Some((call.clone(), crate::approvals::next_program(source.items(), item), source.times().get(item).copied())),
                _ => None,
            }
        };
        let Some((call, next, at)) = found else { return div().into_any_element() };
        crate::approvals::render_outcome(&task, &call, next, agent.as_deref(), at, cx)
    }

    /// The session a row's items come from.
    fn source(&self, from: From, cx: &App) -> Option<Entity<AgentSession>> {
        match from {
            From::Shown => Some(self.shown().clone()),
            From::Agent(agent) => {
                let session = self.session.read(cx);
                let name = session.subagents().get(agent)?.name.clone();
                session.worker_session(&name).cloned()
            }
        }
    }

    /// Whether reply `item` is still being written.
    fn shows_streaming(&self, item: usize, cx: &App) -> bool {
        let session = self.shown().read(cx);
        turn_runs(session) && item + 1 == session.items().len()
    }
}

/// What a finished call did, for the steps list: "Read gutter.rs".
fn done_label(call: &ToolCall) -> String {
    if is_intent(&call.title) {
        return call.title.clone();
    }
    match call.kind {
        ToolKind::Read => format!("read {}", subject(call)),
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => format!("edited {}", subject(call)),
        ToolKind::Execute => format!("ran {}", subject(call)),
        ToolKind::Search => format!("searched {}", subject(call)),
        _ => subject(call),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A step's mark: a check when done, a spinner while it runs, a cross when
/// it failed.
fn step_mark(status: ToolStatus, t: &Tokens) -> AnyElement {
    match status {
        ToolStatus::Done => Icon::new(IconName::Check).size(px(14.)).text_color(t.text_muted).into_any_element(),
        ToolStatus::Failed => Icon::new(IconName::X).size(px(13.)).text_color(t.red).into_any_element(),
        // 76810 "thinking": lucide loader-circle, 13px, turning in the AI's
        // purple.
        ToolStatus::Running | ToolStatus::Pending => gpui_kit::component::spinner::Spinner::new()
            .icon(Icon::new(IconName::LoaderCircle).size(px(13.)))
            .xsmall()
            .color(t.purple)
            .into_any_element(),
    }
}

/// A message action: an icon and its label, 20px tall; `strong` is the
/// filled one (Rewind on your message).
fn action(id: &'static str, icon: IconName, label: &'static str, strong: bool, t: &Tokens) -> Stateful<Div> {
    let hover = t.veil(0x17);
    h_flex()
        .id(id)
        .control(accesskit::Role::Button, label, t)
        .flex_none()
        .gap(px(5.))
        .py(px(3.))
        .pr(px(7.))
        .pl(px(6.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(strong, |this| this.bg(t.veil(0x17)))
        .hover(move |this| this.bg(hover))
        .child(Icon::new(icon).size(px(if icon == IconName::Undo2 { 11. } else { 13. })).text_color(if strong { t.text } else { t.text_secondary }))
        .child(div().text_size(px(11.5)).text_color(if strong { t.text } else { t.text_secondary }).child(label))
}

/// "──── Today 10:42 ────".
fn day_divider(label: SharedString, t: &Tokens) -> AnyElement {
    h_flex()
        .w_full()
        .gap(px(8.))
        .child(div().flex_1().h(px(1.)).bg(t.veil(0x14)))
        .child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(label))
        .child(div().flex_1().h(px(1.)).bg(t.veil(0x14)))
        .into_any_element()
}

/// A code block: "gutter.rs  36–41" and Copy over the highlighted lines.
fn code_block(block: Rc<CodeBlock>, key: (usize, usize), t: &Tokens) -> AnyElement {
    let code = block.code.clone();
    let id = SharedString::from(format!("chat-code-copy-{}-{}", key.0, key.1));
    let copied = t.text;
    v_flex()
        .w_full()
        .gap(px(2.))
        .py(px(8.))
        .px(px(10.))
        .rounded(px(8.))
        .bg(t.shade(0x40))
        .border_1()
        .border_color(t.veil(0x0f))
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .pb(px(4.))
                .children(block.name.clone().map(|name| div().text_size(px(11.)).text_color(t.text_muted).child(name)))
                .children(block.lines.clone().map(|lines| div().text_size(px(11.)).text_color(t.text_faint).child(lines)))
                .child(div().flex_1())
                .child(
                    div()
                        .id(id)
                        .control(accesskit::Role::Button, "Copy", t)
                        .cursor_pointer()
                        .text_color(t.text_muted)
                        .hover(move |this| this.text_color(copied))
                        .child(Icon::new(IconName::Copy).size(px(13.)))
                        .managed_tooltip(|window, cx| Tooltip::new("Copy").build(window, cx))
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()))),
                ),
        )
        .children(block.highlighted.iter().map(|(text, highlights)| code_line(text, highlights, t)))
        .into_any_element()
}

/// One highlighted line of a code block.
fn code_line(text: &SharedString, highlights: &[(Range<usize>, HighlightStyle)], t: &Tokens) -> Div {
    div()
        .w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.code_text)
        .child(StyledText::new(text.clone()).with_highlights(highlights.to_vec()))
}

/// Your message as markdown that keeps its lines as typed: a single line
/// break would otherwise join the lines around it.
fn typed_lines(text: &str) -> SharedString {
    text.replace('\n', "  \n").into()
}

/// A quote a sent message carried, as the chat box's chip showed it: icon,
/// name and lines in blue on a blue tint.
fn sent_chip(quote: &Quote, t: &Tokens) -> AnyElement {
    let (name, label, icon, _) = quote_chip(quote);
    let label = label.trim_start_matches('L').replace('-', "–");
    h_flex()
        .flex_none()
        .gap(px(5.))
        .py(px(2.))
        .pr(px(7.))
        .pl(px(5.))
        .rounded(px(5.))
        .bg(with_alpha(t.blue, 0x24))
        .text_size(px(11.5))
        .text_color(t.blue)
        .child(Icon::new(icon.unwrap_or(IconName::FileText)).size(px(13.)).text_color(t.blue))
        .child(name)
        .when(!label.is_empty(), |this| this.child(label))
        .into_any_element()
}

/// The provider a model id names, for "Can't reach Anthropic", and its
/// status page.
fn provider_of(model: Option<&str>) -> (&'static str, &'static str) {
    let provider = model.and_then(|model| model.split_once('/')).map_or("", |(provider, _)| provider);
    match provider {
        "anthropic" | "anthropic-api" => ("Anthropic", "https://status.anthropic.com"),
        "openai" | "openai-codex" | "openai-codex-device" => ("OpenAI", "https://status.openai.com"),
        "google" | "google-gemini-cli" | "google-vertex" => ("Google", "https://status.cloud.google.com"),
        "openrouter" => ("OpenRouter", "https://status.openrouter.ai"),
        _ => ("the model's provider", "https://status.anthropic.com"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use dove_agents::{Diff, Item, ItemId, PlanEntry, PlanStatus, ToolCall, ToolKind, ToolStatus};

    use super::{Diagram, From, Inputs, Row, Span, block_label, build, fence_label, format_tokens, is_intent, retry_delay, said_in, spans, split_quote, summary, without_selection, work_runs};

    fn call(kind: ToolKind, title: &str, path: Option<&str>, status: ToolStatus) -> ToolCall {
        ToolCall {
            id: ItemId::from(title),
            kind,
            title: title.into(),
            status,
            output: String::new(),
            locations: path.map(|path| vec![path.into()]).unwrap_or_default(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        }
    }

    #[test]
    fn a_bubble_leaves_out_the_selection_sent_along() {
        let sent = "also add a test for 0 ms\n\n`crates/dove-git/src/gutter.rs:46-48`\n`src/main.rs:3`";
        assert_eq!(without_selection(sent), "also add a test for 0 ms");
        // Code you wrote in backticks stays, and so does a bare selection.
        assert_eq!(without_selection("rename `foo` to `bar`"), "rename `foo` to `bar`");
        assert_eq!(without_selection("`src/main.rs:3`"), "`src/main.rs:3`");
    }

    #[test]
    fn a_run_splits_where_its_work_changes() {
        let tool = |kind: ToolKind, title: &str| Item::Tool(call(kind, title, None, ToolStatus::Done));
        let items = vec![
            tool(ToolKind::Read, "read: a.rs"),
            tool(ToolKind::Read, "read: b.rs"),
            tool(ToolKind::Edit, "edit: a.rs"),
            tool(ToolKind::Execute, "$ cargo check"),
            tool(ToolKind::Edit, "edit: b.rs"),
        ];
        assert_eq!(work_runs(&items, 0..5), [0..2, 2..3, 3..4, 4..5]);
        assert_eq!(work_runs(&items, 1..3), [1..2, 2..3]);
        // A run the model named stays one row.
        let mut named = items;
        named[0] = tool(ToolKind::Read, "Find the slow walk");
        let all = 0..5;
        assert_eq!(work_runs(&named, all.clone()), [all]);
    }

    #[test]
    fn a_run_reads_as_what_it_did() {
        let read = |path: &str| call(ToolKind::Read, &format!("read: {path}"), Some(path), ToolStatus::Done);
        let (a, b, c) = (read("src/settings.rs"), read("src/gutter.rs"), read("src/lib.rs"));
        assert_eq!(summary(&[&a, &b], (0, 0)), "read settings.rs, gutter.rs");
        assert_eq!(summary(&[&a, &b, &c], (0, 0)), "read 3 files");
        let mut edit = call(ToolKind::Edit, "edit: src/settings.rs", None, ToolStatus::Done);
        edit.diff = Some(Diff { path: "src/settings.rs".into(), old_text: Some(String::new()), new_text: String::new() });
        assert_eq!(summary(&[&a, &edit], (18, 2)), "edited settings.rs · +18 −2");
        let check = call(ToolKind::Execute, "$ cargo check", None, ToolStatus::Done);
        assert_eq!(summary(&[&check], (0, 0)), "ran cargo check · passed");
        let mut editing = call(ToolKind::Edit, "edit: src/gutter.rs", Some("src/gutter.rs"), ToolStatus::Running);
        editing.locations.clear();
        editing.diff = Some(Diff { path: "src/gutter.rs".into(), old_text: None, new_text: String::new() });
        assert_eq!(summary(&[&check, &editing], (0, 0)), "editing gutter.rs");
        let intent = call(ToolKind::Execute, "Built a 48k-file test repo", None, ToolStatus::Done);
        assert_eq!(summary(&[&intent], (0, 0)), "built a 48k-file test repo");
    }

    #[test]
    fn intents_are_told_from_doves_titles() {
        assert!(!is_intent("$ cargo test"));
        assert!(!is_intent("read: src/a.rs"));
        assert!(!is_intent("search: \"fn main\" in src"));
        assert!(is_intent("Recorded a baseline profile"));
        assert!(is_intent("benchmark, runs 1–5"));
    }

    #[test]
    fn fences_split_out_with_their_file_and_lines() {
        let text = "GutterWatcher re-runs the diff:\n\n```rust gutter.rs:36-41\nloop {\n}\n```\nDone.";
        let parts = spans(text);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1], Span::Code { info: "rust gutter.rs:36-41", code: "loop {\n}", open: false });
        assert_eq!(fence_label("rust gutter.rs:36-41"), ("rust".into(), Some("gutter.rs".into()), Some("36–41".into())));
        assert_eq!(fence_label("src/a.rs").1.as_deref(), Some("a.rs"));
        // A fence still streaming is open.
        assert!(matches!(spans("x\n```rust\nlet a")[1], Span::Code { open: true, .. }));
    }

    #[test]
    fn a_mermaid_block_is_drawn_once_its_fence_closes() {
        let text = "The flow:\n\n```mermaid\nflowchart LR\n  A[edit] --> B[diff]\n```\n";
        let Span::Code { info, code, open: false } = spans(text)[1] else { panic!("a closed fence") };
        assert_eq!(block_label(info, false), ("mermaid".into(), Some("mermaid".into()), None));
        assert_eq!(Diagram::parse(code).map(|diagram| diagram.kind_label()), Some("flowchart"));
        // Streaming, the header says it is coming; a named fence keeps its name.
        assert_eq!(block_label("mermaid", true).1.as_deref(), Some("Drawing a diagram…"));
        assert_eq!(block_label("mermaid flow.mmd", false).1.as_deref(), Some("flow.mmd"));
    }

    #[test]
    fn a_reply_quote_shows_apart_from_what_you_wrote() {
        let (quoted, said) = split_quote("> I split it into 4 steps\n> and started 3 agents.\n\nwhy 4 steps?");
        assert_eq!(quoted.as_deref(), Some("I split it into 4 steps and started 3 agents."));
        assert_eq!(said, "why 4 steps?");
        assert_eq!(split_quote("plain").0, None);
    }

    #[test]
    fn retries_say_how_long_they_wait() {
        assert_eq!(retry_delay("overloaded. Retrying in 8 s (attempt 1 of 5)."), Some(Duration::from_secs(8)));
        assert_eq!(retry_delay("x. Retrying in 500 ms (attempt 1 of 5)."), Some(Duration::from_millis(500)));
        assert_eq!(retry_delay("nothing"), None);
        assert_eq!(format_tokens(6_200), "6k");
        assert_eq!(format_tokens(188_400), "188k");
        assert_eq!(format_tokens(950), "950");
    }

    #[test]
    fn the_task_chat_hands_work_out_on_the_plan_card_and_hides_running_agent_work() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let user = |id: &str| Item::User { id: id.into(), text: "go".into(), attachments: Vec::new() };
        let say = |id: &str| Item::Assistant { id: id.into(), text: "ok".into() };
        let task = Item::Tool(call(ToolKind::Task, "task", None, ToolStatus::Done));
        // The plan tool's own call comes with the plan it set.
        let planning = Item::Tool(call(ToolKind::Think, "plan", None, ToolStatus::Done));
        let items = [
            user("u"),
            say("a"),
            planning,
            Item::Plan { id: "p".into(), entries: vec![PlanEntry { text: "x".into(), status: PlanStatus::Pending }] },
            task,
        ];
        let times = [at(0), at(1), at(2), at(2), at(3)];
        let worker = [
            Item::Tool(call(ToolKind::Read, "read: a.rs", Some("a.rs"), ToolStatus::Done)),
            say("w"),
            Item::Tool(call(ToolKind::Edit, "edit: a.rs", Some("a.rs"), ToolStatus::Running)),
        ];
        let worker_times = [at(10), at(11), at(12)];
        let inputs = Inputs {
            items: &items,
            times: &times,
            working: false,
            task: true,
            agents: vec![(&worker, &worker_times, true)],
            context: 0.38,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        };
        let rows = build(&inputs);
        assert_eq!(
            rows,
            [
                Row::User { item: 0, user: 0 },
                Row::Reply { item: 1 },
                Row::Plan,
                // The worker's finished read shows; the edit it is on is the plan's.
                Row::Work { from: From::Agent(0), range: 0..1 },
            ]
        );
        // Finished, its edit is the plan's "lines to keep": no row of its own.
        let edited = [
            Item::Tool(call(ToolKind::Read, "read: a.rs", Some("a.rs"), ToolStatus::Done)),
            say("w"),
            Item::Tool(call(ToolKind::Edit, "edit: a.rs", Some("a.rs"), ToolStatus::Done)),
        ];
        let finished = build(&Inputs { agents: vec![(&edited, &worker_times, false)], brief: None, ..inputs });
        assert_eq!(finished, [Row::User { item: 0, user: 0 }, Row::Reply { item: 1 }, Row::Plan, Row::Work { from: From::Agent(0), range: 0..1 }]);
        // A rewind hides what it drops, with its Undo line: the agents it
        // started, their plan and their work too.
        let rewound = build(&Inputs { rewound_from: Some(1), ..inputs });
        assert_eq!(rewound, [Row::User { item: 0, user: 0 }, Row::Rewound]);
        // An agent's own chat: its assignment is the brief, not a message.
        let worker_chat = [user("assignment"), say("done")];
        let agent_chat = build(&Inputs {
            items: &worker_chat,
            times: &times[..2],
            working: false,
            task: false,
            agents: Vec::new(),
            context: 0.38,
            rewound_from: None,
            brief: Some("From the plan: x".into()),
            said: &[],
            now: at(20),
        });
        assert_eq!(agent_chat, [Row::Brief("From the plan: x".into()), Row::Reply { item: 1 }]);
    }

    #[test]
    fn a_working_task_shows_it_is_at_work_from_the_start() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let user = Item::User { id: "u".into(), text: "go".into(), attachments: Vec::new() };
        let say = |text: &str| Item::Assistant { id: "a".into(), text: text.into() };
        let times = [at(0), at(1), at(2), at(3)];
        let rows = |items: &[Item]| {
            build(&Inputs {
                items,
                times: &times[..items.len()],
                working: true,
                task: true,
                agents: Vec::new(),
                context: 0.1,
                rewound_from: None,
                brief: None,
                said: &[],
                now: at(20),
            })
        };
        // Only your message so far, or an answer with no text yet: the
        // skeleton of its reply, not an empty chat over Stop.
        assert_eq!(rows(std::slice::from_ref(&user)), [Row::User { item: 0, user: 0 }, Row::Thinking { range: 1..1 }]);
        assert_eq!(rows(&[user.clone(), say(" ")]), [Row::User { item: 0, user: 0 }, Row::Thinking { range: 2..2 }]);
        // Its reply streaming says enough.
        assert_eq!(rows(&[user.clone(), say("It refreshes")]), [Row::User { item: 0, user: 0 }, Row::Reply { item: 1 }]);
        // An edit it finished, thinking what's next: still at work.
        let edited = Item::Tool(call(ToolKind::Edit, "edit: a.rs", Some("a.rs"), ToolStatus::Done));
        assert_eq!(rows(&[user.clone(), edited]), [Row::User { item: 0, user: 0 }, Row::Thinking { range: 1..2 }]);
        // Waiting on the agents it started: the plan shows them at work.
        let task = Item::Tool(call(ToolKind::Task, "task", None, ToolStatus::Running));
        assert_eq!(rows(&[user.clone(), say("Split it"), task]), [Row::User { item: 0, user: 0 }, Row::Reply { item: 1 }, Row::Plan]);
    }

    #[test]
    fn your_message_to_an_agent_shows_where_its_briefing_handed_it_over() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let user = |text: &str| Item::User { id: "u".into(), text: text.into(), attachments: Vec::new() };
        let say = |text: &str| Item::Assistant { id: "a".into(), text: text.into() };
        let briefing = "<flock-briefing>\nNew messages for @Worker.\n- Message #2 from @Flock: check the docs first\n- Message #3 from @Flock: for 0 ms, treat it as off\n</flock-briefing>";
        let items = [
            user("assignment"),
            Item::Tool(call(ToolKind::Read, "read: a.rs", Some("a.rs"), ToolStatus::Done)),
            user(briefing),
            say("Got it"),
        ];
        let times = [at(0), at(1), at(2), at(3)];
        // Sent with a line break; the briefing folds it.
        let said = ["for 0 ms, treat it\nas off".to_string()];
        let rows = build(&Inputs {
            items: &items,
            times: &times,
            working: false,
            task: false,
            agents: Vec::new(),
            context: 0.38,
            rewound_from: None,
            brief: Some("From the plan: x".into()),
            said: &said,
            now: at(20),
        });
        // The lead's own mail stays out; yours is between the read and the answer.
        let at_row = |wanted: fn(&Row) -> bool| rows.iter().position(wanted).unwrap();
        let said_row = at_row(|row| matches!(row, Row::Said(_)));
        assert_eq!(rows[said_row], Row::Said("for 0 ms, treat it\nas off".into()));
        assert_eq!(rows.iter().filter(|row| matches!(row, Row::Said(_))).count(), 1);
        assert!(at_row(|row| matches!(row, Row::Work { .. })) < said_row);
        assert!(said_row < at_row(|row| matches!(row, Row::Reply { .. })));
    }

    #[test]
    fn a_long_message_cut_in_its_briefing_is_still_yours() {
        let briefing = "<flock-briefing>\n- Message #5 from @Flock [ack requested: `ack` 5]: make it configurable… (cut; `inbox` has the rest)\n</flock-briefing>";
        let said = ["make it configurable per project".to_string()];
        assert_eq!(said_in(briefing, &said), [gpui_kit::SharedString::from("make it configurable per project")]);
        // Only a briefing carries mail.
        assert!(said_in("- Message #5 from @Flock: make it configurable per project", &said).is_empty());
    }

    #[test]
    fn a_call_you_said_no_to_is_its_outcome_not_a_failed_run() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let say = |text: &str| Item::Assistant { id: text.into(), text: text.into() };
        let mut bench = call(ToolKind::Execute, "$ cargo bench -p dove-git gutter", None, ToolStatus::Failed);
        bench.output = format!("{}A full bench takes too long.", dove_agent::approval::SAID_NO);
        let items = [
            Item::User { id: "u".into(), text: "assignment".into(), attachments: Vec::new() },
            say("To check the wait"),
            Item::Tool(bench),
            say("OK, cargo test instead"),
            Item::Tool(call(ToolKind::Execute, "$ cargo test -p dove-git typing_big_file", None, ToolStatus::Done)),
        ];
        let times = [at(0), at(1), at(2), at(3), at(4)];
        let rows = build(&Inputs {
            items: &items,
            times: &times,
            working: false,
            task: false,
            agents: Vec::new(),
            context: 0.38,
            rewound_from: None,
            brief: Some("From the plan: x".into()),
            said: &[],
            now: at(20),
        });
        assert!(rows.contains(&Row::Outcome { from: From::Shown, item: 2 }));
        assert!(!rows.iter().any(|row| matches!(row, Row::Work { range, .. } if range.contains(&2))), "{rows:?}");
        assert!(rows.iter().any(|row| matches!(row, Row::Work { range, .. } if range.contains(&4))), "{rows:?}");
    }
}
