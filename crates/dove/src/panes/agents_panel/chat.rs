//! A task's chat as the agents panel draws it (frames "Dove IDE · Code
//! view", "· scrolled up, plan pinned", "Agents panel · a long task" and
//! "Chat · message interactions"): your messages as blue bubbles on the
//! right, the AI's replies as plain text (markdown, with code blocks under
//! a file-and-lines header and Copy, and ```` ```mermaid ```` blocks drawn
//! as diagrams), a day line where a conversation picks up again, the Plan
//! card where the work was handed out, and each stretch of work as one work
//! log ([`super::steps`]): "Working 24s" over its steps as they arrive,
//! folded to "Worked 38s · read 2 files · 1 search" and the files it
//! changed once the answer comes. An agent's finished work shows in the
//! task's chat with its role's mark; its own chat ("Click an agent in the
//! plan") shows every log of it and ends on what it handed back ("✓ Handed
//! in its result").
//!
//! A provider that doesn't answer shows "Can't reach Anthropic" with the
//! retry's countdown; a message that never left is marked with Retry and
//! Edit. Near a full context a card offers to compact.
//!
//! The rows are rebuilt from the session's items whenever its structure
//! changes ([`build`], pure); streamed text only grows a reply's markdown.

use std::{
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use dove_agents::{Item, NoticeLevel, Status, ToolCall, ToolKind, ToolStatus};
use gpui_kit::assets::IconName;
use gpui_kit::base::TextSelectionHandle;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    scroll::{Scrollbar, ScrollbarMode, ScrollbarThumbStyle},
    text::{TextView, TextViewMotion, TextViewState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    steps::{changes_files, hands_in, hands_out, is_work, shows_image, stands_alone},
    task_view::{TaskView, turn_runs},
};
use crate::{
    agents::AgentSession,
    chrome::hover_card::{CodeLine, highlight_lines},
    diagram::Diagram,
    display_fmt::format_rounded_tokens,
    kit::{Btn, Control as _, Role, SelectableStyledText, flatten_code_lines, ring},
    panes::agent::{
        code_context::{self, Quote, Source},
        composer::quote_chip,
        turns::{self, Part, Shape},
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
    /// Your message; `user` is its place among the transcript's user
    /// messages, the runtime's included (rewinds name it by that).
    User {
        item: usize,
        user: usize,
    },
    /// What you wrote to an agent, where it read it: a line of the briefing
    /// the runtime handed it over in. `item` is the source session item index
    /// and `ordinal` disambiguates multiple messages within one briefing item.
    Said {
        item: usize,
        ordinal: usize,
        text: SharedString,
    },
    Reply {
        item: usize,
    },
    /// A stretch of work as one work log: the thinking and tool calls of
    /// item `range` of `from`'s transcript; `live` while it is the one at
    /// work (open, its time ticking), else folded under what it did.
    Log {
        from: From,
        range: Range<usize>,
        live: bool,
    },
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
    Outcome {
        from: From,
        item: usize,
    },
    /// What an agent handed back (its `yield`), in its own chat: item
    /// `item`, the call.
    Result {
        item: usize,
    },
    /// A call that shows as a card of its own between the logs (a web
    /// search, a test run): item `item` of `from`'s transcript.
    Card {
        from: From,
        item: usize,
    },
    /// Collapsible boundary where a `/btw` side thread forked off its parent.
    ForkDivider {
        messages: usize,
        expanded: bool,
    },
    /// A finished compaction boundary: turns before item `at` were condensed
    /// into handoff notes (`index` into `AgentSession::compactions`). When
    /// rendered inside an expanded [`Row::CompactedGroup`], `grouped` holds
    /// its 1-based ordinal in that run.
    Compacted {
        index: usize,
        at: usize,
        expanded: bool,
        grouped: Option<usize>,
    },
    /// A run of 2 or more consecutive finished compaction dividers collapsed
    /// into one pill (`indices` into `AgentSession::compactions`). When
    /// `expanded` is true, it renders as a collapse divider directly below
    /// the individual [`Row::Compacted`] rows in `indices` so the toggle
    /// stays in view under `ListAlignment::Bottom`.
    CompactedGroup {
        indices: Vec<usize>,
        expanded: bool,
    },
    /// Live progress banner while the session is compacting its context.
    Compacting,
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
    // The user messages before the one at hand, and the item they are
    // counted up to: every `Item::User`, the runtime's too (a briefing, a
    // reminder), as a rewind counts them.
    let (mut user, mut counted) = (0, 0);
    let mut plan_shown = false;
    let has_plan_entries = items
        .iter()
        .rev()
        .find_map(|item| match item {
            Item::Plan { entries, .. } => Some(!entries.is_empty()),
            _ => None,
        })
        .unwrap_or(false);
    let has_plan_content = has_plan_entries || !inputs.agents.is_empty();
    let mut last_time: Option<SystemTime> = None;
    let turn_count = parts.len();
    // Whether the end of the chat already shows the lead at work: its
    // reply streaming, the run it is on, a card, a retry or agents it
    // handed the work to.
    let mut live = false;
    for (turn_ix, turn) in parts.iter().enumerate() {
        let last_turn = turn_ix + 1 == turn_count;
        for part in &logs_of(&turn.parts, &shapes, items) {
            match part {
                Part::User(ix) => {
                    user += items[counted..*ix].iter().filter(|item| matches!(item, Item::User { .. })).count();
                    counted = *ix;
                    // An agent's first message is its assignment, which the
                    // brief over its chat shows.
                    if user == 0 && inputs.brief.is_some() {
                        continue;
                    }
                    if let Some(label) = last_time.and_then(|before| day_line(before, time(*ix), inputs.now)) {
                        rows.push((time(*ix), Row::Day(label)));
                    }
                    // What you wrote to an agent whose turn was over: it went
                    // on with it, and its chat shows it as you wrote it.
                    if let Some(Item::User { text, .. }) = items.get(*ix)
                        && let Some(said) = text.strip_prefix(dove_agent::subagent::registry::USER_WROTE)
                    {
                        rows.push((time(*ix), Row::Said { item: *ix, ordinal: 0, text: SharedString::from(said.trim().to_string()) }));
                        continue;
                    }
                    rows.push((time(*ix), Row::User { item: *ix, user }));
                }
                Part::Work(range) => {
                    let calls: Vec<&ToolCall> = items[range.clone()]
                        .iter()
                        .filter_map(|item| match item {
                            Item::Tool(call) => Some(call),
                            _ => None,
                        })
                        .collect();
                    // Handing work out is the plan card's, once there is a plan
                    // or started agent to show (a failed or still-empty task
                    // call never emits an empty "0 of 0 done" Plan card).
                    if calls.iter().any(|call| call.kind == ToolKind::Task && call.status != ToolStatus::Failed)
                        && inputs.task
                        && has_plan_content
                        && !plan_shown
                    {
                        plan_shown = true;
                        rows.push((time(range.start), Row::Plan));
                    }
                    let live_run = last_turn && inputs.working && range.end == end;
                    live |= live_run;
                    // Waiting on the agents it started: the plan shows
                    // them at it, not a log at work.
                    let waits_on_agents = inputs.task
                        && has_plan_content
                        && calls.iter().any(|call| hands_out(call) && matches!(call.status, ToolStatus::Running | ToolStatus::Pending));
                    let steps = range.clone().any(|ix| match &items[ix] {
                        Item::Thinking { text, .. } => !text.trim().is_empty(),
                        Item::Tool(call) => is_work(call),
                        _ => false,
                    });
                    // The log, then your messages and what came of its
                    // requests among its items, in item order.
                    let mut found: Vec<(usize, Row)> = Vec::new();
                    let live_log = live_run && !waits_on_agents;
                    if live_log || steps {
                        found.push((range.start, Row::Log { from: From::Shown, range: range.clone(), live: live_log }));
                    }
                    for ix in range.clone() {
                        if let Item::User { text, .. } = &items[ix] {
                            found.extend(
                                said_in(text, inputs.said)
                                    .into_iter()
                                    .enumerate()
                                    .map(|(ordinal, text)| (ix, Row::Said { item: ix, ordinal, text })),
                            );
                        }
                    }
                    for ix in range.clone() {
                        if let Item::Tool(call) = &items[ix]
                            && crate::approvals::outcome(call).is_some()
                        {
                            found.push((ix, Row::Outcome { from: From::Shown, item: ix }));
                        }
                    }
                    // What an agent handed back ends its own chat's work.
                    if !inputs.task {
                        for ix in range.clone() {
                            if let Item::Tool(call) = &items[ix]
                                && hands_in(call)
                            {
                                found.push((ix, Row::Result { item: ix }));
                            }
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
                    if inputs.task && has_plan_content && !plan_shown {
                        plan_shown = true;
                        rows.push((time(*ix), Row::Plan));
                    }
                }
                Part::Notice(ix) => {
                    let retrying =
                        matches!(&items[*ix], Item::Notice { level: NoticeLevel::Warning, text, .. } if retry_delay(text).is_some());
                    // Only the retry still waiting shows; a later answer
                    // ends it.
                    if retrying {
                        if inputs.working && *ix + 1 == end {
                            live = true;
                            rows.push((time(*ix), Row::Retrying(*ix)));
                        }
                    } else if !super::steps::pause_said_again(items, *ix) {
                        live = false;
                        rows.push((time(*ix), Row::Notice(*ix)));
                    }
                }
                // A card of its own; the other cards `logs_of` joined to
                // the work around them.
                Part::Card(ix) => {
                    live |= last_turn && inputs.working && *ix + 1 == end;
                    rows.push((time(*ix), Row::Card { from: From::Shown, item: *ix }));
                }
            }
            if let Some((at, _)) = rows.last() {
                last_time = Some(*at);
            }
        }
    }
    // At work with nothing to show for it yet (only your message so far):
    // the log at work, "Working 2s", so the chat doesn't sit still over
    // the Stop button.
    if inputs.working && !live && inputs.rewound_from.is_none() {
        rows.push((inputs.now, Row::Log { from: From::Shown, range: end..end, live: true }));
    }
    // Rewound: the agents came after what stays (the kept part would have
    // drawn their plan), so their plan and work go with the rest.
    if inputs.task && !plan_shown && !inputs.agents.is_empty() && inputs.rewound_from.is_none() {
        rows.push((inputs.now, Row::Plan));
    }
    let cut = inputs.rewound_from.map(|_| time(end));
    // Agents' finished logs, each where it happened. A log that only
    // edited files is the plan's "4 lines to keep" and the changes, not a
    // row of its own.
    for (agent, (agent_items, agent_times, agent_working)) in inputs.agents.iter().enumerate() {
        let shapes = turns::shapes(agent_items);
        let parts: Vec<Part> = turns::turns(&shapes).into_iter().flat_map(|turn| logs_of(&turn.parts, &shapes, agent_items)).collect();
        // Its cards of their own, each where it happened.
        for part in &parts {
            if let Part::Card(item) = part {
                let at = agent_times.get(*item).copied().unwrap_or(inputs.now);
                if cut.is_none_or(|cut| at < cut) {
                    let place = rows.partition_point(|(time, _)| *time <= at);
                    rows.insert(place, (at, Row::Card { from: From::Agent(agent), item: *item }));
                }
            }
        }
        let runs: Vec<Range<usize>> = parts
            .into_iter()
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
            rows.insert(place, (at, Row::Log { from: From::Agent(agent), range, live: false }));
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

/// First shown-session item index a row corresponds to, if any.
fn row_item(row: &Row) -> Option<usize> {
    match row {
        Row::User { item, .. }
        | Row::Said { item, .. }
        | Row::Reply { item }
        | Row::Notice(item)
        | Row::Retrying(item)
        | Row::Image(item)
        | Row::Result { item } => Some(*item),
        Row::Log { from: From::Shown, range, .. } => Some(range.start),
        Row::Outcome { from: From::Shown, item } | Row::Card { from: From::Shown, item } => Some(*item),
        Row::Compacted { at, .. } => Some(*at),
        _ => None,
    }
}

/// Insert finished compaction dividers at each compaction's `at` item and
/// append a live [`Row::Compacting`] banner when a compaction is in flight.
pub(super) fn with_compactions(mut rows: Vec<Row>, item_limit: usize, compactions: &[(usize, bool)], compacting: bool) -> Vec<Row> {
    let trailing_start =
        |rows: &[Row]| rows.iter().position(|row| matches!(row, Row::Compacting | Row::Rewound | Row::Context)).unwrap_or(rows.len());
    let mut search_from = 0usize;
    for (index, &(at, expanded)) in compactions.iter().enumerate() {
        if at > item_limit {
            continue;
        }
        let limit = trailing_start(&rows);
        let insert_at = rows[search_from..limit]
            .iter()
            .position(|row| row_item(row).is_some_and(|ix| ix >= at))
            .map_or(limit, |offset| search_from + offset);
        rows.insert(insert_at, Row::Compacted { index, at, expanded, grouped: None });
        search_from = insert_at + 1;
    }
    if compacting {
        let insert_at = trailing_start(&rows);
        rows.insert(insert_at, Row::Compacting);
    }
    rows
}

/// Partition inherited parent items behind a collapsible [`Row::ForkDivider`]
/// when showing a `/btw` side thread.
fn partition_fork(rows: Vec<Row>, forked: Option<(usize, usize)>, show_inherited: bool) -> Vec<Row> {
    let Some((forked_items, forked_messages)) = forked.filter(|(items, _)| *items > 0) else {
        return rows;
    };
    let mut inherited = Vec::new();
    let mut after = Vec::new();
    let mut passed_fork = false;
    for row in rows {
        if matches!(row, Row::Compacting | Row::Context | Row::Rewound) {
            after.push(row);
            continue;
        }
        if !passed_fork && row_item(&row).is_some_and(|ix| ix >= forked_items) {
            passed_fork = true;
        }
        if passed_fork {
            after.push(row);
        } else {
            inherited.push(row);
        }
    }
    let mut out = Vec::with_capacity(after.len() + 1 + if show_inherited { inherited.len() } else { 0 });
    if show_inherited {
        out.extend(inherited);
    }
    out.push(Row::ForkDivider { messages: forked_messages, expanded: show_inherited });
    out.extend(after);
    out
}

/// Collapse runs of 2 or more consecutive [`Row::Compacted`] dividers into a
/// single [`Row::CompactedGroup`] row. Groups start collapsed unless their
/// first compaction index is in `open_groups`; when expanded, the individual
/// [`Row::Compacted`] rows appear above the group's collapse divider (matching
/// [`Row::ForkDivider`]) so the toggle stays anchored under
/// `ListAlignment::Bottom`.
fn collapse_compactions(rows: Vec<Row>, open_groups: &HashSet<usize>) -> Vec<Row> {
    let mut out = Vec::with_capacity(rows.len());
    let mut iter = rows.into_iter().peekable();
    while let Some(row) = iter.next() {
        if !matches!(row, Row::Compacted { .. }) {
            out.push(row);
            continue;
        }
        let mut run = vec![row];
        while matches!(iter.peek(), Some(Row::Compacted { .. })) {
            if let Some(next) = iter.next() {
                run.push(next);
            }
        }
        if run.len() == 1 {
            if let Some(single) = run.pop() {
                out.push(single);
            }
            continue;
        }
        let indices: Vec<usize> = run
            .iter()
            .filter_map(|row| match row {
                Row::Compacted { index, .. } => Some(*index),
                _ => None,
            })
            .collect();
        let expanded = indices.first().is_some_and(|first| open_groups.contains(first));
        if expanded {
            for (offset, mut row) in run.into_iter().enumerate() {
                if let Row::Compacted { grouped, .. } = &mut row {
                    *grouped = Some(offset + 1);
                }
                out.push(row);
            }
        }
        out.push(Row::CompactedGroup { indices, expanded });
    }
    out
}

/// [`build`], partitioning inherited parent items behind a collapsible
/// [`Row::ForkDivider`] when showing a `/btw` side thread.
#[cfg(test)]
pub(super) fn build_with_fork(inputs: &Inputs, forked: Option<(usize, usize)>, show_inherited: bool) -> Vec<Row> {
    partition_fork(build(inputs), forked, show_inherited)
}

/// Full chat row list: [`build`], compaction dividers/banner, optional `/btw`
/// fork partitioning, and collapsing of consecutive compaction dividers.
pub(super) fn build_chat(
    inputs: &Inputs,
    compactions: &[(usize, bool)],
    open_compaction_groups: &HashSet<usize>,
    compacting: bool,
    forked: Option<(usize, usize)>,
    show_inherited: bool,
) -> Vec<Row> {
    let item_limit = inputs.rewound_from.unwrap_or(inputs.items.len()).min(inputs.items.len());
    let rows = with_compactions(build(inputs), item_limit, compactions, compacting);
    let rows = partition_fork(rows, forked, show_inherited);
    collapse_compactions(rows, open_compaction_groups)
}

/// A turn's parts with each tool card joined to the work around it: a
/// stretch of work is one log, a card's call (and the further files it
/// covers) a step of it. A card its kind draws on its own
/// ([`stands_alone`]) stays a part of its own, between the logs; a
/// screenshot a step shows ([`shows_image`]) is the log's.
fn logs_of(parts: &[Part], shapes: &[Shape], items: &[Item]) -> Vec<Part> {
    let joins = |at: usize| matches!(shapes[at], Shape::Blank | Shape::Covered) || (shapes[at] == Shape::Image && shows_image(items, at));
    let mut merged: Vec<Part> = Vec::new();
    for part in parts {
        let range = match part {
            Part::Card(ix) if matches!(items.get(*ix), Some(Item::Tool(call)) if stands_alone(call)) => {
                merged.push(part.clone());
                continue;
            }
            Part::Image(ix) if shows_image(items, *ix) => {
                if let Some(Part::Work(last)) = merged.last_mut()
                    && (last.end..*ix).all(joins)
                {
                    last.end = ix + 1;
                }
                continue;
            }
            Part::Work(range) => range.clone(),
            Part::Card(ix) => *ix..(*ix + 1..shapes.len()).find(|at| shapes[*at] != Shape::Covered).unwrap_or(shapes.len()),
            other => {
                merged.push(other.clone());
                continue;
            }
        };
        if let Some(Part::Work(last)) = merged.last_mut()
            && last.end <= range.start
            && (last.end..range.start).all(joins)
        {
            last.end = range.end;
            continue;
        }
        merged.push(Part::Work(range));
    }
    merged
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

/// Approximate characters per visual line inside a 240–250 px user bubble
/// (`12.5 px` text, `11 px` horizontal padding each side).
const USER_CHARS_PER_LINE: usize = 32;
/// User messages estimated to wrap past this many visual lines offer a
/// collapse/expand toggle (and start collapsed when the setting is on).
const USER_COLLAPSE_AFTER_LINES: usize = 6;
/// How many visual lines a collapsed user message shows before the toggle.
const USER_COLLAPSED_LINES: usize = 5;

/// A sent bubble's padding, left and right together.
const SENT_PADDING: f32 = 22.;
/// How much of the chat's width a bubble with pictures takes, up to what its
/// pictures need.
const SENT_SHARE: f32 = 0.85;
/// The most room pictures you sent take, however wide the chat is.
const SENT_PICTURE_WIDTH: f32 = 640.;
const SENT_PICTURE_HEIGHT: f32 = 420.;

/// How one picture you sent is drawn: the widest it gets, and its width over
/// its height. It shows whole, except one so long or so wide that nothing in
/// it could be made out: that one shows its middle.
fn sent_picture_shape(size: Option<(u32, u32)>) -> (f32, f32) {
    let (width, height) = match size {
        Some((width, height)) if width > 0 && height > 0 => (width as f32, height as f32),
        _ => (SENT_PICTURE_WIDTH, 400.),
    };
    let ratio = (width / height).clamp(0.5, 5.);
    (width.min(SENT_PICTURE_WIDTH).min(SENT_PICTURE_HEIGHT * ratio).max(56.), ratio)
}

/// The box of one picture you sent: as wide as its bubble allows up to
/// `widest`, its height following.
fn sent_picture_box(widest: f32, ratio: f32) -> Div {
    div().relative().w_full().max_w(px(widest)).aspect_ratio(ratio)
}

/// What holds the `count` pictures of a message you sent: one across the
/// bubble, more as a grid.
fn sent_picture_grid(count: usize) -> Div {
    let columns = match count {
        1 => 1,
        2 | 4 => 2,
        _ => 3,
    };
    div().grid().grid_cols(columns).w_full().gap(px(4.)).pt(px(2.))
}

/// How wide a bubble whose pictures get `pictures` px wide may grow.
fn sent_bubble_widest(base: f32, pictures: f32) -> f32 {
    (pictures + SENT_PADDING).max(base)
}

/// Your message's bubble, `base` px wide; with pictures (`pictures`: the
/// widest they get) it grows with the chat.
fn sent_bubble_box(base: f32, pictures: Option<f32>) -> Div {
    v_flex().map(|this| match pictures {
        Some(pictures) => this.w(relative(SENT_SHARE)).min_w(px(base)).max_w(px(sent_bubble_widest(base, pictures))),
        None => this.w(px(base)),
    })
}

/// About how many characters fit a line of [`sent_bubble_box`] in a chat
/// `row` px wide.
fn sent_chars_per_line(base: f32, pictures: Option<f32>, row: f32) -> usize {
    let width = pictures.map_or(base, |pictures| (row * SENT_SHARE).min(sent_bubble_widest(base, pictures)).max(base));
    ((width - SENT_PADDING) / (base - SENT_PADDING) * USER_CHARS_PER_LINE as f32) as usize
}

/// User preference (`Settings › Appearance › Chat`): whether long messages you
/// send start collapsed.
pub(super) fn collapse_long_messages_setting() -> bool {
    crate::settings::store::get(crate::pages::settings::appearance::COLLAPSE_LONG_MESSAGES, None)
}

/// Estimated visual line count of `text` inside a chat user bubble,
/// accounting for markdown syntax that `TextView::markdown` hides when
/// rendering (link destinations, reference definitions, inline formatting
/// markers, and code fence delimiters).
pub(super) fn estimated_visual_lines(text: &str) -> usize {
    estimated_lines_of(text, USER_CHARS_PER_LINE)
}

/// [`estimated_visual_lines`] in a bubble that fits `per_line` characters.
fn estimated_lines_of(text: &str, per_line: usize) -> usize {
    let trimmed = text.trim_end();
    if trimmed.trim().is_empty() {
        return 0;
    }
    let mut total = 0;
    let mut in_fence: Option<(char, usize)> = None;
    for line in trimmed.lines() {
        if let Some((fence_ch, fence_len)) = in_fence {
            if is_closing_fence(line, fence_ch, fence_len) {
                in_fence = None;
                continue;
            }
            let chars = line.chars().count();
            total += if chars == 0 { 1 } else { chars.div_ceil(per_line) };
            continue;
        }
        if let Some(fence) = opening_fence(line) {
            in_fence = Some(fence);
            continue;
        }
        if is_link_ref_definition(line) {
            continue;
        }
        let body = strip_block_prefix(line);
        let chars = visible_markdown_inline_chars(body, 0);
        total += if chars == 0 { 1 } else { chars.div_ceil(per_line) };
    }
    total
}

/// Opening fenced code block delimiter (```` ``` ```` or `~~~`, up to 3 leading spaces).
fn opening_fence(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == ch).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed[count..];
    // Backtick fence info strings cannot contain backticks (else it's an inline code span).
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, count))
}

/// Closing fenced code block delimiter matching `fence_ch` with at least `fence_len` chars.
fn is_closing_fence(line: &str, fence_ch: char, fence_len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let count = trimmed.chars().take_while(|c| *c == fence_ch).count();
    count >= fence_len && trimmed[count..].trim().is_empty()
}

/// CommonMark link reference definition (`[label]: https://...`), which renders
/// no visible text.
fn is_link_ref_definition(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 || !trimmed.starts_with('[') {
        return false;
    }
    let Some(close) = trimmed[1..].find("]:") else {
        return false;
    };
    let label = &trimmed[1..1 + close];
    if label.trim().is_empty() || label.contains('[') || label.contains(']') {
        return false;
    }
    let rest = &trimmed[1 + close + 2..];
    !rest.trim().is_empty() && rest.starts_with(char::is_whitespace)
}

/// Strip leading blockquote (`> `) and ATX heading (`### `) syntax markers.
fn strip_block_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            break;
        }
        if let Some(after) = trimmed.strip_prefix('>') {
            line = after.strip_prefix(' ').unwrap_or(after);
        } else {
            break;
        }
    }
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() <= 3 && trimmed.starts_with('#') {
        let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
        if hashes <= 6 {
            let rest = &trimmed[hashes..];
            if rest.is_empty() || rest.starts_with([' ', '\t']) {
                let heading = rest.trim_start_matches([' ', '\t']);
                let no_trailing = heading.trim_end_matches([' ', '\t']);
                let without_hashes = no_trailing.trim_end_matches('#');
                if without_hashes.is_empty() || without_hashes.ends_with([' ', '\t']) {
                    return without_hashes.trim_end_matches([' ', '\t']);
                }
                return heading;
            }
        }
    }
    line
}

/// Count visible characters in an inline markdown line after collapsing
/// `[label](url)` / `[label][ref]` / `![alt](url)` to their labels and
/// stripping balanced inline formatting delimiters (`**`, `*`, `__`, `_`, `~~`,
/// `` ` ``, `\`, and `<url>`).
fn visible_markdown_inline_chars(text: &str, depth: usize) -> usize {
    const MAX_DEPTH: usize = 8;
    if depth >= MAX_DEPTH {
        return text.chars().count();
    }
    let bytes = text.as_bytes();
    let has_links = text.contains("](") || text.contains("][");
    let mut count = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // Backslash-escaped ASCII punctuation renders as the punctuation character.
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            count += 1;
            i += 2;
            continue;
        }
        // Inline code spans render their contents literally, hiding only the backtick fences.
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|c| **c == b'`').count();
            if let Some(close) = find_closing_backticks(bytes, i + ticks, ticks) {
                let mut inner = &text[i + ticks..close];
                if inner.len() >= 2 && inner.starts_with(' ') && inner.ends_with(' ') && inner.bytes().any(|c| c != b' ') {
                    inner = &inner[1..inner.len() - 1];
                }
                count += inner.chars().count();
                i = close + ticks;
                continue;
            }
            count += ticks;
            i += ticks;
            continue;
        }
        // Inline/reference links and images: `[label](dest)`, `[label][ref]`, `![alt](dest)`.
        if has_links && (b == b'[' || (b == b'!' && bytes.get(i + 1) == Some(&b'['))) {
            let bracket_start = if b == b'!' { i + 1 } else { i };
            if let Some((label, next_i)) = parse_markdown_link(text, bracket_start) {
                count += visible_markdown_inline_chars(label, depth + 1);
                i = next_i;
                continue;
            }
        }
        // Autolinks (`<https://...>`, `<mailto:...>`): hides only `<` and `>`.
        if b == b'<'
            && let Some(rel_close) = text[i + 1..].find('>')
        {
            let inner = &text[i + 1..i + 1 + rel_close];
            if (inner.starts_with("http://") || inner.starts_with("https://") || inner.starts_with("mailto:"))
                && !inner.contains(char::is_whitespace)
                && !inner.contains('<')
            {
                count += inner.chars().count();
                i += rel_close + 2;
                continue;
            }
        }
        // Balanced emphasis / strikethrough delimiters (`*`, `**`, `***`, `_`, `__`, `___`, `~~`).
        if matches!(b, b'*' | b'_' | b'~') {
            let run = bytes[i..].iter().take_while(|c| **c == b).count();
            let valid_run = if b == b'~' { run == 2 } else { run <= 3 };
            let intraword_underscore = b == b'_' && text[..i].chars().next_back().is_some_and(char::is_alphanumeric);
            let opens_non_space = text[i + run..].chars().next().is_some_and(|c| !c.is_whitespace());
            if valid_run
                && !intraword_underscore
                && opens_non_space
                && let Some(close) = find_closing_delim(text, i + run, b, run)
            {
                count += visible_markdown_inline_chars(&text[i + run..close], depth + 1);
                i = close + run;
                continue;
            }
            count += run;
            i += run;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        count += 1;
        i += ch.len_utf8();
    }
    count
}

/// Find the byte index of a closing run of *exact* length `ticks` backticks.
fn find_closing_backticks(bytes: &[u8], mut i: usize, ticks: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|c| **c == b'`').count();
            if run == ticks {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

/// Parse `[label](dest)` or `[label][ref]` starting at `open_bracket` (`[`),
/// returning `(label, byte_index_after_link)`.
fn parse_markdown_link(text: &str, open_bracket: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut i = open_bracket + 1;
    let mut bracket_depth = 0usize;
    let mut close_bracket = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() => i += 2,
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|c| **c == b'`').count();
                if let Some(close) = find_closing_backticks(bytes, i + ticks, ticks) {
                    i = close + ticks;
                } else {
                    i += ticks;
                }
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                if bracket_depth == 0 {
                    close_bracket = Some(i);
                    break;
                }
                bracket_depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let close_bracket = close_bracket?;
    let label = &text[open_bracket + 1..close_bracket];
    match bytes.get(close_bracket + 1) {
        Some(&b'(') => {
            let mut j = close_bracket + 2;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            // Optional angle-bracketed destination: `(<https://...>)`.
            if j < bytes.len() && bytes[j] == b'<' {
                j += 1;
                while j < bytes.len() && bytes[j] != b'>' {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() && bytes[j + 1].is_ascii_punctuation() {
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                if j >= bytes.len() {
                    return None;
                }
                j += 1;
            }
            let mut paren_depth = 0usize;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' if j + 1 < bytes.len() && bytes[j + 1].is_ascii_punctuation() => j += 2,
                    b'(' => {
                        paren_depth += 1;
                        j += 1;
                    }
                    b')' => {
                        if paren_depth == 0 {
                            return Some((label, j + 1));
                        }
                        paren_depth -= 1;
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            None
        }
        Some(&b'[') => {
            let mut j = close_bracket + 2;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' if j + 1 < bytes.len() && bytes[j + 1].is_ascii_punctuation() => j += 2,
                    b'[' => return None,
                    b']' => return Some((label, j + 1)),
                    _ => j += 1,
                }
            }
            None
        }
        _ => None,
    }
}

/// Find the byte index of a closing delimiter run matching `delim` of exact
/// length `run`, skipping inline code spans and escaped punctuation.
fn find_closing_delim(text: &str, start: usize, delim: u8, run: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            i += 2;
            continue;
        }
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|c| **c == b'`').count();
            if let Some(close) = find_closing_backticks(bytes, i + ticks, ticks) {
                i = close + ticks;
            } else {
                i += ticks;
            }
            continue;
        }
        if b == delim {
            let found = bytes[i..].iter().take_while(|c| **c == delim).count();
            if found == run && i > start {
                let prev_non_space = text[..i].chars().next_back().is_some_and(|c| !c.is_whitespace());
                let intraword_underscore = delim == b'_' && text[i + run..].chars().next().is_some_and(char::is_alphanumeric);
                if prev_non_space && !intraword_underscore {
                    return Some(i);
                }
            }
            i += found;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

/// Whether `text` is tall enough to collapse in a user chat bubble.
pub(super) fn user_message_collapsible(text: &str) -> bool {
    estimated_visual_lines(text) > USER_COLLAPSE_AFTER_LINES
}

/// Whether a collapsible user message renders collapsed, given the global
/// preference (`default_collapse`) and any per-message toggle
/// (`override_expanded`: `Some(true)` = expanded, `Some(false)` = collapsed).
pub(super) fn user_message_is_collapsed(default_collapse: bool, override_expanded: Option<bool>) -> bool {
    match override_expanded {
        Some(expanded) => !expanded,
        None => default_collapse,
    }
}

/// Subtle line-count hint shown next to "Show more" when a collapsed message
/// spans many source lines (omitted for single-paragraph messages).
fn user_collapse_hint(text: &str, collapsed: bool) -> Option<SharedString> {
    if !collapsed {
        return None;
    }
    let lines = text.trim_end().lines().count();
    (lines > USER_COLLAPSE_AFTER_LINES).then(|| SharedString::from(format!("{lines} lines")))
}

/// The toggle bar at the bottom of a collapsible user bubble: "Show more"
/// (with optional line count) when collapsed, "Show less" when expanded.
fn user_collapse_toggle(
    id: ElementId,
    collapsed: bool,
    hint: Option<SharedString>,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = if collapsed { "Show more" } else { "Show less" };
    let aria = if collapsed { "Expand message" } else { "Collapse message" };
    let icon = if collapsed { IconName::ChevronDown } else { IconName::ChevronUp };
    let hover = with_alpha(t.blue, 0x24);
    div()
        .w_full()
        .mt(px(2.))
        .pt(px(4.))
        .border_t_1()
        .border_color(with_alpha(t.blue, 0x29))
        .child(
            h_flex()
                .id(id)
                .control(accesskit::Role::Button, aria, t)
                .aria_expanded(!collapsed)
                .w_full()
                .py(px(2.))
                .px(px(4.))
                .rounded(px(5.))
                .gap(px(4.))
                .items_center()
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .text_size(px(11.5))
                .line_height(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.blue)
                .child(Icon::new(icon).size(px(12.)).text_color(t.blue))
                .child(label)
                .when_some(hint, |this, hint| {
                    this.child(div().flex_1())
                        .child(div().text_size(px(11.)).font_weight(FontWeight::NORMAL).text_color(t.text_muted).child(hint))
                })
                .on_click(on_click),
        )
        .into_any_element()
}

/// What you wrote to an agent, in its chat: your message's blue bubble at
/// the right (it was sent through the task, so it has no Edit or Rewind).
pub(super) fn said_bubble(text: SharedString, session: &Entity<AgentSession>, t: &Tokens) -> AnyElement {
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
                    this.child(
                        h_flex().flex_wrap().gap(px(4.)).pt(px(2.)).children(quotes.iter().enumerate().map(|(qix, quote)| {
                            sent_chip(SharedString::from(format!("chat-said-quote-{qix}")), quote, session.clone(), t)
                        })),
                    )
                }),
        )
        .into_any_element()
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

/// The wait of a retry's notice ("… Retrying in 8 s (attempt 1 of 5).",
/// "Retrying in 1m 30s"), every part of it added up.
pub(super) fn retry_delay(text: &str) -> Option<Duration> {
    let mut rest = text.split("Retrying in ").nth(1)?;
    let mut seconds = None;
    loop {
        let part = rest.trim_start();
        let amount: String = part.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let Ok(value) = amount.parse::<f64>() else { break };
        let after = part[amount.len()..].trim_start();
        let unit: String = after.chars().take_while(char::is_ascii_alphabetic).collect();
        let scale = match unit.as_str() {
            "ms" => 0.001,
            "m" | "min" => 60.,
            "h" => 3600.,
            _ => 1.,
        };
        seconds = Some(seconds.unwrap_or(0.) + value * scale);
        rest = &after[unit.len()..];
    }
    seconds.map(Duration::from_secs_f64)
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

/// A reply split into markdown and fenced code blocks, ready to draw.
///
/// Streaming replies advance monotonically: completed prefix spans are locked
/// in `segments[..stable_segments]` (`&text[..stable_bytes]`) and never
/// re-parsed or re-highlighted, while open fenced code blocks incrementally
/// highlight only newly appended lines until the fence closes (#498).
#[derive(Default)]
pub(super) struct Reply {
    /// The text the segments were made from.
    applied: String,
    /// Byte offset into `applied` where all preceding spans are closed and immutable.
    stable_bytes: usize,
    /// Number of leading entries in `segments` that correspond to `applied[..stable_bytes]`.
    stable_segments: usize,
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
    pub language: Option<SharedString>,
    pub name: Option<SharedString>,
    pub lines: Option<SharedString>,
    pub code: SharedString,
    pub highlighted: Vec<CodeLine>,
    /// All lines joined by `'\n'` with byte-offset highlights, fed directly
    /// to [`SelectableStyledText`].
    pub flat_code: SharedString,
    pub flat_highlights: Vec<(Range<usize>, HighlightStyle)>,
    /// The fence is still open (the reply is streaming).
    pub open: bool,
    pub diagram: Option<Diagram>,
    /// How far its lines are scrolled sideways; kept while the block
    /// streams in.
    pub scroll: ScrollHandle,
    /// Window-level selection participant for this block; kept across
    /// streaming appends so dragging doesn't drop mid-stream.
    pub selection: TextSelectionHandle,
}

/// A span of a reply: markdown, or a fence with its info string.
#[derive(Debug, PartialEq)]
enum Span<'a> {
    Text(&'a str),
    Code { info: &'a str, code: &'a str, open: bool },
}

/// Split `text` into markdown and fenced-code spans, returning each span paired
/// with the byte offset in `text` immediately after that span ends.
fn spans_with_offsets(text: &str) -> Vec<(Span<'_>, usize)> {
    let mut out = Vec::new();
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
                        let body = &text[text_start..offset];
                        if !body.trim().is_empty() {
                            out.push((Span::Text(body), offset));
                        }
                    }
                    open = Some((fence, trimmed[fence..].trim(), offset, offset + line.len()));
                }
            }
            Some((fence, info, _, body)) => {
                if trimmed.len() >= fence && trimmed.chars().all(|c| c == '`') {
                    let end = offset + line.len();
                    out.push((Span::Code { info, code: text[body..offset].trim_end_matches('\n'), open: false }, end));
                    open = None;
                    text_start = end;
                }
            }
        }
        offset += line.len();
    }
    match open {
        Some((_, info, _, body)) => {
            out.push((Span::Code { info, code: text[body.min(text.len())..].trim_end_matches('\n'), open: true }, text.len()));
        }
        None if text_start < text.len() => {
            let body = &text[text_start..];
            if !body.trim().is_empty() {
                out.push((Span::Text(body), text.len()));
            }
        }
        None => {}
    }
    out
}

#[cfg(test)]
fn spans(text: &str) -> Vec<Span<'_>> {
    spans_with_offsets(text).into_iter().map(|(span, _)| span).collect()
}

/// Highlight an open streaming code block without corrupting multi-line syntax.
///
/// For intra-line character deltas on large open blocks (> 32 lines), reuse the
/// previous full-context highlights and update only the active trailing line's
/// text. On every newline (or for smaller blocks and closed blocks), run a full
/// tree-sitter pass so multi-line constructs (`/* ... */`, `r#"..."#`, `fn`
/// bodies, Python indentation, JSX) stay exact.
fn highlight_open_incremental(
    prev: Option<&CodeBlock>,
    code: &str,
    language: &str,
    theme: &gpui_kit::component::highlighter::HighlightTheme,
) -> Vec<CodeLine> {
    if let Some(old) = prev
        && old.open
        && old.highlighted.len() > 32
        && code.starts_with(old.code.as_ref())
        && !code[old.code.len()..].contains('\n')
    {
        let mut highlighted = old.highlighted.clone();
        let last_line = match code.rfind('\n') {
            Some(nl) => &code[nl + 1..],
            None => code,
        };
        if let Some(last) = highlighted.last_mut() {
            last.0 = SharedString::from(last_line.to_owned());
            last.1.clear();
            return highlighted;
        }
    }
    highlight_lines(code, language, theme)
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
    /// Whether the segments were made from `text`.
    pub fn shows(&self, text: &str) -> bool {
        self.applied == text
    }

    /// Bring the segments in line with `text` in O(delta) time for monotonic
    /// streaming appends: completed prefix spans stay frozen in
    /// `segments[..stable_segments]`, open text pushes only its delta, and open
    /// fenced code blocks incrementally highlight only newly appended lines
    /// until the fence closes (#498).
    pub fn sync(&mut self, text: &str, fade: &TextViewMotion, cx: &mut App) {
        if self.applied == text {
            return;
        }
        let monotonic = text.starts_with(self.applied.as_str())
            && self.stable_bytes <= self.applied.len()
            && self.stable_segments <= self.segments.len()
            && text.is_char_boundary(self.stable_bytes);
        if !monotonic {
            self.stable_bytes = 0;
            self.stable_segments = 0;
        }
        let theme = gpui_kit::component::ActiveTheme::theme(cx).highlight_theme.clone();
        let base_bytes = self.stable_bytes;
        let base_segments = self.stable_segments;
        let tail_spans = spans_with_offsets(&text[base_bytes..]);
        self.segments.truncate(base_segments + tail_spans.len());
        let last_tail_ix = tail_spans.len().saturating_sub(1);
        let mut new_stable_segments = base_segments;
        let mut new_stable_bytes = base_bytes;

        for (tail_ix, (span, rel_end)) in tail_spans.iter().enumerate() {
            let ix = base_segments + tail_ix;
            match (span, self.segments.get_mut(ix)) {
                (Span::Text(body), Some(Segment::Text { state, applied })) => {
                    if applied.as_str() != *body {
                        match body.strip_prefix(applied.as_str()) {
                            Some(delta) => {
                                let delta = delta.to_string();
                                state.update(cx, |state, cx| state.push_str(&delta, cx));
                                applied.push_str(&delta);
                            }
                            None => {
                                state.update(cx, |state, cx| state.set_text(body, cx));
                                *applied = body.to_string();
                            }
                        }
                    }
                }
                (Span::Code { info, code, open }, Some(Segment::Code(block)))
                    if block.code.as_ref() == *code
                        && block.open == *open
                        && block_label(info, *open).1 == block.name.as_ref().map(|name| name.to_string()) => {}
                (span, _) => {
                    let segment = match span {
                        Span::Text(body) => Segment::Text {
                            state: cx.new(|cx| TextViewState::markdown(body, cx).motion(fade.clone())),
                            applied: body.to_string(),
                        },
                        Span::Code { info, code, open } => {
                            let (language, name, lines) = block_label(info, *open);
                            let mermaid = language == "mermaid";
                            let prev = match self.segments.get(ix) {
                                Some(Segment::Code(old)) => Some(old.as_ref()),
                                _ => None,
                            };
                            let scroll = prev.map_or_else(ScrollHandle::new, |old| old.scroll.clone());
                            let selection = match prev {
                                Some(old) => {
                                    old.selection.set_fallback_copy_text(*code, cx);
                                    old.selection.clone()
                                }
                                None => TextSelectionHandle::new(*code, cx),
                            };
                            // While the fence is still open, reuse already-
                            // highlighted complete lines; once closed, run one
                            // full pass so multi-line syntax is exact.
                            let highlighted = if *open {
                                highlight_open_incremental(prev, code, &language, &theme)
                            } else {
                                highlight_lines(code, &language, &theme)
                            };
                            let (flat_code, flat_highlights) = flatten_code_lines(&highlighted);
                            let lang = (!language.is_empty()).then(|| SharedString::from(language));
                            Segment::Code(Rc::new(CodeBlock {
                                language: lang,
                                name: name.map(SharedString::from),
                                lines: lines.map(SharedString::from),
                                code: SharedString::from(code.to_string()),
                                highlighted,
                                flat_code,
                                flat_highlights,
                                open: *open,
                                diagram: (mermaid && !*open).then(|| Diagram::parse(code)).flatten(),
                                scroll,
                                selection,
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
            // A span is permanently closed if another span follows it, or if it
            // is a closed fenced code block whose closing fence line has already
            // terminated with `\n` (so a partial ```` ``` ```` at EOF cannot be
            // prematurely frozen before we know whether more characters follow).
            let abs_end = base_bytes + *rel_end;
            let closed = tail_ix < last_tail_ix || (matches!(span, Span::Code { open: false, .. }) && text[..abs_end].ends_with('\n'));
            if closed && ix == new_stable_segments {
                new_stable_segments = ix + 1;
                new_stable_bytes = abs_end;
            }
        }
        self.stable_segments = new_stable_segments;
        self.stable_bytes = new_stable_bytes;
        if monotonic {
            self.applied.push_str(&text[self.applied.len()..]);
        } else {
            self.applied.clear();
            self.applied.push_str(text);
        }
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

/// What Copy under your message puts on the clipboard: the words you wrote
/// and their own code blocks, as the bubble shows them, without the reply's
/// quote, the code sent along under them as chips or the selection.
fn copied_text(text: &str) -> String {
    let (said, _) = code_context::sent(split_quote(text).1);
    without_selection(&said).to_string()
}

/// A message's text apart as the box sent it: the passage a reply quotes
/// (its leading ">" lines, unquoted, line by line) and what you wrote.
pub(super) fn split_passage(text: &str) -> (Option<String>, &str) {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(line) = rest.lines().next().filter(|line| line.starts_with('>')) {
        let quoted = &line[1..];
        lines.push(quoted.strip_prefix(' ').unwrap_or(quoted));
        rest = rest[line.len()..].trim_start_matches(['\r', '\n']);
    }
    let passage = lines.join("\n").trim().to_string();
    ((!passage.is_empty()).then_some(passage), rest.trim())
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
    /// Virtualized list row `ix`, drawn.
    pub(super) fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(view_row) = self.view_rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let chat_ix = view_row.chat_row();
        let continuation = view_row.is_log_continuation();
        let grouped_compaction = matches!(
            (&view_row, self.rows.get(chat_ix)),
            (super::steps::ViewRow::Chat(_), Some(Row::Compacted { grouped: Some(2..), .. } | Row::CompactedGroup { expanded: true, .. }))
        );
        let t = crate::theme::tokens(cx);
        let dimmed = self.dims_row(chat_ix, cx);
        let element = match view_row {
            super::steps::ViewRow::LogHeader { from, start, .. } => self.render_log_header(from, start, &t, cx),
            super::steps::ViewRow::LogStep { from, start, step_ix, indented, first_in_rail, last_in_rail, .. } => {
                self.render_log_step_row(from, start, step_ix, indented, first_in_rail, last_in_rail, &t, cx)
            }
            super::steps::ViewRow::LogGroup { from, start, group_ix, first_in_rail, last_in_rail, .. } => {
                self.render_log_group_row(from, start, group_ix, first_in_rail, last_in_rail, &t, cx)
            }
            super::steps::ViewRow::LogFooter { from, start, .. } => self.render_log_footer(from, start, &t, cx),
            super::steps::ViewRow::Chat(row_ix) => {
                let Some(row) = self.rows.get(row_ix).cloned() else {
                    return div().into_any_element();
                };
                // A custom flow task's steps say what each agent does (flow_runs): no plan card.
                if row == Row::Plan && self.session.read(cx).flow().is_some_and(|flow| flow.is_custom()) {
                    return div().into_any_element();
                }
                match row {
                    Row::Day(label) => day_divider(label, &t),
                    Row::User { item, user } => self.render_user(row_ix, item, user, &t, window, cx),
                    Row::Said { item, ordinal, text } => self.render_said(row_ix, item, ordinal, text, &t, cx),
                    Row::Reply { item } => self.render_reply(row_ix, item, &t, cx),
                    Row::Log { from, range, live } => self.render_log(from, range, live, &t, cx),
                    Row::Plan => {
                        // Where the card was painted: the pinned plan shows once it
                        // is scrolled away.
                        let slot = self.plan_bounds.clone();
                        div()
                            .relative()
                            .w_full()
                            .child(self.render_plan(&t, window, cx))
                            .child(
                                canvas(move |bounds, _, _| slot.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full(),
                            )
                            .into_any_element()
                    }
                    Row::Brief(text) => self.render_brief(text, &t, cx),
                    Row::Notice(item) => super::steps::mcp::notice(self, row_ix, item, &t, cx)
                        .or_else(|| self.failed_card(item, &t, cx))
                        .unwrap_or_else(|| self.render_notice(item, &t, cx)),
                    Row::Retrying(item) => self.retry_card(item, &t, cx),
                    Row::Image(item) => self.render_image(item, &t, cx),
                    Row::Context => self.render_context_card(&t, cx),
                    Row::Rewound => self.render_rewound(&t, cx),
                    Row::Outcome { from, item } => self.render_outcome(from, item, cx),
                    Row::Result { item } => self.render_result(item, &t, cx),
                    Row::Card { from, item } => self.render_card(from, item, &t, cx),
                    Row::ForkDivider { messages, expanded } => self.render_fork_divider(messages, expanded, &t, cx),
                    Row::Compacted { index, expanded, grouped, .. } => self.render_compacted(index, expanded, grouped, &t, cx),
                    Row::CompactedGroup { indices, expanded } => self.render_compacted_group(&indices, expanded, &t, cx),
                    Row::Compacting => self.render_compacting(&t, cx),
                }
            }
        };
        let inherited = self.show_inherited
            && self.rows.iter().position(|row| matches!(row, Row::ForkDivider { .. })).is_some_and(|divider| chat_ix < divider);
        // Top-level rows are 12px apart, inside the chat's 14px sides;
        // continuation rows of an open work log sit flush so the vertical rail
        // connects seamlessly.
        div()
            .w_full()
            .px(px(14.))
            .when(!continuation, |this| this.pt(px(if grouped_compaction { 6. } else { 12. })))
            .when(ix + 1 == self.view_rows.len(), |this| this.pb(px(12.)))
            .when(dimmed, |this| this.opacity(0.3))
            .when(!dimmed && inherited, |this| this.opacity(0.75))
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
        let (pictures, images) = self.user_images(item, t, cx).unzip();
        let width = if self.agent.is_some() { 240. } else { 250. };
        // Inside the chat's 14px sides.
        let row = f32::from(self.chat_width) - 28.;
        let collapsible = estimated_lines_of(&said, sent_chars_per_line(width, pictures, row)) > USER_COLLAPSE_AFTER_LINES;
        let collapsed = collapsible && self.user_message_collapsed(item);
        let collapse_hint = user_collapse_hint(&said, collapsed);
        let hovered = self.hovered == Some(ix);
        let confirming = self.rewind.as_ref().is_some_and(|rewind| rewind.item == item);
        let failed = self.unsent == Some(item);
        let files = self.user_files(item, t, cx);
        let bubble_rest = with_alpha(t.blue, 0x29);
        let bubble_hover = with_alpha(t.blue, 0x38);
        let bubble =
            sent_bubble_box(width, pictures)
                .gap(px(4.))
                .py(px(8.))
                .px(px(SENT_PADDING / 2.))
                .rounded(px(if failed { 11. } else { 10. }))
                .when(confirming, |this| this.border_1().border_color(with_alpha(t.yellow, 0x99)))
                .when(failed, |this| this.border(px(1.5)).border_color(with_alpha(t.red, 0x99)))
                .when_some(quoted, |this, quoted| {
                    this.child(
                        h_flex().gap(px(6.)).child(div().flex_none().w(px(2.)).h(px(14.)).rounded(px(1.)).bg(t.text_muted)).child(
                            div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(quoted)),
                        ),
                    )
                })
                // Selectable, to copy a part of it; markdown, as the agent's prose is.
                .when(!said.is_empty(), |this| {
                    let text = TextView::markdown(ElementId::NamedInteger("chat-user-text".into(), item as u64), typed_lines(&said))
                        .when(collapsed, |text| text.max_lines(USER_COLLAPSED_LINES));
                    let base = Some(self.shown().read(cx).cwd().to_path_buf());
                    let text = crate::markdown_links::wire(text.selectable(true), base, None);
                    this.child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(text))
                })
                .when(collapsible, |this| {
                    this.child(user_collapse_toggle(
                        ElementId::NamedInteger("chat-user-collapse".into(), item as u64),
                        collapsed,
                        collapse_hint,
                        t,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.toggle_user_message(ix, item, cx);
                        }),
                    ))
                })
                .when(!quotes.is_empty(), |this| {
                    let session = self.shown().clone();
                    this.child(h_flex().flex_wrap().gap(px(4.)).pt(px(2.)).children(quotes.iter().enumerate().map(|(qix, quote)| {
                        sent_chip(SharedString::from(format!("chat-user-quote-{item}-{qix}")), quote, session.clone(), t)
                    })))
                })
                .children(files)
                .children(images)
                .with_spring(
                    ElementId::NamedInteger("chat-user-bg".into(), item as u64),
                    SpringAnimation::new(crate::motion::spring_snappy()).to(hovered),
                    move |el, phase| el.bg(phase.interpolate_clamped(bubble_rest, bubble_hover)),
                );
        let show_actions = hovered && self.rewind.is_none() && self.editing.is_none();
        let mut column = v_flex().w_full().items_end().gap(px(6.)).child(bubble);
        if failed {
            column = column.child(self.render_unsent(item, t, cx));
        } else if confirming {
            column = column.child(self.render_rewind_confirm(t, window, cx));
        } else {
            column = column.child(self.user_actions(item, user, &copied_text(&text), show_actions, t, cx));
        }
        self.hover_wrapper(ix, column, cx)
    }

    /// What you wrote to an agent in its own chat (`Row::Said`), collapsible
    /// when long just like [`Self::render_user`].
    fn render_said(&self, ix: usize, item: usize, ordinal: usize, text: SharedString, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let key = (item, ordinal);
        let (said, quotes) = code_context::sent(&text);
        let said = SharedString::from(without_selection(&said).to_string());
        let collapsible = user_message_collapsible(&said);
        let collapsed = collapsible && self.said_message_collapsed(key);
        let collapse_hint = user_collapse_hint(&said, collapsed);
        let session = self.shown().clone();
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
                    .when(!said.is_empty(), |this| {
                        let text = TextView::markdown(SharedString::from(format!("chat-said-text-{item}-{ordinal}")), typed_lines(&said))
                            .when(collapsed, |text| text.max_lines(USER_COLLAPSED_LINES));
                        let base = Some(session.read(cx).cwd().to_path_buf());
                        let text = crate::markdown_links::wire(text.selectable(true), base, None);
                        this.child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(text))
                    })
                    .when(collapsible, |this| {
                        this.child(user_collapse_toggle(
                            SharedString::from(format!("chat-said-collapse-{item}-{ordinal}")).into(),
                            collapsed,
                            collapse_hint,
                            t,
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.toggle_said_message(ix, key, cx);
                            }),
                        ))
                    })
                    .when(!quotes.is_empty(), |this| {
                        this.child(h_flex().flex_wrap().gap(px(4.)).pt(px(2.)).children(quotes.iter().enumerate().map(|(qix, quote)| {
                            sent_chip(SharedString::from(format!("chat-said-quote-{item}-{ordinal}-{qix}")), quote, session.clone(), t)
                        })))
                    }),
            )
            .into_any_element()
    }

    /// The non-image files and folders attached to message `item`, as chips
    /// matching the code-quote chips in the sent bubble. Clicking a file chip
    /// opens the file; clicking a folder chip reveals it in the Files sidebar.
    fn user_files(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files: Vec<(PathBuf, bool)> = {
            let Some(Item::User { attachments, .. }) = self.shown_items(cx).get(item) else {
                return None;
            };
            attached_files(attachments).into_iter().map(|attachment| (attachment.path.clone(), attachment.path.is_dir())).collect()
        };
        if files.is_empty() {
            return None;
        }
        let hover = with_alpha(t.blue, 0x38);
        let chips = files.into_iter().enumerate().map(|(ix, (path, is_dir))| {
            let name = path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned());
            let icon = if is_dir { IconName::Folder } else { IconName::FileText };
            let label = if is_dir { format!("Reveal {name}") } else { format!("Open {name}") };
            h_flex()
                .id(SharedString::from(format!("chat-user-file-{item}-{ix}")))
                .control(accesskit::Role::Link, label, t)
                .flex_none()
                .max_w_full()
                .gap(px(5.))
                .py(px(2.))
                .pr(px(7.))
                .pl(px(5.))
                .rounded(px(5.))
                .bg(with_alpha(t.blue, 0x24))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .text_size(px(11.5))
                .text_color(t.blue)
                .child(Icon::new(icon).size(px(13.)).text_color(t.blue))
                .child(div().min_w_0().truncate().child(SharedString::from(name)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    if is_dir {
                        this.reveal_folder(path.clone(), window, cx);
                    } else {
                        this.open_file_at(path.clone(), 0, window, cx);
                    }
                }))
        });
        Some(h_flex().w_full().flex_wrap().gap(px(4.)).pt(px(2.)).children(chips).into_any_element())
    }

    /// The images you pasted or attached to message `item`, in its bubble:
    /// one whole across it, more as a grid of tiles; and the widest they
    /// get. A click (or Enter) opens one big in the image viewer, which
    /// steps through the message's.
    fn user_images(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> Option<(f32, AnyElement)> {
        let Some(Item::User { attachments, .. }) = self.shown_items(cx).get(item) else {
            return None;
        };
        let images: Vec<crate::chrome::image_viewer::ViewedImage> = attachments
            .iter()
            .filter(|attachment| attachment.is_image())
            .map(|attachment| crate::chrome::image_viewer::ViewedImage { path: attachment.path.clone(), caption: None })
            .collect();
        if images.is_empty() {
            return None;
        }
        let one = (images.len() == 1).then(|| crate::image_cache::dimensions(&images[0].path, cx));
        let shape = one.map(sent_picture_shape);
        // A picture whose size can't be read (an SVG) is fitted into its box.
        let whole = one == Some(None);
        let hover = vec![BoxShadow {
            color: t.surface_step(0.251),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(1.),
            inset: false,
        }];
        let thumbs = images.iter().enumerate().map(|(index, image)| {
            let name = image.path.file_name().map_or_else(|| image.path.to_string_lossy(), |name| name.to_string_lossy()).into_owned();
            let (all, hover) = (images.clone(), hover.clone());
            let (widest, ratio) = shape.unwrap_or((SENT_PICTURE_WIDTH, 4. / 3.));
            sent_picture_box(widest, ratio)
                .id(SharedString::from(format!("chat-user-image-{item}-{index}")))
                .control(accesskit::Role::Button, SharedString::from(format!("Open image: {name}")), t)
                .rounded(px(6.))
                .overflow_hidden()
                .bg(t.shade(0x40))
                .cursor_pointer()
                .hover(move |this| this.shadow(hover))
                // The picture is drawn with its own corners (a box's don't clip it).
                .child(img(image.path.clone()).absolute().inset_0().size_full().rounded(px(6.)).object_fit(if whole {
                    ObjectFit::Contain
                } else {
                    ObjectFit::Cover
                }))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    crate::chrome::image_viewer::open(all.clone(), index, window, cx);
                })
        });
        let widest = shape.map_or(SENT_PICTURE_WIDTH, |(widest, _)| widest);
        Some((widest, sent_picture_grid(images.len()).children(thumbs).into_any_element()))
    }

    /// The bar under your hovered message: "10:44  Copy  Edit  Rewind".
    /// Always reserves its compact slot so hovering never jolts the chat
    /// below, and glides smoothly in and out via spring.
    fn user_actions(&self, item: usize, user: usize, text: &str, active: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let copy = text.to_string();
        let time = self.shown().read(cx).times().get(item).copied().map(|sent| SharedString::from(local(sent).format("%H:%M").to_string()));
        // Its height: opening the rewind card takes the bar away (ask_rewind).
        let bar_height = self.bar_height.clone();
        let pill = h_flex()
            .relative()
            .flex_none()
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .when_some(time, |this, time| this.child(div().pl(px(3.)).pr(px(4.)).text_size(px(11.)).text_color(t.text_faint).child(time)))
            .child(action(("chat-copy", item), IconName::Copy, "Copy", false, active, t).when(active, |this| {
                this.on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                })
            }))
            // An agent's own chat: these would rewind the task, by the
            // agent's messages.
            .when(self.agent.is_none(), |this| {
                this.child(action(("chat-edit", item), IconName::Pencil, "Edit", false, active, t).when(active, |this| {
                    this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.start_editing(item, window, cx);
                    }))
                }))
                .child(action(("chat-rewind", item), IconName::Undo2, "Rewind", true, active, t).when(active, |this| {
                    this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.ask_rewind(item, user, window, cx);
                    }))
                }))
            })
            .child(canvas(move |bounds, _, _| bar_height.set(bounds.size.height), |_, _, _, _| {}).absolute().top_0().left_0().size_full());
        pill.with_spring(
            ElementId::NamedInteger("chat-user-bar".into(), item as u64),
            SpringAnimation::new(crate::motion::spring_snappy()).to(active),
            |bar, phase| {
                let p = phase.0.clamp(0., 1.);
                bar.opacity(p).top(px(-4. * (1. - p)))
            },
        )
        .into_any_element()
    }

    /// "⚠ Not sent · no connection  Retry  Edit" under a message that never
    /// left.
    fn render_unsent(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        // An agent's own chat: Retry and Edit would rewind the task.
        let task = self.agent.is_none();
        h_flex()
            .gap(px(8.))
            .mt(px(-6.))
            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
            .child(div().text_size(px(11.5)).text_color(t.red).child(SharedString::from(format!("Not sent · {}", self.unsent_reason(cx)))))
            .when(task, |this| {
                this.child(
                    div()
                        .id("chat-unsent-retry")
                        .control(accesskit::Role::Button, "Retry", t)
                        .text_size(px(12.))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .child("Retry")
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.resend(item, window, cx))),
                )
                .child(
                    div()
                        .id("chat-unsent-edit")
                        .control(accesskit::Role::Button, "Edit", t)
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .cursor_pointer()
                        .child("Edit")
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.take_back(item, window, cx))),
                )
            })
            .into_any_element()
    }

    /// The bubble being edited: the field, "Replaces everything below",
    /// Cancel and Save and resend.
    fn render_editing(&self, input: Entity<gpui_kit::component::input::TextareaState>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        // The input's own 4px padding sits outside the text column, and it
        // wraps 10px short of its right edge (its caret margin): reach past
        // both so the text wraps at the bubble's 266px, as the design's does.
        let field = div()
            .ml(px(-4.))
            .mr(px(-14.))
            .child(gpui_kit::component::input::Textarea::new(&input).appearance(false).xsmall().text_size(px(12.5)).line_height(px(18.)));
        let card = h_flex().w_full().justify_end().child(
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
                        .child(
                            Btn::new("chat-edit-cancel", "Cancel")
                                .on_click(cx.listener(|this, _, window, cx| this.stop_editing(window, cx))),
                        )
                        .child(
                            Btn::new("chat-edit-save", "Save and resend")
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| this.save_edit(window, cx))),
                        ),
                ),
        );
        crate::motion::pop_in("chat-edit-card-in", card, 4., cx)
    }

    /// A reply: its markdown and code blocks; on hover Copy, Reply, Rewind
    /// to here, Retry and ⋯.
    fn render_reply(&mut self, ix: usize, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if !self.ensure_reply(item, cx) {
            return div().into_any_element();
        }
        let Some(reply) = self.replies.get(&item) else {
            return div().into_any_element();
        };
        let streaming = self.shows_streaming(item, cx);
        let base = Some(self.shown().read(cx).cwd().to_path_buf());
        let mut column = v_flex().w_full().gap(px(10.));
        for (segment_ix, segment) in reply.segments.iter().enumerate() {
            column = column.child(match segment {
                Segment::Text { state, .. } => div()
                    .w_full()
                    .text_size(px(12.5))
                    .line_height(px(19.))
                    .text_color(t.text)
                    .child(crate::markdown_links::wire(TextView::new(state).selectable(true), base.clone(), None))
                    .into_any_element(),
                Segment::Code(block) => match &block.diagram {
                    Some(diagram) => self.diagram_card(ix, (item, segment_ix), block, diagram, t, cx),
                    None => code_block(block.clone(), (item, segment_ix), self.chat_focus_handle(), t),
                },
            });
        }
        let good = self.feedback.get(&item).copied();
        let hovered = self.hovered == Some(ix) && !streaming;
        // The reply the box quotes is framed (15832 · Reply).
        let quoted = self.quoting.is_some() && self.shown_items(cx).get(item).and_then(item_text) == self.quoting.as_deref();
        let column = if quoted {
            column.py(px(6.)).px(px(8.)).rounded(px(8.)).bg(t.surface_subtle).border_1().border_color(t.border_default)
        } else {
            column
        };
        let footer = div()
            .relative()
            .w_full()
            .min_h(px(28.))
            .flex()
            .items_center()
            .when_some(good, |this, good| {
                this.child(
                    h_flex()
                        .absolute()
                        .left_0()
                        .gap(px(5.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(Icon::new(if good { IconName::Check } else { IconName::Flag }).size(px(12.)))
                        .child(if good { "Good answer" } else { "Reported" })
                        .with_spring(
                            ElementId::NamedInteger("chat-reply-feedback".into(), item as u64),
                            SpringAnimation::new(crate::motion::spring_snappy()).to(!hovered),
                            |el, phase| el.opacity(phase.0.clamp(0., 1.)),
                        ),
                )
            })
            .child(self.reply_actions(item, hovered, t, cx));
        let wrapper = v_flex().w_full().gap(px(6.)).child(column).when(!streaming, |this| this.child(footer));
        self.hover_wrapper(ix, wrapper, cx)
    }

    /// A ```` ```mermaid ```` block drawn: the code block's card with the
    /// diagram's title and kind ("flowchart", "sequence"), Source (the code,
    /// highlighted, instead of the drawing) and Copy over the diagram.
    fn diagram_card(
        &self,
        row: usize,
        key: (usize, usize),
        block: &Rc<CodeBlock>,
        diagram: &Diagram,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
        let body = if source { code_lines(block, key, self.chat_focus_handle(), t) } else { crate::diagram::render(diagram, t, cx) };
        v_flex()
            .w_full()
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(t.shade(0x40))
            .border_1()
            .border_color(t.border_subtle)
            .child(header)
            .child(body)
            .into_any_element()
    }

    /// "Copy  Reply  Rewind  Retry  ⋯".
    fn reply_actions(&self, item: usize, active: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let text = self.shown_items(cx).get(item).and_then(item_text).unwrap_or_default().to_string();
        let copy = text.clone();
        let quote = text.clone();
        let more_bounds = self.more_bounds.clone();
        let pill = h_flex()
            .relative()
            .flex_wrap()
            .max_w_full()
            .gap(px(1.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .child(action(("reply-copy", item), IconName::Copy, "Copy", false, active, t).when(active, |this| {
                this.on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                })
            }))
            .child(action(("reply-reply", item), IconName::Reply, "Reply", false, active, t).when(active, |this| {
                this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.reply_to(&quote, window, cx);
                }))
            }))
            // An agent's own chat: these would rewind the task, by the
            // agent's replies.
            .when(self.agent.is_none(), |this| {
                this.child(action(("reply-rewind", item), IconName::Undo2, "Rewind", false, active, t).aria_label("Rewind to here").when(
                    active,
                    |this| {
                        this.managed_tooltip(|window, cx| Tooltip::new("Rewind to here").build(window, cx)).on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                this.rewind_after(item, window, cx);
                            },
                        ))
                    },
                ))
                .child(action(("reply-retry", item), IconName::RotateCcw, "Retry", false, active, t).when(
                    active,
                    |this| {
                        this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.retry(item, window, cx);
                        }))
                    },
                ))
            })
            .child(
                div()
                    .id(("reply-more", item))
                    .control(accesskit::Role::Button, "More", t)
                    .aria_expanded(self.reply_menu == Some(item))
                    .relative()
                    .flex_none()
                    .py(px(3.))
                    .px(px(6.))
                    .rounded(px(6.))
                    .when(self.reply_menu == Some(item), |this| this.bg(t.surface_active))
                    .when(active, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(t.surface_hover))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_reply_menu(item, window, cx)))
                    })
                    .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_secondary))
                    .when(active, |this| {
                        this.child(
                            canvas(move |bounds, _, _| more_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full(),
                        )
                    }),
            );
        pill.with_spring(
            ElementId::NamedInteger("chat-reply-bar".into(), item as u64),
            SpringAnimation::new(crate::motion::spring_snappy()).to(active),
            |bar, phase| {
                let p = phase.0.clamp(0., 1.);
                bar.opacity(p).top(px(-4. * (1. - p)))
            },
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.text)
                    .child(SelectableStyledText::new("chat-brief-text", text).focus_handle(self.chat_focus_handle())),
            )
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
                div().pt(px(2.)).child(
                    Icon::new(if level == NoticeLevel::Info { IconName::Info } else { IconName::TriangleAlert })
                        .size(px(12.))
                        .text_color(color),
                ),
            )
            .child(
                div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(
                    SelectableStyledText::new(ElementId::NamedInteger("chat-notice-text".into(), item as u64), SharedString::from(text))
                        .focus_handle(self.chat_focus_handle()),
                ),
            )
            .into_any_element()
    }

    /// An image in the chat; a click (or Enter) opens it big in the image
    /// viewer, which steps through the conversation's images. A tall one
    /// (a page's screenshot) shows its top 320 px at the chat's width.
    fn render_image(&self, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(Item::Image { path, caption, width, height, .. }) = self.shown_items(cx).get(item).cloned() else {
            return div().into_any_element();
        };
        let shown_width = (width as f32).min(316.);
        const MAX_HEIGHT: f32 = 320.;
        let full_height = if width > 0 { shown_width * height as f32 / width as f32 } else { 180. };
        let shown_height = full_height.min(MAX_HEIGHT);
        let label =
            SharedString::from(caption.as_deref().map_or_else(|| "Open image".to_string(), |caption| format!("Open image: {caption}")));
        let hover = vec![BoxShadow {
            color: t.surface_step(0.251),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(1.),
            inset: false,
        }];
        v_flex()
            .w_full()
            .gap(px(4.))
            .child(
                div()
                    .id(("chat-image", item))
                    .control(accesskit::Role::Button, label, t)
                    .flex_none()
                    .w(px(shown_width))
                    .h(px(shown_height))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .cursor_pointer()
                    .hover(move |this| this.shadow(hover))
                    .child(img(path).flex_none().w(px(shown_width)).h(px(full_height)).object_fit(ObjectFit::Contain))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let (images, index) = crate::chrome::image_viewer::chat_images(this.shown_items(cx), item);
                        crate::chrome::image_viewer::open(images, index, window, cx);
                    })),
            )
            .when_some(caption, |this, caption| {
                this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(caption)))
            })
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
                "When context nears the auto-compact limit I'll compact it automatically. The plan, touched files and latest messages stay verbatim; older turns are condensed into handoff notes.",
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
        let restored = self.session.read(cx).pending_rewind().map_or(0, |rewind| rewind.restored.len());
        let label = match restored {
            0 => "Rewound".to_string(),
            1 => "Rewound · 1 file restored".to_string(),
            n => format!("Rewound · {n} files restored"),
        };
        let rule = || div().flex_1().h(px(1.)).bg(t.surface_active);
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
                Some(Item::Tool(call)) => {
                    Some((call.clone(), crate::approvals::next_program(source.items(), item), source.times().get(item).copied()))
                }
                _ => None,
            }
        };
        let Some((call, next, at)) = found else { return div().into_any_element() };
        crate::approvals::render_outcome(&task, &call, next, agent.as_deref(), at, cx)
    }

    /// What an agent handed back, in its own chat: "✓ Handed in its
    /// result" over what it reported; "✓ Finished" when its last message
    /// is the answer; "Couldn't finish" over why, when it gave up.
    fn render_result(&self, item: usize, t: &Tokens, cx: &App) -> AnyElement {
        let Some(Item::Tool(call)) = self.shown_items(cx).get(item) else {
            return div().into_any_element();
        };
        let failed = self
            .agent
            .as_deref()
            .and_then(|agent| crate::tasks::find_agent(self.session.read(cx).subagents(), agent))
            .is_some_and(|agent| matches!(agent.status, Status::Failed(_)));
        let text = call.output.trim();
        let (icon, color, label) = match (failed, text.is_empty()) {
            (true, _) => (IconName::TriangleAlert, t.red, "Couldn't finish"),
            (false, true) => (IconName::Check, t.green, "Finished"),
            (false, false) => (IconName::Check, t.green, "Handed in its result"),
        };
        let body_text: SharedString =
            text.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n").into();
        let focus = self.chat_focus_handle();
        v_flex()
            .w_full()
            .rounded(px(7.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_subtle)
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .py(px(6.))
                    .pl(px(8.))
                    .pr(px(9.))
                    .child(Icon::new(icon).size(px(12.)).text_color(color))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(label)),
            )
            .when(!body_text.is_empty(), |this| {
                this.child(
                    div()
                        .w_full()
                        .pb(px(9.))
                        .pl(px(27.))
                        .pr(px(12.))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(t.text_secondary)
                        .child(
                            SelectableStyledText::new(ElementId::NamedInteger("chat-result-text".into(), item as u64), body_text)
                                .focus_handle(focus),
                        ),
                )
            })
            .into_any_element()
    }

    /// The session a row's items come from.
    pub(super) fn source(&self, from: From, cx: &App) -> Option<Entity<AgentSession>> {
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

/// A message action: an icon and its label, 20px tall; `strong` is the
/// filled one (Rewind on your message).
fn action(id: impl Into<ElementId>, icon: IconName, label: &'static str, strong: bool, active: bool, t: &Tokens) -> Stateful<Div> {
    let hover = t.surface_hover;
    h_flex()
        .id(id)
        .control(accesskit::Role::Button, label, t)
        .flex_none()
        .gap(px(5.))
        .py(px(3.))
        .pr(px(7.))
        .pl(px(6.))
        .rounded(px(6.))
        .when(strong, |this| this.bg(t.surface_active))
        .when(active, |this| this.cursor_pointer().hover(move |this| this.bg(hover)))
        .child(Icon::new(icon).size(px(if icon == IconName::Undo2 { 11. } else { 13. })).text_color(if strong {
            t.text
        } else {
            t.text_secondary
        }))
        .child(div().text_size(px(11.5)).text_color(if strong { t.text } else { t.text_secondary }).child(label))
}

/// "──── Today 10:42 ────".
fn day_divider(label: SharedString, t: &Tokens) -> AnyElement {
    h_flex()
        .w_full()
        .gap(px(8.))
        .child(div().flex_1().h(px(1.)).bg(t.surface_active))
        .child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(label))
        .child(div().flex_1().h(px(1.)).bg(t.surface_active))
        .into_any_element()
}

impl TaskView {
    /// Collapsible boundary where a `/btw` side thread forked off its parent.
    fn render_fork_divider(&self, messages: usize, expanded: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let parent = self
            .session
            .read(cx)
            .side_thread_root()
            .and_then(|root| crate::agents::AgentStore::read_global(cx).session_of_chat(root, cx))
            .map(|parent| crate::tasks::title_of(&parent, cx));
        let count = if messages == 1 { "· 1 msg".to_owned() } else { format!("· {messages} msgs") };
        let prefix = match parent {
            Some(title) => SharedString::from(format!("Forked from {title}")),
            None => SharedString::new_static("Forked context"),
        };
        let action = if expanded { "Hide" } else { "Show" };
        let hover = t.surface_hover;
        h_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .items_center()
            .child(div().flex_1().min_w(px(8.)).h(px(1.)).bg(t.surface_active))
            .child(
                h_flex()
                    .id("chat-fork-divider")
                    .control(gpui_kit::accesskit::Role::Button, format!("{action} inherited context"), t)
                    .flex_shrink(1.)
                    .min_w_0()
                    .max_w_full()
                    .gap(px(5.))
                    .py(px(3.))
                    .px(px(8.))
                    .rounded(px(20.))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.border_subtle)
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .items_center()
                    .child(Icon::new(IconName::GitFork).size(px(11.)).text_color(t.purple))
                    .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_secondary).child(prefix))
                    .child(div().flex_none().whitespace_nowrap().text_size(px(11.)).text_color(t.text_muted).child(count))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.blue)
                            .child(action),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_inherited = !this.show_inherited;
                        this.rebuild(cx);
                        cx.notify();
                    })),
            )
            .child(div().flex_1().min_w(px(8.)).h(px(1.)).bg(t.surface_active))
            .into_any_element()
    }

    /// Live compaction banner at the end of the chat while handoff notes are
    /// being written.
    fn render_compacting(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.shown();
        let Some(compacting) = shown.read(cx).compacting() else {
            return div().into_any_element();
        };
        let detail = match compacting.messages {
            0 if compacting.turns > 0 => {
                format!("{} earlier {}", compacting.turns, if compacting.turns == 1 { "turn" } else { "turns" })
            }
            0 => "preparing handoff notes".to_owned(),
            n => format!("{n} {}", if n == 1 { "message" } else { "messages" }),
        };
        let done = (compacting.written > 0).then(|| crate::pages::agents::board::notes_done(compacting.written, compacting.expected));
        let left = crate::pages::agents::board::notes_left(
            compacting.written,
            compacting.expected,
            compacting.writing_since.map(|(at, written)| (at.elapsed(), written)),
        );
        let track = div().relative().w_full().h(px(4.)).rounded(px(2.)).bg(t.border_default).overflow_hidden();
        let bar = if let Some(done) = done {
            track.child(div().absolute().top_0().bottom_0().left_0().w(relative(done)).rounded(px(2.)).bg(t.purple)).into_any_element()
        } else {
            let fill = div().absolute().top_0().bottom_0().w(relative(0.4)).rounded(px(2.)).bg(t.purple);
            let pulse = crate::motion::duration(Duration::from_millis(1600), cx);
            let fill = if pulse.is_zero() {
                fill.left_0().into_any_element()
            } else {
                fill.with_animation(("chat-compacting", shown.entity_id().as_u64()), Animation::new(pulse).repeat(), |fill, delta| {
                    fill.left(relative(delta * 0.6))
                })
                .into_any_element()
            };
            track.child(fill).into_any_element()
        };
        v_flex()
            .id("chat-compacting-banner")
            .w_full()
            .gap(px(6.))
            .py(px(8.))
            .px(px(11.))
            .rounded(px(9.))
            .bg(with_alpha(t.purple, 0x12))
            .border_1()
            .border_color(with_alpha(t.purple, 0x40))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .items_center()
                    .child(crate::kit::spinner(13., t.purple))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Compacting context…"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(SharedString::from(format!("· {detail}"))),
                    )
                    .when_some(left, |this, left| {
                        this.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(SharedString::from(crate::pages::agents::board::about(left))),
                        )
                    }),
            )
            .child(bar)
            .into_any_element()
    }

    /// Finished compaction divider between two rules (or centered inside an
    /// expanded [`Row::CompactedGroup`]), with an expandable view of the
    /// stored handoff notes.
    fn render_compacted(&self, index: usize, expanded: bool, grouped: Option<usize>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(compaction) = self.shown().read(cx).compactions().get(index).cloned() else {
            return div().into_any_element();
        };
        let label = compacted_label(compaction.before, compaction.after, grouped);
        let summary = compaction.summary.trim().to_owned();
        let has_notes = !summary.is_empty();
        let action = if expanded { "Hide notes" } else { "Show notes" };
        let aria = match grouped {
            Some(ordinal) => format!("{action} for compaction #{ordinal}"),
            None => format!("{action} for compaction"),
        };
        let hover = t.surface_hover;
        let pill = h_flex()
            .id(SharedString::from(format!("chat-compacted-{index}")))
            .flex_shrink(1.)
            .min_w_0()
            .max_w_full()
            .gap(px(5.))
            .py(px(3.))
            .px(px(8.))
            .rounded(px(20.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_subtle)
            .items_center()
            .child(Icon::new(IconName::Minimize2).size(px(11.)).text_color(t.purple))
            .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_secondary).child(SharedString::from(label)))
            .when(has_notes, |this| {
                this.control(gpui_kit::accesskit::Role::Button, aria, t)
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.blue)
                            .child(action),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.open_compactions.remove(&index) {
                            this.open_compactions.insert(index);
                        }
                        this.rebuild(cx);
                        cx.notify();
                    }))
            });
        let divider = if grouped.is_some() {
            h_flex().w_full().min_w_0().justify_center().items_center().child(pill)
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(6.))
                .items_center()
                .child(div().flex_1().min_w(px(8.)).h(px(1.)).bg(t.border_subtle))
                .child(pill)
                .child(div().flex_1().min_w(px(8.)).h(px(1.)).bg(t.border_subtle))
        };
        if !expanded || !has_notes {
            return divider.into_any_element();
        }
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .child(divider)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(t.surface_subtle)
                    .border_1()
                    .border_color(t.border_subtle)
                    .text_size(px(11.5))
                    .line_height(px(16.5))
                    .text_color(t.text_secondary)
                    .child(SharedString::from(summary)),
            )
            .into_any_element()
    }

    /// Collapsible summary divider for 2 or more consecutive finished
    /// compactions: shows a single pill when collapsed and acts as a collapse
    /// divider directly below the individual compaction pills when expanded.
    fn render_compacted_group(&self, indices: &[usize], expanded: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(&first) = indices.first() else {
            return div().into_any_element();
        };
        let count = indices.len();
        let label = compacted_group_label(self.shown().read(cx).compactions(), indices, expanded);
        let action = if expanded { "Collapse" } else { "Show all" };
        let aria = if expanded { format!("Collapse {count} compactions") } else { format!("Show all {count} compactions") };
        let hover = t.surface_hover;
        let pill = h_flex()
            .id(SharedString::from(format!("chat-compacted-group-{first}")))
            .control(gpui_kit::accesskit::Role::Button, aria, t)
            .flex_shrink(1.)
            .min_w_0()
            .max_w_full()
            .gap(px(5.))
            .py(px(3.))
            .px(px(8.))
            .rounded(px(20.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_subtle)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .items_center()
            .child(Icon::new(IconName::Minimize2).size(px(11.)).text_color(t.purple))
            .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_secondary).child(SharedString::from(label)))
            .child(
                div().flex_none().whitespace_nowrap().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(t.blue).child(action),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.open_compaction_groups.remove(&first) {
                    this.open_compaction_groups.insert(first);
                }
                this.rebuild(cx);
                cx.notify();
            }));
        h_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.))
            .items_center()
            .child(div().flex_1().min_w(px(8.)).h(px(1.)).bg(t.border_subtle))
            .child(pill)
            .child(div().flex_1().min_w(px(8.)).h(px(1.)).bg(t.border_subtle))
            .into_any_element()
    }
}

/// Label for a finished compaction pill (`grouped` is its 1-based ordinal
/// inside an expanded [`Row::CompactedGroup`]).
fn compacted_label(before: u64, after: u64, grouped: Option<usize>) -> String {
    let prefix = match grouped {
        Some(ordinal) if before > 0 => format!("#{ordinal}"),
        Some(ordinal) => return format!("Compaction #{ordinal}"),
        None => "Compacted".to_owned(),
    };
    if before > 0 && after > 0 {
        format!("{prefix} · {} → {}", format_rounded_tokens(before), format_rounded_tokens(after))
    } else if before > 0 {
        format!("{prefix} · {} tokens", format_rounded_tokens(before))
    } else {
        prefix
    }
}

/// Summary label for a [`Row::CompactedGroup`] pill.
fn compacted_group_label(compactions: &[crate::agents::Compaction], indices: &[usize], expanded: bool) -> String {
    let count = indices.len();
    if expanded {
        return format!("Compacted {count}×");
    }
    let latest = indices
        .iter()
        .rev()
        .filter_map(|&ix| compactions.get(ix))
        .find(|compaction| compaction.before > 0)
        .or_else(|| indices.last().and_then(|&ix| compactions.get(ix)));
    match latest {
        Some(compaction) if compaction.before > 0 && compaction.after > 0 => {
            format!("Compacted {count}× · {} → {}", format_rounded_tokens(compaction.before), format_rounded_tokens(compaction.after))
        }
        Some(compaction) if compaction.before > 0 => {
            format!("Compacted {count}× · {} tokens", format_rounded_tokens(compaction.before))
        }
        _ => format!("Compacted {count}×"),
    }
}

/// A code block: "gutter.rs  36–41" and Copy over the highlighted lines.
fn code_block(block: Rc<CodeBlock>, key: (usize, usize), focus: FocusHandle, t: &Tokens) -> AnyElement {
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
        .border_color(t.border_subtle)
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
        .child(code_lines(&block, key, focus, t))
        .into_any_element()
}

/// A block's highlighted lines, selectable and as wide as the longest: a line
/// wider than the card scrolls sideways (shift+wheel, a trackpad's sideways
/// swipe, the thin bar under the lines), while an up/down wheel goes on to the
/// chat.
fn code_lines(block: &CodeBlock, key: (usize, usize), focus: FocusHandle, t: &Tokens) -> AnyElement {
    let (thumb, hover, active) = (t.border_subtle, t.border_strong, t.surface_step(0.2));
    let thumb_style = |bg: Hsla| move |style: ScrollbarThumbStyle| style.bg(bg).width(px(4.)).inset(px(1.)).radius(px(2.));
    let lines = div()
        .id(SharedString::from(format!("chat-code-lines-{}-{}", key.0, key.1)))
        .w_full()
        .flex()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(&block.scroll)
        .child(
            div()
                .flex_none()
                .min_w_full()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(t.code_text)
                .child(
                    SelectableStyledText::with_handle(
                        SharedString::from(format!("chat-code-select-{}-{}", key.0, key.1)),
                        block.selection.clone(),
                        block.flat_code.clone(),
                    )
                    .highlights(block.flat_highlights.clone())
                    .focus_handle(focus),
                ),
        );
    // The bar's 6px lane is the card's bottom padding, 2px under the last
    // line; it shows only when a line is wider than the card.
    let bar = div().absolute().left_0().right_0().bottom(px(-8.)).h(px(6.)).child(
        Scrollbar::horizontal(&block.scroll)
            .id(SharedString::from(format!("chat-code-bar-{}-{}", key.0, key.1)))
            .mode(ScrollbarMode::Always)
            .styles(|styles| {
                styles
                    .track(|style| style.width(px(6.)))
                    .track_hover(|style| style.width(px(6.)))
                    .track_active(|style| style.width(px(6.)))
                    .thumb(thumb_style(thumb))
                    .thumb_hover(thumb_style(hover))
                    .thumb_active(thumb_style(active))
            }),
    );
    div().relative().w_full().child(lines).child(bar).into_any_element()
}

/// Your message as markdown that keeps its lines as typed: a single line
/// break would otherwise join the lines around it.
fn typed_lines(text: &str) -> SharedString {
    text.replace('\n', "  \n").into()
}

/// Non-image attachments on a sent user message (files and folders).
fn attached_files(attachments: &[dove_agents::Attachment]) -> Vec<&dove_agents::Attachment> {
    attachments.iter().filter(|attachment| !attachment.is_image()).collect()
}

/// The file path and 1-based inclusive line range a sent code-quote chip
/// opens, when it came from a file (`Source::File` or `Source::Symbol`).
fn quote_target(quote: &Quote) -> Option<(PathBuf, u32, u32)> {
    match quote.source {
        Source::File | Source::Symbol(_) => {
            let path = quote.excerpt.path.trim();
            let first = quote.excerpt.first as u32;
            let last = (quote.excerpt.last as u32).max(first);
            (!path.is_empty()).then(|| (PathBuf::from(path), first, last))
        }
        Source::Output | Source::Problems | Source::Declaration => None,
    }
}

/// A quote a sent message carried, as the chat box's chip showed it: icon,
/// name and lines in blue on a blue tint. Quotes from files open and highlight
/// that section on click.
fn sent_chip(id: SharedString, quote: &Quote, session: Entity<AgentSession>, t: &Tokens) -> AnyElement {
    let (name, label, icon, _) = quote_chip(quote);
    let label = label.trim_start_matches('L').replace('-', "–");
    let chip = h_flex()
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
        .child(name.clone())
        .when(!label.is_empty(), |this| this.child(label.clone()));
    let Some((path, first, last)) = quote_target(quote) else {
        return chip.into_any_element();
    };
    let hover = with_alpha(t.blue, 0x38);
    let aria = if label.is_empty() { format!("Open {name}") } else { format!("Open {name}, lines {label}") };
    chip.id(id)
        .control(accesskit::Role::Link, aria, t)
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .on_click(move |_, window, cx| {
            let cwd = session.read(cx).cwd().to_path_buf();
            super::steps::open_path_range(path.clone(), &cwd, first, last, window, cx);
        })
        .into_any_element()
}

/// The provider a model id names, for "Can't reach Anthropic", and its
/// status page.
pub(super) fn provider_of(model: Option<&str>) -> (&'static str, &'static str) {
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

    use dove_agents::{
        Diff, EditCard, EditCardFile, EditHunk, Item, ItemId, PlanEntry, PlanStatus, ToolCall, ToolCard, ToolKind, ToolStatus,
    };
    use gpui_kit::SharedString;
    use gpui_kit::assets::IconName;

    use super::super::steps::{
        self, Badge, End, Facts, LONG, Object, Step, Tone, clock,
        edit::{DiffRow, dedent, diff_rows},
        group_line, groups, header, is_intent,
        read::lines_read,
        search, tallies,
    };
    use super::{
        Diagram, From, Inputs, Row, Span, block_label, build, fence_label, retry_delay, said_in, spans, split_quote, without_selection,
    };
    use crate::display_fmt::{format_precise_elapsed, format_rounded_tokens};

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    /// The steps of all of `items`, at `times`.
    fn steps_of(items: &[Item], times: &[SystemTime], working: bool, waiting: &[ItemId]) -> Vec<Step> {
        let ended = |_: &ItemId| None;
        steps::steps(0..items.len(), &Facts { items, times, working, waiting, ended: &ended, began: &ended })
    }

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
    fn a_stretch_of_work_is_one_log_with_its_cards() {
        let user = Item::User { id: "u".into(), text: "go".into(), attachments: Vec::new() };
        let think = Item::Thinking { id: "t".into(), text: "look first".into() };
        let read = |path: &str| Item::Tool(call(ToolKind::Read, &format!("read: {path}"), Some(path), ToolStatus::Done));
        // Read back, an edit is a card (its hunks), and the further file it
        // wrote is covered by it.
        let mut carded = call(ToolKind::Edit, "write: src/a.rs +1 more", Some("src/a.rs"), ToolStatus::Done);
        carded.id = "dove-tool-4".into();
        carded.card = Some(ToolCard::Edit(EditCard { files: Vec::new(), legacy: false }));
        let mut further = call(ToolKind::Edit, "write: src/a.rs +1 more (b.rs)", Some("src/b.rs"), ToolStatus::Done);
        further.id = "dove-tool-4-2".into();
        let blank = Item::Assistant { id: "b".into(), text: " ".into() };
        let items = [
            user,
            think,
            read("a.rs"),
            blank,
            Item::Tool(carded),
            Item::Tool(further),
            read("c.rs"),
            Item::Assistant { id: "a".into(), text: "Done".into() },
        ];
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let rows = |items: &[Item], working: bool| {
            build(&Inputs {
                items,
                times: &times[..items.len()],
                working,
                task: true,
                agents: Vec::new(),
                context: 0.1,
                rewound_from: None,
                brief: None,
                said: &[],
                now: at(20),
            })
        };
        let you = Row::User { item: 0, user: 0 };
        // Thinking, reads, the card and the read after it: one log, over
        // the answer.
        assert_eq!(rows(&items, false), [you.clone(), Row::Log { from: From::Shown, range: 1..7, live: false }, Row::Reply { item: 7 }]);
        // At work, the log is live; done (its answer streaming), it isn't.
        assert_eq!(rows(&items[..7], true), [you.clone(), Row::Log { from: From::Shown, range: 1..7, live: true }]);
        assert_eq!(rows(&items, true), [you, Row::Log { from: From::Shown, range: 1..7, live: false }, Row::Reply { item: 7 }]);
    }

    #[test]
    fn a_card_its_kind_draws_stands_alone_between_the_logs() {
        let user = Item::User { id: "u".into(), text: "go".into(), attachments: Vec::new() };
        let read = |path: &str| Item::Tool(call(ToolKind::Read, &format!("read: {path}"), Some(path), ToolStatus::Done));
        let mut searched = call(ToolKind::Fetch, "web: notify debouncer", None, ToolStatus::Done);
        searched.card = Some(ToolCard::Web(dove_agents::WebCard::Search {
            query: "notify debouncer".into(),
            answer: "It groups events.".into(),
            sources: Vec::new(),
            model: "claude-haiku-4-5".into(),
            cost: 0.01,
        }));
        // An edit's card is a step of the log around it.
        let mut edited = call(ToolKind::Edit, "edit: src/a.rs", Some("src/a.rs"), ToolStatus::Done);
        edited.card = Some(ToolCard::Edit(EditCard { files: Vec::new(), legacy: false }));
        let items = [
            user,
            read("a.rs"),
            Item::Tool(searched.clone()),
            read("b.rs"),
            Item::Tool(edited),
            Item::Assistant { id: "a".into(), text: "Done".into() },
        ];
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let rows = |items: &[Item], working: bool| {
            build(&Inputs {
                items,
                times: &times[..items.len()],
                working,
                task: true,
                agents: Vec::new(),
                context: 0.1,
                rewound_from: None,
                brief: None,
                said: &[],
                now: at(20),
            })
        };
        let you = Row::User { item: 0, user: 0 };
        assert_eq!(
            rows(&items, false),
            [
                you.clone(),
                Row::Log { from: From::Shown, range: 1..2, live: false },
                Row::Card { from: From::Shown, item: 2 },
                Row::Log { from: From::Shown, range: 3..5, live: false },
                Row::Reply { item: 5 },
            ]
        );
        // At work on the card's call: no log at work after it.
        assert_eq!(
            rows(&items[..3], true),
            [you.clone(), Row::Log { from: From::Shown, range: 1..2, live: false }, Row::Card { from: From::Shown, item: 2 }]
        );
        // An agent's card shows in the task chat, where it happened.
        let worker = [read("c.rs"), Item::Tool(searched)];
        let worker_times = [at(30), at(31)];
        let task = build(&Inputs {
            items: &items[..1],
            times: &times[..1],
            working: false,
            task: true,
            agents: vec![(&worker, &worker_times, false)],
            context: 0.1,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(25),
        });
        assert_eq!(
            task,
            [you, Row::Plan, Row::Log { from: From::Agent(0), range: 0..1, live: false }, Row::Card { from: From::Agent(0), item: 1 }]
        );
    }

    #[test]
    fn an_agents_yield_is_its_result_not_a_step() {
        let think = Item::Thinking { id: "t".into(), text: "done, hand it in".into() };
        let mut yielded = call(ToolKind::Other, "yield", None, ToolStatus::Done);
        yielded.output = "I wrote all four files.".into();
        let mut checked = call(ToolKind::Edit, "write: src/a.cpp +1 more", Some("src/a.cpp"), ToolStatus::Done);
        checked.id = "dove-tool-2".into();
        checked.card = Some(ToolCard::Edit(EditCard { files: Vec::new(), legacy: false }));
        let mut further = call(ToolKind::Edit, "write: src/a.cpp +1 more (b.cpp)", Some("src/b.cpp"), ToolStatus::Done);
        further.id = "dove-tool-2-2".into();
        let items = [
            Item::User { id: "u".into(), text: "assignment".into(), attachments: Vec::new() },
            Item::Tool(checked),
            Item::Tool(further),
            think,
            Item::Tool(yielded),
        ];
        let times = [at(0), at(1), at(1), at(2), at(9)];
        let inputs = |task: bool| Inputs {
            items: &items,
            times: &times,
            working: false,
            task,
            agents: Vec::new(),
            context: 0.1,
            rewound_from: None,
            brief: (!task).then(|| "From the plan: x".into()),
            said: &[],
            now: at(20),
        };
        // Its own chat: the card and the file it covers are its log, the
        // yield is what it handed in.
        assert_eq!(
            build(&inputs(false)),
            [Row::Brief("From the plan: x".into()), Row::Log { from: From::Shown, range: 1..5, live: false }, Row::Result { item: 4 }]
        );
        // The task's chat shows no result row (the lead reports it), and
        // the yield is no step of the log.
        let task_rows = build(&inputs(true));
        assert!(!task_rows.iter().any(|row| matches!(row, Row::Result { .. })), "{task_rows:?}");
        let steps = steps_of(&items, &times, false, &[]);
        assert_eq!(steps.iter().map(|step| step.item).collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn an_agent_at_work_shows_its_log_live_and_folds_it_when_done() {
        let think = |text: &str| Item::Thinking { id: text.into(), text: text.into() };
        let mut read = call(ToolKind::Read, "read: src/core/Window.h", None, ToolStatus::Done);
        read.locations = vec!["src/core/Window.h".into(), "src/core/Window.cpp".into()];
        let items = [
            Item::User { id: "u".into(), text: "assignment".into(), attachments: Vec::new() },
            think("first the window code"),
            Item::Tool(read),
            think("the cursor is loaded wrong"),
        ];
        let times = [at(0), at(1), at(3), at(4)];
        let rows = |working: bool| {
            build(&Inputs {
                items: &items,
                times: &times,
                working,
                task: false,
                agents: Vec::new(),
                context: 0.1,
                rewound_from: None,
                brief: Some("From the plan: x".into()),
                said: &[],
                now: at(20),
            })
        };
        let brief = Row::Brief("From the plan: x".into());
        assert_eq!(rows(true), [brief.clone(), Row::Log { from: From::Shown, range: 1..4, live: true }]);
        assert_eq!(rows(false), [brief, Row::Log { from: From::Shown, range: 1..4, live: false }]);
        // Its thinking now is the log's last step, thinking still; a read
        // of two files names both.
        let steps = steps_of(&items, &times, true, &[]);
        assert_eq!(steps[1].object, Object::Files(vec!["src/core/Window.h".into(), "src/core/Window.cpp".into()]));
        assert_eq!((steps[2].verb.as_ref(), &steps[2].end, steps[2].shows_body), ("Thinking", &End::Running, true));
        // Stopped, it thought; read back with no time after it, no time shows.
        let stopped = steps_of(&items, &times, false, &[]);
        assert_eq!((stopped[2].verb.as_ref(), &stopped[2].end), ("Thought", &End::Took(None)));
    }

    #[test]
    fn every_step_ends_in_one_of_six_ways() {
        let mut ran = call(ToolKind::Execute, "$ cargo check -p dove-git", None, ToolStatus::Done);
        ran.duration = Some(Duration::from_millis(2400));
        let failed = call(ToolKind::Execute, "$ cargo test", None, ToolStatus::Failed);
        let running = call(ToolKind::Execute, "$ cargo build", None, ToolStatus::Running);
        let mut stopped = call(ToolKind::Execute, "$ cargo bench", None, ToolStatus::Failed);
        stopped.output = "Not run: the user stopped this step before the call started, so it had no effect.".into();
        let mut interrupted = call(ToolKind::Execute, "$ cargo doc", None, ToolStatus::Failed);
        interrupted.output = "Interrupted: the user stopped this step while the call was running.".into();
        let mut guarded = call(ToolKind::Execute, "$ rm -rf target", None, ToolStatus::Failed);
        guarded.output = "Stopped by a guard before it ran.".into();
        let asking = call(ToolKind::Execute, "$ git push", None, ToolStatus::Pending);
        let items: Vec<Item> = [ran, failed, running, stopped, interrupted, guarded, asking].into_iter().map(Item::Tool).collect();
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let waiting = [ItemId::from("$ git push")];
        let ends: Vec<End> = steps_of(&items, &times, true, &waiting).into_iter().map(|step| step.end).collect();
        assert_eq!(
            ends,
            [
                End::Took(Some(Duration::from_millis(2400))),
                End::Failed(None),
                End::Running,
                End::Stopped,
                End::Stopped,
                End::NeverRan,
                End::NeedsYou,
            ]
        );
        // A call left running when the session stopped was stopped.
        assert_eq!(steps_of(&items[2..3], &times[2..3], false, &[])[0].end, End::Stopped);
        // A command you stopped while it ran says "[Cancelled]" itself.
        let mut cancelled = call(ToolKind::Execute, "$ sleep 60", None, ToolStatus::Failed);
        cancelled.output = "partial output\n\n[Cancelled]\n".into();
        assert_eq!(steps_of(&[Item::Tool(cancelled)], &[at(0)], false, &[])[0].end, End::Stopped);
        // A command: what it ran in mono and "passed"; running, the command
        // shows under it instead.
        let steps = steps_of(&items, &times, true, &waiting);
        assert_eq!((steps[0].verb.as_ref(), &steps[0].object), ("Ran", &Object::Code("cargo check -p dove-git".into())));
        assert_eq!(steps[0].badge, Some(Badge::pill("passed", Tone::Good)));
        assert_eq!(steps[1].badge, None);
        assert_eq!((steps[2].verb.as_ref(), &steps[2].object, steps[2].shows_body), ("Running", &Object::Nothing, true));
    }

    #[test]
    fn a_step_says_what_it_touched() {
        let read = |paths: &[&str]| {
            let mut read = call(ToolKind::Read, "read", None, ToolStatus::Done);
            read.id = paths.join(",").into();
            read.locations = paths.iter().map(|path| path.into()).collect();
            Item::Tool(read)
        };
        let mut searched = call(ToolKind::Search, "search: \"refresh_gutter\" in crates", None, ToolStatus::Done);
        searched.output = "gutter.rs — 2 matches\n  48 | cx.update(|cx| refresh_gutter(cx));\n 112 | fn refresh_gutter(cx: &mut App) {\n\n2 matches in 1 file".into();
        let mut edited = call(ToolKind::Edit, "edit: src/gutter.rs", None, ToolStatus::Done);
        edited.diff =
            Some(Diff { path: "src/gutter.rs".into(), old_text: Some("a\nb\nc\n".into()), new_text: "a\nB\nc\nd\ne\nf\n".into() });
        let mut editing = edited.clone();
        editing.id = "editing".into();
        editing.status = ToolStatus::Running;
        let streaming = call(ToolKind::Edit, "write", None, ToolStatus::Pending);
        let intent = call(ToolKind::Execute, "Built a 48k-file test repo", None, ToolStatus::Done);
        // A write of three files: its item names the first (its diff); an
        // item per further file has its own.
        let mut wrote = call(ToolKind::Edit, "write: src/gfx/Shader.cpp +2 more", None, ToolStatus::Done);
        wrote.locations = vec!["src/gfx/Shader.cpp".into(), "src/gfx/Texture.cpp".into(), "src/gfx/Sampler.cpp".into()];
        wrote.diff = Some(Diff { path: "src/gfx/Shader.cpp".into(), old_text: None, new_text: "a\nb\n".into() });
        let items = vec![
            read(&["src/gutter.rs", "src/settings.rs"]),
            read(&["a.rs", "b.rs", "Cargo.toml"]),
            Item::Tool(searched),
            Item::Tool(edited),
            Item::Tool(editing),
            Item::Tool(streaming),
            Item::Tool(intent),
            Item::Tool(wrote),
        ];
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let steps = steps_of(&items, &times, true, &[]);
        assert_eq!(steps[0].object, Object::Files(vec!["src/gutter.rs".into(), "src/settings.rs".into()]));
        assert_eq!((steps[1].icon, &steps[1].object), (IconName::FileText, &Object::Note("3 files".into())));
        assert_eq!(
            (steps[2].verb.as_ref(), &steps[2].object, steps[2].opens),
            ("Searched", &Object::Code("\"refresh_gutter\"".into()), true)
        );
        assert_eq!((steps[3].verb.as_ref(), steps[3].counts, steps[3].opens), ("Edited", Some((4, 1)), true));
        // Its diff shows as it is written.
        assert_eq!((steps[4].verb.as_ref(), steps[4].opens, steps[4].shows_body), ("Editing", false, true));
        assert_eq!((steps[5].verb.as_ref(), &steps[5].object), ("Writing", &Object::Note("a file".into())));
        // The model's own words are the step.
        assert_eq!((steps[6].verb.as_ref(), &steps[6].object), ("Built a 48k-file test repo", &Object::Nothing));
        assert_eq!(
            (steps[7].verb.as_ref(), &steps[7].object, steps[7].counts),
            ("Wrote", &Object::Files(vec!["src/gfx/Shader.cpp".into()]), Some((2, 0)))
        );
    }

    #[test]
    fn a_call_still_streaming_says_what_it_will_do() {
        let line = |kind: ToolKind, title: &str| steps::line(&call(kind, title, None, ToolStatus::Pending), true);
        assert_eq!(line(ToolKind::Execute, "bash"), (SharedString::from("Running"), Object::Note("a command".into())));
        assert_eq!(line(ToolKind::Read, "read"), (SharedString::from("Reading"), Object::Note("a file".into())));
        assert_eq!(line(ToolKind::Fetch, "web_search"), (SharedString::from("Searching"), Object::Note("the web".into())));
        assert_eq!(line(ToolKind::Other, "browser"), (SharedString::from("Using"), Object::Code("browser".into())));
        // A refused yield is a step it tries again.
        let refused = steps_of(&[Item::Tool(call(ToolKind::Other, "yield", None, ToolStatus::Failed))], &[at(0)], false, &[]);
        assert_eq!((refused[0].verb.as_ref(), &refused[0].end), ("Handed in", &End::Failed(None)));
    }

    #[test]
    fn a_thought_says_its_first_line_and_how_long_it_took() {
        let think = |id: &str, text: &str| Item::Thinking { id: id.into(), text: text.into() };
        let items = [think("a", "\n  The gutter is refreshed from spawn.\nMore."), think("b", " "), think("c", "hmm")];
        let times = [at(0), at(4), at(4)];
        let steps = steps_of(&items, &times, false, &[]);
        // Blank thinking is no step.
        assert_eq!(steps.len(), 2);
        assert_eq!((steps[0].verb.as_ref(), &steps[0].object), ("Thought", &Object::Note("The gutter is refreshed from spawn.".into())));
        assert_eq!(
            (steps[0].end.clone(), format_precise_elapsed(Duration::from_secs(4))),
            (End::Took(Some(Duration::from_secs(4))), "4s".to_string())
        );
        // Its last words came at 2.6 s, before what followed: 3 s.
        let ended = |id: &ItemId| (id.as_ref() == "a").then(|| at(0) + Duration::from_millis(2600));
        let facts = Facts { items: &items, times: &times, working: false, waiting: &[], ended: &ended, began: &|_| None };
        assert_eq!(steps::steps(0..1, &facts)[0].end, End::Took(Some(Duration::from_secs(3))));
        // A short one keeps its tenths rather than showing no time.
        let ended = |id: &ItemId| (id.as_ref() == "a").then(|| at(0) + Duration::from_millis(400));
        let facts = Facts { items: &items, times: &times, working: false, waiting: &[], ended: &ended, began: &|_| None };
        assert_eq!(steps::steps(0..1, &facts)[0].end, End::Took(Some(Duration::from_millis(400))));
    }

    #[test]
    fn a_log_says_how_long_it_worked_and_what_it_did() {
        let think = Item::Thinking { id: "t".into(), text: "look".into() };
        let read = |path: &str| Item::Tool(call(ToolKind::Read, &format!("read: {path}"), Some(path), ToolStatus::Done));
        let searched = Item::Tool(call(ToolKind::Search, "search: \"refresh_gutter\"", None, ToolStatus::Done));
        let mut edited = call(ToolKind::Edit, "edit: src/gutter.rs", None, ToolStatus::Done);
        edited.diff = Some(Diff { path: "src/gutter.rs".into(), old_text: Some("a\n".into()), new_text: "b\nc\n".into() });
        let ran = Item::Tool(call(ToolKind::Execute, "$ cargo check", None, ToolStatus::Done));
        let items = [think.clone(), read("gutter.rs"), read("settings.rs"), searched, think, Item::Tool(edited), ran];
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let steps = steps_of(&items, &times, false, &[]);
        let took = Duration::from_secs(38);
        // Folded: what it did besides the changes and commands its chips show.
        assert_eq!(header(&steps, &items, false, false, took), ("Worked 38s".to_string(), " · read 2 files · 1 search".to_string()));
        assert_eq!(tallies(&steps, &items), ["read 2 files", "1 search"]);
        // Opened, and at work: its steps and the files it changed.
        assert_eq!(header(&steps, &items, false, true, took).1, " · 7 steps · 1 file changed");
        assert_eq!(header(&steps, &items, true, true, Duration::from_secs(24)).0, "Working 24s");
        // Only thinking, the first second: no count yet.
        assert_eq!(header(&steps[..1], &items, true, true, Duration::from_secs(6)), ("Working 6s".to_string(), String::new()));
        assert_eq!(header(&steps[..1], &items, false, false, Duration::from_secs(4)), ("Thought 4s".to_string(), String::new()));
        // A log of one command says nothing more; of more, how many steps.
        assert_eq!(tallies(&steps[6..], &items), Vec::<String>::new());
        assert_eq!(tallies(&steps[5..], &items), ["2 steps"]);
        assert_eq!(clock(Duration::from_secs(372)), "6m 12s");
        // A step too fast to read as tenths says so, rather than "0.0s".
        assert_eq!(format_precise_elapsed(Duration::from_millis(3)), "<0.1s");
        assert_eq!(format_precise_elapsed(Duration::from_millis(60)), "0.1s");
        assert_eq!(format_precise_elapsed(Duration::from_millis(300)), "0.3s");
        assert_eq!(format_precise_elapsed(Duration::from_millis(1140)), "1.1s");
        assert_eq!(format_precise_elapsed(Duration::from_millis(12_400)), "12s");
        assert_eq!(format_precise_elapsed(Duration::from_secs(100)), "1m 40s");
    }

    /// #727: a model reading a long conversation takes half a minute to its
    /// first words; the log says so rather than only counting up.
    #[test]
    fn a_log_without_steps_says_it_waits_for_the_model() {
        let waiting = |items: &[Item], context| {
            let times = vec![at(0); items.len()];
            steps::waiting_for_reply(&steps_of(items, &times, true, &[]), items, context)
        };
        let says = |text: &str| Some(text.to_string());
        assert_eq!(waiting(&[], Some(793_945)), says(" · waiting for the model to reply · 794k tokens of context"));
        // A new chat, or an agent that doesn't report its context.
        assert_eq!(waiting(&[], Some(0)), says(" · waiting for the model to reply"));
        assert_eq!(waiting(&[], None), says(" · waiting for the model to reply"));
        // Blank thinking is nothing to see yet; its first words are.
        let think = |text: &str| Item::Thinking { id: "t".into(), text: text.into() };
        assert_eq!(waiting(&[think("")], None), says(" · waiting for the model to reply"));
        assert_eq!(waiting(&[think("hmm")], None), None);
        // A call at work that is no step (work handed out): not the model.
        assert_eq!(waiting(&[Item::Tool(call(ToolKind::Task, "task", None, ToolStatus::Running))], None), None);
        assert_eq!(
            waiting(&[Item::Tool(call(ToolKind::Task, "task", None, ToolStatus::Done))], None),
            says(" · waiting for the model to reply")
        );
    }

    /// #349: a log at work that you paused says so, and its time stops at
    /// the pause.
    #[test]
    fn a_paused_log_says_paused_and_stops_its_clock() {
        let read = |path: &str| Item::Tool(call(ToolKind::Read, &format!("read: {path}"), Some(path), ToolStatus::Done));
        let items = [read("gutter.rs"), read("settings.rs")];
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let steps = steps_of(&items, &times, true, &[]);
        // Paused at 13m 21s: later frames measure to the pause, not to now.
        let paused_at = at(801);
        let took = steps::span(&items, &times, 0..items.len(), true, paused_at);
        assert_eq!(steps::paused_header(&steps, &items, true, took), ("Paused after 13m 21s".to_string(), " · 2 steps".to_string()));
        assert_eq!(header(&steps, &items, true, true, took).0, "Working 13m 21s", "not paused: still working");
    }

    #[test]
    fn a_call_behind_one_asking_you_waits_on_you_too() {
        let asking = call(ToolKind::Execute, "$ git push", None, ToolStatus::Pending);
        let queued = call(ToolKind::Execute, "$ cargo test", None, ToolStatus::Pending);
        let items: Vec<Item> = [asking, queued].into_iter().map(Item::Tool).collect();
        let times = [at(0), at(1)];
        let steps = steps_of(&items, &times, true, &[ItemId::from("$ git push")]);
        assert_eq!(steps.iter().map(|step| step.end.clone()).collect::<Vec<_>>(), [End::NeedsYou, End::NeedsYou]);
        // No timer: it hasn't started.
        assert_eq!(steps[1].time, None);
        // Answered, it starts; one in front of the question runs as before.
        assert_eq!(steps_of(&items, &times, true, &[])[1].end, End::Running);
        let reversed: Vec<Item> = items.iter().rev().cloned().collect();
        assert_eq!(steps_of(&reversed, &times, true, &[ItemId::from("$ git push")])[0].end, End::Running);
    }

    #[test]
    fn a_log_reads_stopped_only_when_you_stopped_its_turn() {
        let mut alone = call(ToolKind::Execute, "$ sleep 60", None, ToolStatus::Failed);
        alone.output = "Interrupted: the user stopped this command while it was running; your turn goes on. It may have done part of its work: check the state before you rely on it or run it again.".into();
        let mut ran = call(ToolKind::Execute, "$ cargo check", None, ToolStatus::Done);
        ran.duration = Some(Duration::from_secs(2));
        let items: Vec<Item> = [alone.clone(), ran].into_iter().map(Item::Tool).collect();
        let times = [at(0), at(1)];
        let steps = steps_of(&items, &times, false, &[]);
        assert_eq!(steps[0].end, End::Stopped, "the call itself still reads stopped");
        assert_eq!(header(&steps, &items, false, false, Duration::from_secs(7)).0, "Worked 7s");
        // The turn stopped while a call ran.
        let mut cut = alone;
        cut.output = "Interrupted: the user stopped this step while the call was running. It may have done part of its work.".into();
        let items = [Item::Tool(cut)];
        let steps = steps_of(&items, &times[..1], false, &[]);
        assert_eq!(header(&steps, &items, false, false, Duration::from_secs(7)).0, "Stopped after 7s");
    }

    #[test]
    fn a_log_starts_at_your_message_and_ends_at_what_came_next() {
        let user = Item::User { id: "u".into(), text: "go".into(), attachments: Vec::new() };
        let blank = Item::Assistant { id: "b".into(), text: "".into() };
        let read = Item::Tool(call(ToolKind::Read, "read: a.rs", Some("a.rs"), ToolStatus::Done));
        let mut ran = call(ToolKind::Execute, "$ cargo check", None, ToolStatus::Done);
        ran.duration = Some(Duration::from_secs(5));
        let items = [user, blank, read, Item::Tool(ran)];
        let times = [at(0), at(2), at(10), at(30)];
        assert_eq!(steps::span(&items, &times, 2..4, false, at(99)), Duration::from_secs(35));
        assert_eq!(steps::span(&items, &times, 2..3, false, at(99)), Duration::from_secs(30));
        assert_eq!(steps::span(&items, &times, 2..4, true, at(40)), Duration::from_secs(40));
    }

    #[test]
    fn a_stopped_turn_that_waited_on_approvals_counts_until_it_stopped() {
        let user = Item::User { id: "u".into(), text: "run it".into(), attachments: Vec::new() };
        let waited = Item::Tool(call(ToolKind::Execute, "$ cargo test", None, ToolStatus::Failed));
        let items = [user, waited];
        let times = [at(0), at(2)];
        // Stopped at t=62s after waiting a minute on an approval: reports 62s, not 2s.
        let took = steps::span_until(&items, &times, 1..2, false, at(99), Some(at(62)));
        assert_eq!(took, Duration::from_secs(62));
        assert_eq!(steps::clock(took), "1m 2s");
    }

    /// A sent bubble with one picture `pixels` big, or `tiles` of them, in a
    /// chat row `row` px wide: the bubble's and the first picture's size.
    fn laid_out(row: f32, pixels: Option<(u32, u32)>, tiles: usize) -> [(f32, f32); 2] {
        use gpui_kit::*;
        use std::{cell::Cell, rc::Rc};
        type Slot = Rc<Cell<Bounds<Pixels>>>;
        struct Probe {
            row: f32,
            shape: (f32, f32),
            tiles: usize,
            slots: [Slot; 2],
        }
        fn seen(slot: &Slot) -> impl IntoElement {
            let slot = slot.clone();
            canvas(move |bounds, _, _| slot.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
        }
        impl Render for Probe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let (widest, ratio) = self.shape;
                let pictures = (0..self.tiles).map(|ix| {
                    let picture = super::sent_picture_box(widest, ratio);
                    if ix == 0 { picture.child(seen(&self.slots[1])) } else { picture }
                });
                let grid = super::sent_picture_grid(self.tiles).children(pictures);
                let bubble = super::sent_bubble_box(250., Some(widest)).relative().px(px(super::SENT_PADDING / 2.));
                div().w(px(self.row)).flex().flex_col().items_end().child(bubble.child(seen(&self.slots[0])).child(grid))
            }
        }
        let slots: [Slot; 2] = Default::default();
        let shape = if tiles == 1 { super::sent_picture_shape(pixels) } else { (super::SENT_PICTURE_WIDTH, 4. / 3.) };
        let cx = gpui_test::TestAppContext::single();
        let probe = Probe { row, shape, tiles, slots: slots.clone() };
        let window =
            cx.update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| probe)).expect("the test platform opens windows"));
        cx.update(|cx| {
            AnyWindowHandle::from(window).update(cx, |_, window, cx| window.draw(cx).clear(cx)).expect("the window draws");
        });
        slots.map(|slot| (f32::from(slot.get().size.width), f32::from(slot.get().size.height)))
    }

    #[test]
    fn a_sent_picture_grows_with_the_chat_and_keeps_its_shape() {
        let screenshot = Some((1230, 935));
        let mut last = 0.;
        for row in [292., 400., 560., 858.] {
            let [bubble, picture] = laid_out(row, screenshot, 1);
            assert!(bubble.0 <= row, "row={row}: {bubble:?}");
            assert!((picture.0 - (bubble.0 - 22.)).abs() <= 1., "row={row}: the picture fills its bubble, {picture:?} in {bubble:?}");
            assert!((picture.0 / picture.1 - 1230. / 935.).abs() < 0.02, "row={row}: {picture:?}");
            assert!(picture.0 > last, "row={row}: {picture:?} isn't wider than {last}");
            last = picture.0;
        }
        // However wide the chat is, the picture leaves room for the rest.
        let [_, picture] = laid_out(1600., screenshot, 1);
        assert!((picture.1 - super::SENT_PICTURE_HEIGHT).abs() <= 1., "{picture:?}");
        // A small one isn't blown up, and its bubble stays as a text's.
        let [bubble, picture] = laid_out(858., Some((90, 60)), 1);
        assert_eq!((bubble.0, picture), (250., (90., 60.)));
    }

    #[test]
    fn several_sent_pictures_share_the_bubble() {
        for row in [292., 858.] {
            for (tiles, columns) in [(2, 2.), (3, 3.), (4, 2.), (5, 3.)] {
                let [bubble, tile] = laid_out(row, None, tiles);
                let across = (bubble.0 - 22. - 4. * (columns - 1.)) / columns;
                assert!((tile.0 - across).abs() <= 1., "row={row} tiles={tiles}: {tile:?} in {bubble:?}");
                assert!((tile.0 / tile.1 - 4. / 3.).abs() < 0.05, "row={row} tiles={tiles}: {tile:?}");
            }
        }
    }

    #[test]
    fn a_wider_bubble_fits_more_text_before_it_folds() {
        assert_eq!(super::sent_chars_per_line(250., None, 858.), super::USER_CHARS_PER_LINE);
        assert_eq!(super::sent_chars_per_line(250., Some(640.), 0.), super::USER_CHARS_PER_LINE);
        let text = "word ".repeat(50);
        assert!(super::user_message_collapsible(&text));
        assert!(super::estimated_lines_of(&text, super::sent_chars_per_line(250., Some(640.), 858.)) <= super::USER_COLLAPSE_AFTER_LINES);
    }

    #[test]
    fn sent_message_file_attachments_are_kept_separate_from_images() {
        let attachments = vec![
            dove_agents::Attachment {
                path: std::path::PathBuf::from("README.md"),
                mime: "text/markdown".into(),
                kind: dove_agents::AttachmentKind::File,
            },
            dove_agents::Attachment {
                path: std::path::PathBuf::from("shot.png"),
                mime: "image/png".into(),
                kind: dove_agents::AttachmentKind::Image,
            },
            dove_agents::Attachment {
                path: std::path::PathBuf::from("notes.py"),
                mime: "text/plain".into(),
                kind: dove_agents::AttachmentKind::File,
            },
        ];
        let files: Vec<&str> = super::attached_files(&attachments).into_iter().filter_map(|a| a.path.to_str()).collect();
        assert_eq!(files, ["README.md", "notes.py"]);
    }

    #[test]
    fn a_long_log_folds_its_steps_by_kind() {
        let mut items: Vec<Item> = Vec::new();
        let mut push = |mut call: ToolCall| {
            call.id = format!("c{}", items.len()).into();
            call.duration = Some(Duration::from_millis(500));
            items.push(Item::Tool(call));
        };
        for ix in 0..12 {
            push(call(ToolKind::Read, &format!("read: src/f{ix}.rs"), Some(&format!("src/f{ix}.rs")), ToolStatus::Done));
        }
        for _ in 0..4 {
            push(call(ToolKind::Search, "search: \"x\"", None, ToolStatus::Done));
        }
        for ix in 0..5 {
            let mut edit = call(ToolKind::Edit, &format!("edit: src/f{ix}.rs"), None, ToolStatus::Done);
            edit.diff = Some(Diff { path: format!("src/f{ix}.rs").into(), old_text: Some("a\n".into()), new_text: "b\nc\n".into() });
            push(edit);
        }
        for ix in 0..6 {
            push(call(ToolKind::Execute, &format!("$ cargo test {ix}"), None, if ix == 3 { ToolStatus::Failed } else { ToolStatus::Done }));
        }
        // The read it is on now stays out of the kinds.
        push(call(ToolKind::Read, "read: src/now.rs", Some("src/now.rs"), ToolStatus::Running));
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let steps = steps_of(&items, &times, true, &[]);
        assert!(steps.len() >= LONG);
        let groups = groups(&steps, &items);
        assert_eq!(groups.iter().map(|group| group.steps.len()).collect::<Vec<_>>(), [12, 4, 5, 6]);
        let lines: Vec<_> = groups.iter().map(|group| group_line(group, &steps, &items)).collect();
        assert_eq!(
            (lines[0].verb.as_ref(), &lines[0].object, &lines[0].end),
            ("Read", &Object::Note("12 files".into()), &End::Took(Some(Duration::from_secs(6))))
        );
        assert_eq!(&lines[1].object, &Object::Note("4 times".into()));
        assert_eq!((lines[2].verb.as_ref(), &lines[2].object, lines[2].counts), ("Edited", &Object::Note("5 files".into()), Some((10, 5))));
        assert_eq!((&lines[3].object, &lines[3].end), (&Object::Note("6 commands".into()), &End::Failed(Some("1 failed".into()))));
    }

    #[test]
    fn a_read_says_its_lines_and_a_search_what_it_found() {
        let mut one = call(ToolKind::Read, "read: src/gutter.rs:30-88", Some("src/gutter.rs"), ToolStatus::Done);
        assert_eq!(lines_read(&one), [("src/gutter.rs".into(), Some("lines 30–88".to_string()))]);
        one.output = "  1 | fn a() {}\nlines 1–64 of 64 · v3".into();
        assert_eq!(lines_read(&one)[0].1.as_deref(), Some("whole file"));
        let mut several = call(ToolKind::Read, "read", None, ToolStatus::Done);
        several.locations = vec!["/p/src/gutter.rs".into(), "/p/Cargo.toml".into()];
        several.output = "== src/gutter.rs ==\n 30 | a\nlines 30–88 of 1,204\n\n== Cargo.toml ==\n  1 | [package]\nlines 1–9 of 9".into();
        let lines: Vec<Option<String>> = lines_read(&several).into_iter().map(|(_, lines)| lines).collect();
        assert_eq!(lines, [Some("lines 30–88".to_string()), Some("whole file".to_string())]);
        // Opened, a read of two files lists them under a line that counts them.
        let opened = steps_of(&[Item::Tool(several)], &[at(0)], false, &[]).remove(0).opened;
        assert_eq!(opened, Some(Object::Note("2 files".into())));
        let found = search::found(
            "gutter.rs — 2 matches\n  47 : before\n  48 | refresh_gutter(cx));\n\nwatcher.rs — 1 match\n  27 | refresh_gutter(cx);\n\n3 matches in 2 files · showing 1–3",
        );
        assert_eq!(found.total.as_deref(), Some("3 matches in 2 files"));
        assert_eq!(found.hits.iter().map(|hit| (hit.path.as_str(), hit.line)).collect::<Vec<_>>(), [("gutter.rs", 48), ("watcher.rs", 27)]);
        assert_eq!(search::query("search: \"say \\\"hi\\\"\" in src").as_deref(), Some("\"say \\\"hi\\\"\""));
        assert_eq!(search::query("grep: fn main in src").as_deref(), Some("\"fn main\""));
        // A hit far into its line shows from its match; one near its start whole.
        assert_eq!(search::around("        cx.update(|cx| refresh_gutter(cx));", "refresh_gutter"), "…refresh_gutter(cx));");
        assert_eq!(search::around("fn refresh_gutter(cx: &mut App) {}", "refresh_gutter"), "fn refresh_gutter(cx: &mut App) {}");
        assert_eq!(search::around("let x = Ünïcode_padding_here; REFRESH_gutter()", "refresh_gutter"), "…REFRESH_gutter()");
        assert_eq!(search::around("no match in this rather long line", "fn\\s+main"), "no match in this rather long line");
        assert!(!is_intent("search: \"fn main\" in src"));
        assert!(is_intent("Recorded a baseline profile"));
    }

    #[test]
    fn an_edit_shows_its_change() {
        let mut edit = call(ToolKind::Edit, "edit: src/gutter.rs", None, ToolStatus::Done);
        edit.diff = Some(Diff { path: "src/gutter.rs".into(), old_text: Some("a\nold\nc\n".into()), new_text: "a\nnew\nmore\nc\n".into() });
        let rows: Vec<(bool, String, Option<u32>)> = diff_rows(&edit).into_iter().map(|row| (row.added, row.text, row.line)).collect();
        assert_eq!(rows, [(false, "old".to_string(), None), (true, "new".to_string(), Some(2)), (true, "more".to_string(), Some(3))]);
        // Shown, the rows lose the indent they share (blank rows don't count).
        let row = |added: bool, text: &str| DiffRow { added, text: text.into(), line: None };
        let mut rows = [row(false, "        let a = 1;"), row(true, ""), row(true, "        if b {"), row(true, "            c();")];
        dedent(&mut rows);
        assert_eq!(rows.map(|row| row.text), ["let a = 1;", "", "if b {", "    c();"]);
        // Read back: its card's hunks; a file it replaced has none to show,
        // and no counts (not "+0 −0").
        edit.diff = None;
        edit.card = Some(ToolCard::Edit(EditCard {
            files: vec![EditCardFile {
                path: "src/gutter.rs".into(),
                action: "replace".into(),
                hunks: vec![EditHunk { removed: vec!["x".into()], added: vec!["y".into()] }],
            }],
            legacy: false,
        }));
        assert_eq!(diff_rows(&edit).len(), 2);
        let counts = |edit: &ToolCall| steps_of(&[Item::Tool(edit.clone())], &[at(0)], false, &[])[0].counts;
        assert_eq!(counts(&edit), Some((1, 1)));
        edit.card = None;
        assert_eq!((diff_rows(&edit).len(), counts(&edit)), (0, None));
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
        assert_eq!(retry_delay("x. Retrying in 1m 30s (attempt 2 of 5)."), Some(Duration::from_secs(90)));
        assert_eq!(retry_delay("x. Retrying in 1h 05m (attempt 2 of 5)."), Some(Duration::from_secs(3900)));
        assert_eq!(format_rounded_tokens(6_200), "6k");
        assert_eq!(format_rounded_tokens(188_400), "188k");
        assert_eq!(format_rounded_tokens(950), "950");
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
                Row::Log { from: From::Agent(0), range: 0..1, live: false },
            ]
        );
        // Finished, its edit is the plan's "lines to keep": no row of its own.
        let edited = [
            Item::Tool(call(ToolKind::Read, "read: a.rs", Some("a.rs"), ToolStatus::Done)),
            say("w"),
            Item::Tool(call(ToolKind::Edit, "edit: a.rs", Some("a.rs"), ToolStatus::Done)),
        ];
        let finished = build(&Inputs { agents: vec![(&edited, &worker_times, false)], brief: None, ..inputs });
        assert_eq!(
            finished,
            [
                Row::User { item: 0, user: 0 },
                Row::Reply { item: 1 },
                Row::Plan,
                Row::Log { from: From::Agent(0), range: 0..1, live: false }
            ]
        );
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
        // Only your message so far, or an answer with no text yet: the log
        // at work, not an empty chat over Stop.
        let you = Row::User { item: 0, user: 0 };
        assert_eq!(rows(std::slice::from_ref(&user)), [you.clone(), Row::Log { from: From::Shown, range: 1..1, live: true }]);
        assert_eq!(rows(&[user.clone(), say(" ")]), [you.clone(), Row::Log { from: From::Shown, range: 2..2, live: true }]);
        // Its reply streaming says enough.
        assert_eq!(rows(&[user.clone(), say("It refreshes")]), [you.clone(), Row::Reply { item: 1 }]);
        // An edit it finished, thinking what's next: still at work.
        let edited = Item::Tool(call(ToolKind::Edit, "edit: a.rs", Some("a.rs"), ToolStatus::Done));
        assert_eq!(rows(&[user.clone(), edited]), [you, Row::Log { from: From::Shown, range: 1..2, live: true }]);
        // Waiting on the agents it started: the plan shows them at work once an agent exists.
        let task = Item::Tool(call(ToolKind::Task, "task", None, ToolStatus::Running));
        let with_agent = build(&Inputs {
            items: &[user.clone(), say("Split it"), task.clone()],
            times: &times[..3],
            working: true,
            task: true,
            agents: vec![(&[], &[], true)],
            context: 0.1,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        });
        assert_eq!(with_agent, [Row::User { item: 0, user: 0 }, Row::Reply { item: 1 }, Row::Plan]);
        // Before any agent has registered (or with an empty plan), no empty "0 of 0 done" Plan card appears.
        assert_eq!(
            rows(&[user.clone(), say("Split it"), task]),
            [Row::User { item: 0, user: 0 }, Row::Reply { item: 1 }, Row::Log { from: From::Shown, range: 2..3, live: true }]
        );
        // A failed task call stays visible in the work log and never emits an empty Plan card.
        let mut failed_task = call(ToolKind::Task, "task", None, ToolStatus::Failed);
        failed_task.output = "Nothing started: declined by policy.".into();
        let failed = build(&Inputs {
            items: &[user.clone(), say("Split it"), Item::Tool(failed_task.clone())],
            times: &times[..3],
            working: false,
            task: true,
            agents: Vec::new(),
            context: 0.1,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        });
        assert_eq!(
            failed,
            [Row::User { item: 0, user: 0 }, Row::Reply { item: 1 }, Row::Log { from: From::Shown, range: 2..3, live: false }]
        );
        // A failed task call followed by a later successful task places Row::Plan at the successful turn.
        let ok_task = call(ToolKind::Task, "task", None, ToolStatus::Done);
        let two_turns_times = [at(0), at(1), at(2), at(3), at(4)];
        let two_turns = build(&Inputs {
            items: &[user.clone(), Item::Tool(failed_task), say("Retrying"), user.clone(), Item::Tool(ok_task)],
            times: &two_turns_times,
            working: false,
            task: true,
            agents: vec![(&[], &[], false)],
            context: 0.1,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        });
        assert_eq!(
            two_turns,
            [
                Row::User { item: 0, user: 0 },
                Row::Log { from: From::Shown, range: 1..2, live: false },
                Row::Reply { item: 2 },
                Row::User { item: 3, user: 1 },
                Row::Plan,
            ]
        );
        // An empty Plan item with zero subagents does not emit an empty Plan card either.
        let empty_plan = build(&Inputs {
            items: &[user.clone(), Item::Plan { id: "p".into(), entries: Vec::new() }],
            times: &times[..2],
            working: false,
            task: true,
            agents: Vec::new(),
            context: 0.1,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        });
        assert_eq!(empty_plan, [Row::User { item: 0, user: 0 }]);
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
        let said_row = at_row(|row| matches!(row, Row::Said { .. }));
        assert_eq!(rows[said_row], Row::Said { item: 2, ordinal: 0, text: "for 0 ms, treat it\nas off".into() });
        assert_eq!(rows.iter().filter(|row| matches!(row, Row::Said { .. })).count(), 1);
        assert!(at_row(|row| matches!(row, Row::Log { .. })) < said_row);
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
        assert!(!rows.iter().any(|row| matches!(row, Row::Log { range, .. } if range.contains(&2))), "{rows:?}");
        assert!(rows.iter().any(|row| matches!(row, Row::Log { range, .. } if range.contains(&4))), "{rows:?}");
    }

    /// Copy under your message copies the words you wrote and their own
    /// code, not the reply's quote, the lines sent along as chips or the
    /// selection.
    #[test]
    fn copying_your_message_leaves_out_what_was_sent_along() {
        use crate::panes::agent::code_context::{Part, text};
        let message = text(&[
            Part::Text("> the agent's line\nwhy does this fail?\n".into()),
            Part::lines("src/main.rs", 0, vec!["fn main() {}".to_owned()], "rust"),
        ]);
        assert!(message.contains("fn main() {}"), "{message}");
        assert_eq!(super::copied_text(&message), "why does this fail?");
        assert_eq!(super::copied_text("also this\n\n`src/main.rs:3`"), "also this");
        let own = super::copied_text("rename it:\n\n```rust\nfn foo() {}\n```");
        assert!(own.starts_with("rename it:") && own.contains("fn foo() {}"), "{own}");
    }

    #[test]
    fn a_message_after_one_the_runtime_inserted_is_named_by_every_user_item() {
        let user = |id: &str, text: &str| Item::User { id: id.into(), text: text.into(), attachments: Vec::new() };
        let say = |text: &str| Item::Assistant { id: text.into(), text: text.into() };
        // Turn 1 takes in a briefing from another agent and a reminder;
        // turn 2's message is the 4th user item.
        let items = [
            user("u1", "fix the gutter"),
            say("looking"),
            user("b", "<flock-briefing>Parser: done</flock-briefing>"),
            user("r", "<system-reminder>an MCP server connected</system-reminder>"),
            say("fixed"),
            user("u2", "now the tests"),
            say("added"),
        ];
        let times: Vec<SystemTime> = (0..items.len() as u64).map(at).collect();
        let rows = build(&Inputs {
            items: &items,
            times: &times,
            working: false,
            task: true,
            agents: Vec::new(),
            context: 0.1,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        });
        let users: Vec<&Row> = rows.iter().filter(|row| matches!(row, Row::User { .. })).collect();
        assert_eq!(users, [&Row::User { item: 0, user: 0 }, &Row::User { item: 5, user: 3 }]);
    }

    #[test]
    fn monotone_stable_head_advances_across_20kb_streaming_reply() {
        let mut full = String::with_capacity(24_000);
        for i in 0..8 {
            full.push_str(&format!("Paragraph {i}: summary of subsystem.\n\n```rust src/mod_{i}.rs:1-40\n"));
            for line in 0..45 {
                full.push_str(&format!("pub fn step_{i}_{line}(x: u64) -> u64 {{ x.wrapping_add({line}) }}\n"));
            }
            full.push_str("```\n\n");
        }
        assert!(full.len() > 20_000);

        // Simulate streaming in ~128-byte increments using the stable-head boundary logic.
        let mut stable_bytes = 0usize;
        let mut total_closed = 0usize;
        let mut bytes_rescanned = 0usize;
        let mut pos = 0usize;
        while pos < full.len() {
            pos = (pos + 128).min(full.len());
            while pos < full.len() && !full.is_char_boundary(pos) {
                pos += 1;
            }
            let prefix = &full[..pos];
            let base = stable_bytes;
            let tail = &prefix[base..];
            bytes_rescanned += tail.len();
            let tail_spans = super::spans_with_offsets(tail);
            let last_ix = tail_spans.len().saturating_sub(1);
            for (ix, (span, rel_end)) in tail_spans.iter().enumerate() {
                let abs_end = base + *rel_end;
                let closed = ix < last_ix || (matches!(span, Span::Code { open: false, .. }) && prefix[..abs_end].ends_with('\n'));
                if closed {
                    stable_bytes = abs_end;
                    total_closed += 1;
                } else {
                    break;
                }
            }
        }
        assert_eq!(total_closed, 16, "8 text spans + 8 closed code blocks");
        assert!(stable_bytes > 20_000);
        // Full O(N^2) rescanning would scan ~pos^2/(2*128) ≈ 1.8M bytes;
        // stable-head rescanning stays bounded to O(block_size * chunks).
        let naive_bytes = (full.len() * (full.len() / 128)) / 2;
        assert!(bytes_rescanned < naive_bytes / 4, "rescanned {bytes_rescanned} vs naive {naive_bytes}");
    }

    #[gpui_kit::test]
    fn reply_sync_does_not_freeze_incomplete_closing_fence(cx: &mut gpui_kit::TestAppContext) {
        let mut reply = super::Reply::default();
        let fade = super::TextViewMotion::default();
        cx.update(|cx| {
            gpui_kit::init(cx);
            // Stream an open code block followed by a trailing ``` without newline.
            reply.sync("```rust\nlet x = 1;\n```", &fade, cx);
            assert_eq!(reply.stable_bytes, 0, "closing fence without trailing newline must not freeze");
            assert_eq!(reply.stable_segments, 0);

            // Once the newline arrives, the closed block freezes cleanly.
            reply.sync("```rust\nlet x = 1;\n```\nDone.", &fade, cx);
            assert!(reply.stable_segments >= 1);
            assert!(reply.stable_bytes > 0);
            assert_eq!(reply.segments.len(), 2);
        });
    }

    #[test]
    fn fork_divider_collapses_and_expands_inherited_rows_while_keeping_user_indices() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let items = [
            Item::User { id: "u0".into(), text: "main prompt".into(), attachments: Vec::new() },
            Item::Assistant { id: "a0".into(), text: "main reply".into() },
            Item::User { id: "u1".into(), text: "why IMMEDIATE?".into(), attachments: Vec::new() },
            Item::Assistant { id: "a1".into(), text: "avoids BUSY_SNAPSHOT".into() },
        ];
        let times = [at(0), at(1), at(10), at(12)];
        let inputs = Inputs {
            items: &items,
            times: &times,
            working: false,
            task: true,
            agents: Vec::new(),
            context: 0.2,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        };
        let collapsed = super::build_with_fork(&inputs, Some((2, 2)), false);
        assert_eq!(collapsed, [Row::ForkDivider { messages: 2, expanded: false }, Row::User { item: 2, user: 1 }, Row::Reply { item: 3 },]);
        let expanded = super::build_with_fork(&inputs, Some((2, 2)), true);
        assert_eq!(
            expanded,
            [
                Row::User { item: 0, user: 0 },
                Row::Reply { item: 1 },
                Row::ForkDivider { messages: 2, expanded: true },
                Row::User { item: 2, user: 1 },
                Row::Reply { item: 3 },
            ]
        );
    }

    #[test]
    fn compaction_dividers_and_live_banner_place_at_cut_points_and_stay_visible_below_warning() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let items = [
            Item::User { id: "u0".into(), text: "first".into(), attachments: Vec::new() },
            Item::Assistant { id: "a0".into(), text: "reply 0".into() },
            Item::User { id: "u1".into(), text: "second".into(), attachments: Vec::new() },
            Item::Assistant { id: "a1".into(), text: "reply 1".into() },
        ];
        let times = [at(0), at(1), at(10), at(12)];
        let inputs = Inputs {
            items: &items,
            times: &times,
            working: false,
            task: true,
            agents: Vec::new(),
            // Well below the 80% warning threshold: compaction banner & dividers still render.
            context: 0.25,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        };
        let no_groups = std::collections::HashSet::new();
        let rows = super::build_chat(&inputs, &[(2, false)], &no_groups, true, None, false);
        assert_eq!(
            rows,
            [
                Row::User { item: 0, user: 0 },
                Row::Reply { item: 1 },
                Row::Compacted { index: 0, at: 2, expanded: false, grouped: None },
                Row::User { item: 2, user: 1 },
                Row::Reply { item: 3 },
                Row::Compacting,
            ]
        );
        // When all turns were summarized (`at == items.len()`), the divider sits at the end.
        let all_compacted = super::build_chat(&inputs, &[(4, true)], &no_groups, false, None, false);
        assert_eq!(all_compacted.last(), Some(&Row::Compacted { index: 0, at: 4, expanded: true, grouped: None }));
        // On a forked side thread, the live compacting banner stays after the fork divider.
        let forked = super::build_chat(&inputs, &[(0, false)], &no_groups, true, Some((2, 2)), false);
        assert_eq!(
            forked,
            [Row::ForkDivider { messages: 2, expanded: false }, Row::User { item: 2, user: 1 }, Row::Reply { item: 3 }, Row::Compacting,]
        );
    }

    #[test]
    fn consecutive_compactions_collapse_by_default_and_expand_with_ordinals() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let items = [
            Item::User { id: "u0".into(), text: "run long task".into(), attachments: Vec::new() },
            Item::Thinking { id: "t0".into(), text: "step 1".into() },
            Item::Thinking { id: "t1".into(), text: "step 2".into() },
            Item::Thinking { id: "t2".into(), text: "step 3".into() },
            Item::Notice { id: "n0".into(), level: dove_agents::NoticeLevel::Warning, text: "Switch Flock flows after this turn.".into() },
            Item::User { id: "u1".into(), text: "continue".into(), attachments: Vec::new() },
            Item::Assistant { id: "a1".into(), text: "done".into() },
        ];
        let times = [at(0), at(1), at(2), at(3), at(4), at(10), at(12)];
        let inputs = Inputs {
            items: &items,
            times: &times,
            working: false,
            task: true,
            agents: Vec::new(),
            context: 0.25,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        };
        // Three compactions inside one work log (items 1..4) land consecutively
        // before the notice; two more at the end form an independent second run.
        let compactions = [(2, false), (3, true), (4, false), (7, false), (7, false)];
        let no_groups = std::collections::HashSet::new();
        let collapsed = super::build_chat(&inputs, &compactions, &no_groups, true, None, false);
        assert_eq!(
            collapsed,
            [
                Row::User { item: 0, user: 0 },
                Row::Log { from: From::Shown, range: 1..4, live: false },
                Row::CompactedGroup { indices: vec![0, 1, 2], expanded: false },
                Row::Notice(4),
                Row::User { item: 5, user: 1 },
                Row::Reply { item: 6 },
                Row::CompactedGroup { indices: vec![3, 4], expanded: false },
                Row::Compacting,
            ]
        );

        // Expanding only the first run leaves the second run collapsed and
        // preserves each child compaction's expanded-notes state.
        let open_first = std::collections::HashSet::from([0usize]);
        let expanded = super::build_chat(&inputs, &compactions, &open_first, false, None, false);
        assert_eq!(
            expanded,
            [
                Row::User { item: 0, user: 0 },
                Row::Log { from: From::Shown, range: 1..4, live: false },
                Row::Compacted { index: 0, at: 2, expanded: false, grouped: Some(1) },
                Row::Compacted { index: 1, at: 3, expanded: true, grouped: Some(2) },
                Row::Compacted { index: 2, at: 4, expanded: false, grouped: Some(3) },
                Row::CompactedGroup { indices: vec![0, 1, 2], expanded: true },
                Row::Notice(4),
                Row::User { item: 5, user: 1 },
                Row::Reply { item: 6 },
                Row::CompactedGroup { indices: vec![3, 4], expanded: false },
            ]
        );
    }

    #[test]
    fn consecutive_compactions_split_across_fork_divider_group_independently() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs);
        let items = [
            Item::User { id: "u0".into(), text: "parent".into(), attachments: Vec::new() },
            Item::Assistant { id: "a0".into(), text: "parent reply".into() },
            Item::User { id: "u1".into(), text: "side".into(), attachments: Vec::new() },
            Item::Assistant { id: "a1".into(), text: "side reply".into() },
        ];
        let times = [at(0), at(1), at(10), at(12)];
        let inputs = Inputs {
            items: &items,
            times: &times,
            working: false,
            task: true,
            agents: Vec::new(),
            context: 0.2,
            rewound_from: None,
            brief: None,
            said: &[],
            now: at(20),
        };
        let compactions = [(1, false), (1, false), (2, false), (2, false)];
        let no_groups = std::collections::HashSet::new();
        let hidden = super::build_chat(&inputs, &compactions, &no_groups, false, Some((2, 2)), false);
        assert_eq!(
            hidden,
            [
                Row::ForkDivider { messages: 2, expanded: false },
                Row::CompactedGroup { indices: vec![2, 3], expanded: false },
                Row::User { item: 2, user: 1 },
                Row::Reply { item: 3 },
            ]
        );
        let shown = super::build_chat(&inputs, &compactions, &no_groups, false, Some((2, 2)), true);
        assert_eq!(
            shown,
            [
                Row::User { item: 0, user: 0 },
                Row::CompactedGroup { indices: vec![0, 1], expanded: false },
                Row::Reply { item: 1 },
                Row::ForkDivider { messages: 2, expanded: true },
                Row::CompactedGroup { indices: vec![2, 3], expanded: false },
                Row::User { item: 2, user: 1 },
                Row::Reply { item: 3 },
            ]
        );
    }

    #[test]
    fn compaction_and_group_labels_format_counts_and_fallbacks() {
        let entry =
            |before: u64, after: u64| crate::agents::Compaction { at: 0, turns: 1, before, after, kept_turns: 0, summary: String::new() };
        assert_eq!(super::compacted_label(226_000, 29_000, None), "Compacted · 226k → 29k");
        assert_eq!(super::compacted_label(226_000, 0, None), "Compacted · 226k tokens");
        assert_eq!(super::compacted_label(0, 0, None), "Compacted");
        assert_eq!(super::compacted_label(226_000, 29_000, Some(1)), "#1 · 226k → 29k");
        assert_eq!(super::compacted_label(226_000, 0, Some(2)), "#2 · 226k tokens");
        assert_eq!(super::compacted_label(0, 0, Some(3)), "Compaction #3");

        let compactions = [entry(226_000, 29_000), entry(225_000, 28_000), entry(0, 0)];
        assert_eq!(super::compacted_group_label(&compactions, &[0, 1], false), "Compacted 2× · 225k → 28k");
        assert_eq!(super::compacted_group_label(&compactions, &[0, 1], true), "Compacted 2×");
        assert_eq!(super::compacted_group_label(&compactions, &[0, 2], false), "Compacted 2× · 226k → 29k");
        assert_eq!(super::compacted_group_label(&compactions, &[2, 2], false), "Compacted 2×");
    }

    #[test]
    fn quote_target_opens_file_and_symbol_quotes_only() {
        use std::path::PathBuf;

        use crate::panes::agent::code_context::{Quote, Source};

        let file = Quote::of("src/layout.py", "a\nb\nc\nd\n", 1..3, false, "python").unwrap();
        assert_eq!(super::quote_target(&file), Some((PathBuf::from("src/layout.py"), 2, 3)));

        let mut symbol = file.clone();
        symbol.source = Source::Symbol("build_tree".into());
        assert_eq!(super::quote_target(&symbol), Some((PathBuf::from("src/layout.py"), 2, 3)));

        let output = Quote::text("cargo check", "ok", Source::Output);
        assert_eq!(super::quote_target(&output), None);

        let problems = Quote::text("2 problems", "err", Source::Problems);
        assert_eq!(super::quote_target(&problems), None);

        let declaration = Quote::text("declaration", "fn foo()", Source::Declaration);
        assert_eq!(super::quote_target(&declaration), None);
    }

    #[test]
    fn short_user_messages_do_not_collapse_but_long_ones_do() {
        assert_eq!(super::estimated_visual_lines(""), 0);
        assert_eq!(super::estimated_visual_lines("   \n  "), 0);
        assert!(!super::user_message_collapsible(""));
        assert!(!super::user_message_collapsible("fix the crash in settings"));
        assert!(!super::user_message_collapsible("a\nb\nc\nd\ne\nf"));

        // 7 lines exceeds the 6-line threshold.
        assert!(super::user_message_collapsible("a\nb\nc\nd\ne\nf\ng"));

        // A single long paragraph that wraps past 6 visual lines is also collapsible.
        let long_paragraph = "word ".repeat(50);
        assert!(super::user_message_collapsible(&long_paragraph));
    }

    #[test]
    fn markdown_links_and_inline_syntax_count_rendered_text_not_raw_urls() {
        // A short 1-line message with a very long URL (> 200 raw chars) renders
        // as 1 visual line and must not trigger a spurious Show more toggle.
        let long_url = format!("https://example.com/path/{}", "segment/".repeat(30));
        let short_with_link = format!("Check [the docs]({long_url}) please.");
        assert!(short_with_link.len() > 200);
        assert_eq!(super::estimated_visual_lines(&short_with_link), 1);
        assert!(!super::user_message_collapsible(&short_with_link));

        // Multiple long links across two lines (including parentheses in the URL
        // and nested markdown in the label) still estimate as 2 visual lines.
        let two_lines = format!(
            "Compare [**Rust (lang)**](https://en.wikipedia.org/wiki/Rust_(programming_language)?q={0})\nand [`chat.rs`]({long_url}).",
            "x".repeat(120),
        );
        assert!(two_lines.len() > 350);
        assert_eq!(super::estimated_visual_lines(&two_lines), 2);
        assert!(!super::user_message_collapsible(&two_lines));

        // Reference-style link + definition: the definition renders nothing.
        let ref_link = format!("See [the spec][s] for details.\n[s]: {long_url}");
        assert!(ref_link.len() > 200);
        assert_eq!(super::estimated_visual_lines(&ref_link), 1);
        assert!(!super::user_message_collapsible(&ref_link));

        // Heavy inline formatting markers don't inflate a 1-line message.
        let formatted = "**one** *two* ~~three~~ `four` **five**";
        assert_eq!(super::estimated_visual_lines(formatted), 1);

        // Intraword underscores and unmatched delimiters stay literal.
        assert_eq!(super::visible_markdown_inline_chars("my_long_snake_case_id", 0), 21);
        assert_eq!(super::visible_markdown_inline_chars("2 * 3 + 4", 0), 9);

        // A link inside inline code renders literally (so a long URL there DOES wrap).
        let literal_code_link = format!("`[the docs]({long_url})`");
        assert!(super::user_message_collapsible(&literal_code_link));

        // A genuinely long bare URL or long link label still collapses.
        assert!(super::user_message_collapsible(&long_url));
        let long_label = format!("[{}](https://x.co)", "word ".repeat(50));
        assert!(super::user_message_collapsible(&long_label));
    }

    #[test]
    fn user_message_collapse_state_respects_setting_and_per_message_toggle() {
        // Auto-collapse enabled (default): starts collapsed, opens and closes on demand.
        assert!(super::user_message_is_collapsed(true, None));
        assert!(!super::user_message_is_collapsed(true, Some(true)));
        assert!(super::user_message_is_collapsed(true, Some(false)));

        // Auto-collapse disabled: starts expanded, still allows manual collapse/expand.
        assert!(!super::user_message_is_collapsed(false, None));
        assert!(super::user_message_is_collapsed(false, Some(false)));
        assert!(!super::user_message_is_collapsed(false, Some(true)));
    }

    #[test]
    fn user_collapse_hint_shows_line_count_only_for_collapsed_multiline_messages() {
        let multiline = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10";
        assert_eq!(super::user_collapse_hint(multiline, true).as_deref(), Some("10 lines"));
        assert_eq!(super::user_collapse_hint(multiline, false), None);

        let single_paragraph = "word ".repeat(60);
        assert_eq!(super::user_collapse_hint(&single_paragraph, true), None);
    }

    #[test]
    fn collapse_long_messages_setting_defaults_to_enabled() {
        let setting = crate::settings::registry::find(crate::pages::settings::appearance::COLLAPSE_LONG_MESSAGES)
            .expect("appearance.collapse_long_messages setting registered");
        assert_eq!(setting.default.value(), serde_json::Value::Bool(true));
    }
}
