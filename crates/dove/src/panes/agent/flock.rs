//! The Flock card (`design/dove-flock-card-simple-dusk.png`): while agents
//! run, a row per running, waiting or failed agent (avatar, name, role, what
//! it is doing, a status chip and how long it has run; nested agents
//! indented under the one that started them), the finished ones collapsed
//! into one footer line beside the latest agent message. After the run it
//! folds to one line that "Show agents" opens. A click on a row watches that
//! agent. Once the lead is idle and agents still run, a pinned bar says so.
//! What changes slides: a new activity, chip or footer line rises in as
//! the old one leaves upwards, and rows open and close.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{BoardTask, Status, Subagent, TaskState, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    AgentPanel, Block, cards, clip, first_line, format_span, span_change,
    turns::{Shape, Turn},
};
use crate::{
    agents::{AgentSession, is_running},
    chrome::agent_stack::{ease_out_cubic, flock_logo},
    motion,
    theme::Tokens,
};

/// A row's height, as in the frame.
const ROW_H: f32 = 36.;
/// How far a nested agent's row sits in from its parent's.
const NEST_INDENT: f32 = 16.;
/// The name and role columns.
const NAME_W: f32 = 74.;
const ROLE_W: f32 = 54.;
const ELAPSED_W: f32 = 44.;
/// The board progress bar.
const BAR_W: f32 = 64.;
/// How long a row takes to open or close.
const ROW_EASE: Duration = Duration::from_millis(200);
/// How long a changed line (an activity, a chip, the footer's) takes to
/// slide out while the new one slides in.
const SWAP_EASE: Duration = Duration::from_millis(180);
/// How far a changing line slides.
const SWAP_SHIFT: f32 = 6.;
/// The status chip's column: as wide as the widest chip, so the activity
/// beside it doesn't move when the chip changes.
const CHIP_W: f32 = 76.;
/// The footer's height, its top border included.
const FOOTER_H: f32 = 33.;
/// One cycle of the background bar's pulse.
const PULSE: Duration = Duration::from_millis(1600);

/// The workers running now (starting, working or waiting on you), by their
/// index among the subagents; done and failed ones don't count.
pub(super) fn running_team(subagents: &[Subagent]) -> Vec<usize> {
    subagents
        .iter()
        .enumerate()
        .filter(|(_, agent)| is_running(&agent.status))
        .map(|(ix, _)| ix)
        .collect()
}

/// The header's team chip label: "2 working"; none when no worker runs.
pub(super) fn team_label(running: usize) -> Option<String> {
    (running > 0).then(|| format!("{running} working"))
}

/// Agents still at it.
pub(crate) fn running_workers(subagents: &[Subagent]) -> usize {
    subagents.iter().filter(|agent| is_running(&agent.status)).count()
}

/// A model's short id as the frames show it: `anthropic/claude-opus-5-5`
/// → `opus-5-5`.
pub fn short_model(model: &str) -> String {
    let id = model.rsplit('/').next().unwrap_or(model);
    id.strip_prefix("claude-").unwrap_or(id).to_string()
}

/// What an agent's latest tool call (its title) says it is doing, in
/// words: `$ cargo test` → "running cargo test", `edit: src/a.rs` →
/// "editing src/a.rs", `read: src` → "reading src", `grep: x` → "searching
/// x", Flock's own tools by what they mean (`yield` → "reporting back",
/// `wait_agents: Budget` → "waiting for Budget"); any other title as it is.
pub fn humanize_activity(activity: &str) -> String {
    let activity = activity.trim();
    if let Some(command) = activity.strip_prefix("$ ") {
        return format!("running {}", command.trim());
    }
    let (name, subject) = match activity.split_once(": ") {
        Some((name, subject)) => (name.trim(), Some(subject.trim().trim_start_matches('@'))),
        None => (activity, None),
    };
    let doing = |verb: &str| subject.map_or_else(|| verb.to_string(), |subject| format!("{verb} {subject}"));
    match name {
        "yield" => "reporting back".into(),
        "plan" => "planning".into(),
        "message" => doing("messaging"),
        "ask_agent" => doing("asking"),
        "wait_agents" | "inbox" => subject.map_or_else(|| "waiting".into(), |on| format!("waiting for {on}")),
        "task" => "starting agents".into(),
        "edit" | "multi_edit" | "apply_patch" => doing("editing"),
        "write" => doing("writing"),
        "read" | "ls" => doing("reading"),
        "search" | "files" | "grep" | "glob" | "find" | "web_search" => doing("searching"),
        "fetch" | "web_fetch" | "web" => doing("fetching"),
        _ => activity.to_string(),
    }
}

/// The colour of agent `ix` (by its index among the subagents): clay, blue,
/// teal, amber, coral, green, then round again.
pub(crate) fn agent_color(ix: usize, t: &Tokens) -> Hsla {
    let palette = [t.accent, t.link, t.syntax.type_, t.warning, t.syntax.keyword, t.status_done];
    palette[ix % palette.len()]
}

/// What a row's status chip says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chip {
    Working,
    /// Working, and the command it runs is a test run.
    Tests,
    /// Working, and waiting for other agents.
    Waiting,
    /// Needs you: a Review pill.
    Review,
    Failed,
    /// dove closed while it worked: it goes on when the session is resumed.
    Interrupted,
    Done,
}

/// One row of the card.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub name: Arc<str>,
    /// Index among the subagents, for its colour.
    pub ix: usize,
    pub role: SharedString,
    pub activity: SharedString,
    pub chip: Chip,
    /// Rows above it that started it, directly or not.
    pub depth: usize,
}

/// Whether a command title (`$ cargo test --test json`) runs tests.
fn runs_tests(activity: &str) -> bool {
    let Some(command) = activity.trim().strip_prefix("$ ") else {
        return false;
    };
    command.split_whitespace().any(|word| {
        matches!(word, "test" | "jest" | "vitest" | "pytest" | "ctest" | "nextest") || word.ends_with("/pytest")
    })
}

/// Whether a tool title says the agent waits for others.
fn waits(activity: &str) -> bool {
    let name = activity.trim().split(": ").next().unwrap_or_default();
    matches!(name, "wait_agents" | "inbox" | "ask_agent")
}

fn chip(agent: &Subagent) -> Chip {
    match &agent.status {
        Status::NeedsYou => Chip::Review,
        Status::Failed(_) => Chip::Failed,
        Status::Interrupted => Chip::Interrupted,
        Status::Done | Status::Idle | Status::Exited => Chip::Done,
        Status::Starting | Status::Working => {
            let activity = agent.activity.as_deref().map(first_line).unwrap_or_default();
            if runs_tests(activity) {
                Chip::Tests
            } else if waits(activity) {
                Chip::Waiting
            } else {
                Chip::Working
            }
        }
    }
}

/// Finished: done, idle or exited (failed and interrupted ones keep a row).
fn finished(status: &Status) -> bool {
    matches!(status, Status::Done | Status::Idle | Status::Exited)
}

/// The card's rows: every agent when `all`, else the ones running, waiting
/// or failed. Each sits under the nearest shown agent that started it
/// (`parent`), in the order they started.
pub(crate) fn rows(subagents: &[Subagent], all: bool) -> Vec<Row> {
    let shown = |agent: &Subagent| all || !finished(&agent.status);
    let parent_of = |agent: &Subagent| {
        agent
            .parent
            .as_deref()
            .and_then(|parent| subagents.iter().position(|other| other.name == parent && other.name != agent.name))
    };
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); subagents.len()];
    let mut roots = Vec::new();
    for (ix, agent) in subagents.iter().enumerate() {
        match parent_of(agent) {
            Some(parent) => children[parent].push(ix),
            None => roots.push(ix),
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // Depth-first, children in start order; `depth` counts shown ancestors.
    let mut stack: Vec<(usize, usize)> = roots.into_iter().rev().map(|ix| (ix, 0)).collect();
    while let Some((ix, depth)) = stack.pop() {
        if !seen.insert(ix) {
            continue;
        }
        let agent = &subagents[ix];
        let visible = shown(agent);
        if visible {
            let activity = match agent.activity.as_deref().map(first_line).filter(|activity| !activity.is_empty()) {
                Some(activity) => humanize_activity(activity),
                None => first_line(&agent.task).to_string(),
            };
            out.push(Row {
                name: agent.name.as_str().into(),
                ix,
                // The agent definition it runs (`worker`, `reviewer`), else
                // the model role it was started for.
                role: agent.agent.as_deref().or(agent.role.as_deref()).unwrap_or("worker").to_string().into(),
                activity: clip(&activity, 120),
                chip: chip(agent),
                depth,
            });
        }
        let child_depth = if visible { depth + 1 } else { depth };
        stack.extend(children[ix].iter().rev().map(|&child| (child, child_depth)));
    }
    // A parent cycle leaves agents unreached: they go last, at the top level.
    for (ix, agent) in subagents.iter().enumerate() {
        if !seen.contains(&ix) && shown(agent) {
            let mut row = rows(std::slice::from_ref(agent), all).remove(0);
            row.ix = ix;
            out.push(row);
        }
    }
    out
}

/// The names of the finished agents, in start order.
pub(super) fn done_names(subagents: &[Subagent]) -> Vec<&str> {
    subagents
        .iter()
        .filter(|agent| finished(&agent.status))
        .map(|agent| agent.name.as_str())
        .collect()
}

/// Done and all tasks of the board (dropped ones don't count).
pub(super) fn board_progress(board: &[BoardTask]) -> (usize, usize) {
    let total = board.iter().filter(|task| task.status != TaskState::Dropped).count();
    let done = board.iter().filter(|task| task.status == TaskState::Done).count();
    (done, total)
}

/// The turn the card belongs to: the latest while agents run (they work on
/// in the background across prompts), else the latest that started agents
/// (a `task` call), else the latest.
pub(super) fn flock_turn(turns: &[&Turn], shapes: &[Shape], running: bool) -> Option<usize> {
    let latest = turns.len().checked_sub(1);
    if running {
        return latest;
    }
    turns
        .iter()
        .rposition(|turn| {
            shapes
                .get(turn.range.clone())
                .is_some_and(|shapes| shapes.contains(&Shape::Tool(ToolKind::Task)))
        })
        .or(latest)
}

/// `48s`, `1m40s`, `1h05m`, as the rows show it.
pub(super) fn compact_span(duration: Duration) -> String {
    let secs = duration.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// How long until [`compact_span`] of a running `duration` reads
/// differently.
fn compact_change(duration: Duration) -> Duration {
    let unit = if duration < Duration::from_secs(3600) { 1 } else { 60 };
    super::until_change(duration, Duration::from_secs(unit))
}

/// How long an agent ran: from `start` to `end`, or to now while it runs.
fn span(start: Instant, end: Option<Instant>) -> Duration {
    end.unwrap_or_else(Instant::now).saturating_duration_since(start)
}

/// How long the run has taken: from the first agent's start to now while
/// any runs, else to the last one's end.
pub(crate) fn run_span(session: &AgentSession) -> Option<Duration> {
    let spans: Vec<(Instant, Option<Instant>)> = session
        .subagents()
        .iter()
        .filter_map(|agent| session.subagent_span(&agent.id))
        .collect();
    let start = spans.iter().map(|(start, _)| *start).min()?;
    let end = if spans.iter().any(|(_, end)| end.is_none()) {
        None
    } else {
        spans.iter().filter_map(|(_, end)| *end).max()
    };
    Some(span(start, end))
}

/// The first readable line of `text`: a worker's result arrives wrapped in
/// `<agent-report from=… agent=…>` and `<output>` tags, which are dropped. A result
/// that is JSON (an agent may hand in structured data) reads as its summary
/// field, else its first text value. Lines with nothing to read (`{`, a
/// code fence) are passed over; with none left: "done".
pub(crate) fn plain_line(text: &str) -> String {
    // Only a result wrapped in tags loses them: `Vec<u8>` in plain text stays.
    let plain = if text.trim_start().starts_with('<') {
        let mut in_tag = false;
        let mut plain = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '<' if !in_tag => in_tag = true,
                '>' if in_tag => in_tag = false,
                _ if !in_tag => plain.push(c),
                _ => {}
            }
        }
        plain
    } else {
        text.to_owned()
    };
    let readable = |line: &str| line.chars().any(char::is_alphanumeric);
    let line = json_summary(plain.trim())
        .or_else(|| plain.lines().map(str::trim).find(|line| readable(line) && !line.starts_with("```")).map(str::to_owned));
    match line {
        Some(line) => line.chars().take(120).collect(),
        None => "done".to_string(),
    }
}

/// What a JSON result says in one line: its `summary` (or `result`,
/// `status`, `message`, `verdict`), else the first text value in it.
fn json_summary(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text.trim_start_matches("```json").trim_matches('`').trim()).ok()?;
    fn first_text(value: &serde_json::Value) -> Option<&str> {
        match value {
            serde_json::Value::String(text) if !text.trim().is_empty() => Some(text),
            serde_json::Value::Array(items) => items.iter().find_map(first_text),
            serde_json::Value::Object(fields) => fields.values().find_map(first_text),
            _ => None,
        }
    }
    let named = ["summary", "result", "status", "message", "verdict"]
        .iter()
        .find_map(|key| value.get(key).and_then(serde_json::Value::as_str).filter(|text| !text.trim().is_empty()));
    named.or_else(|| first_text(&value)).map(|text| first_line(text).to_string())
}

/// A value drawn with motion when it changes: the one it replaced slides
/// up and fades out while the new one rises in (see [`swap_cell`]).
#[derive(Clone, Debug)]
struct Swap<T> {
    shown: T,
    /// The value it replaced, leaving until `at + ease`.
    leaving: Option<T>,
    at: Instant,
    /// Bumped on every change, so each one runs its own animation.
    generation: u64,
}

impl<T: Clone + PartialEq> Swap<T> {
    fn new(value: T, now: Instant) -> Self {
        Self { shown: value, leaving: None, at: now, generation: 0 }
    }

    /// Show `value`. A change while another is under way replaces the
    /// incoming value and lets that change finish: nothing stacks. With
    /// `ease` zero the value just changes.
    fn set(&mut self, value: T, now: Instant, ease: Duration) {
        if self.leaving(now, ease).is_none() {
            self.leaving = None;
        }
        if value == self.shown {
            return;
        }
        if self.leaving.is_none() && !ease.is_zero() {
            self.leaving = Some(std::mem::replace(&mut self.shown, value));
            self.at = now;
            self.generation += 1;
        } else {
            self.shown = value;
        }
    }

    /// The value leaving while a change is under way at `now`.
    fn leaving(&self, now: Instant, ease: Duration) -> Option<&T> {
        self.leaving.as_ref().filter(|_| now.saturating_duration_since(self.at) < ease)
    }
}

/// `slot` set to `value`, made when it doesn't exist yet (shown at once).
fn swap_to<T: Clone + PartialEq>(slot: &mut Option<Swap<T>>, value: T, now: Instant, ease: Duration) {
    match slot {
        Some(swap) => swap.set(value, now, ease),
        None => *slot = Some(Swap::new(value, now)),
    }
}

/// The footer's latest message: who wrote to whom, its readable line, and
/// how many messages there are.
type MessageLine = (SharedString, SharedString, usize);

/// What the card remembers between draws: which rows showed (so new ones
/// open and gone ones close), what their lines said (so a change slides),
/// and whether the finished card is open.
#[derive(Default)]
pub(super) struct FlockCard {
    /// The rows last drawn.
    shown: Vec<Row>,
    /// Drawn at least once: rows there from the start don't open.
    drawn: bool,
    /// When each row appeared.
    born: HashMap<Arc<str>, Instant>,
    /// Rows that left, where they were, and when.
    leaving: Vec<(usize, Row, Instant)>,
    /// Each drawn row's activity and chip, by name.
    texts: HashMap<Arc<str>, (Swap<SharedString>, Swap<Chip>)>,
    /// The footer's finished agents and latest message.
    done_line: Option<Swap<Vec<SharedString>>>,
    message: Option<Swap<Option<MessageLine>>>,
    /// Whether the footer showed last draw (`None` before the first draw)
    /// and when it appeared, while it opens.
    footer: Option<bool>,
    footer_born: Option<Instant>,
    /// "Show agents" on the finished card.
    expanded: bool,
}

impl FlockCard {
    /// Take the rows to draw now; the rows that left since, closing, are
    /// put back where they were. Returns each row and when it appeared or
    /// left (`true` for leaving).
    fn update(&mut self, rows: Vec<Row>, ease: Duration) -> Vec<(Row, Option<(Instant, bool)>)> {
        let now = Instant::now();
        if self.drawn {
            for (pos, old) in self.shown.iter().enumerate() {
                if !rows.iter().any(|row| row.name == old.name) && !ease.is_zero() {
                    self.leaving.push((pos, old.clone(), now));
                }
            }
            for row in &rows {
                if !self.shown.iter().any(|old| old.name == row.name) {
                    self.born.insert(row.name.clone(), now);
                    self.leaving.retain(|(_, gone, _)| gone.name != row.name);
                }
            }
        }
        self.drawn = true;
        self.born.retain(|_, at| at.elapsed() < ease);
        self.leaving.retain(|(_, _, at)| at.elapsed() < ease);
        self.shown = rows.clone();
        let mut out: Vec<(Row, Option<(Instant, bool)>)> = rows
            .into_iter()
            .map(|row| {
                let born = self.born.get(&row.name).map(|at| (*at, false));
                (row, born)
            })
            .collect();
        for (pos, row, at) in &self.leaving {
            out.insert((*pos).min(out.len()), (row.clone(), Some((*at, true))));
        }
        out
    }

    /// Slide each row's activity and chip, and the footer's lines, to what
    /// they say now; with `ease` zero they change at once.
    fn texts(
        &mut self,
        rows: &[(Row, Option<(Instant, bool)>)],
        done: &[SharedString],
        message: Option<MessageLine>,
        now: Instant,
        ease: Duration,
    ) {
        self.texts.retain(|name, _| rows.iter().any(|(row, _)| row.name == *name));
        for (row, _) in rows {
            match self.texts.get_mut(&row.name) {
                Some((activity, chip)) => {
                    activity.set(row.activity.clone(), now, ease);
                    chip.set(row.chip, now, ease);
                }
                None => {
                    self.texts
                        .insert(row.name.clone(), (Swap::new(row.activity.clone(), now), Swap::new(row.chip, now)));
                }
            }
        }
        swap_to(&mut self.done_line, done.to_vec(), now, ease);
        swap_to(&mut self.message, message, now, ease);
    }

    /// Whether the footer shows now; returns when it appeared while it
    /// opens (it doesn't open on the card's first draw).
    fn footer(&mut self, shown: bool, now: Instant, ease: Duration) -> Option<Instant> {
        if shown && self.footer == Some(false) && !ease.is_zero() {
            self.footer_born = Some(now);
        }
        self.footer = Some(shown);
        self.footer_born = self.footer_born.filter(|at| shown && now.saturating_duration_since(*at) < ease);
        self.footer_born
    }
}

impl AgentPanel {
    /// The Flock card: live while agents run, one line after the run.
    pub(super) fn render_flock(&mut self, t: &Tokens, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        if let Some(run) = crate::pr_flock::run::of(&session, cx) {
            return self.render_review(run, t, cx);
        }
        let ease = motion::duration(ROW_EASE, cx);
        let text_ease = motion::duration(SWAP_EASE, cx);
        let now = Instant::now();
        let (live, rows, spans, done, board, message, messages, elapsed, total) = {
            let session = session.read(cx);
            let subagents = session.subagents();
            // Agents dove's closing cut off are not finished: the card stays
            // open on them until they go on.
            let live = running_workers(subagents) > 0 || subagents.iter().any(|agent| agent.status == Status::Interrupted);
            let rows = rows(subagents, !live && self.flock.expanded);
            let spans: HashMap<Arc<str>, (Instant, Option<Instant>)> = subagents
                .iter()
                .filter_map(|agent| Some((Arc::from(agent.name.as_str()), session.subagent_span(&agent.id)?)))
                .collect();
            let done: Vec<SharedString> = done_names(subagents).into_iter().map(|name| name.to_string().into()).collect();
            let message = session.messages().last().map(|message| {
                (
                    SharedString::from(format!("{} \u{2192} {}", message.from, message.to)),
                    clip(&plain_line(&message.body), 80),
                    session.messages().len(),
                )
            });
            (
                live,
                rows,
                spans,
                done,
                board_progress(session.board()),
                message,
                session.messages().len(),
                run_span(session),
                subagents.len(),
            )
        };
        // The run's time runs on while an agent does.
        if let Some(run) = elapsed
            && spans.values().any(|(_, end)| end.is_none())
        {
            self.clock_drawn(span_change(run));
        }
        let rows = if live || self.flock.expanded {
            // A new run starts folded once it finishes.
            if live {
                self.flock.expanded = false;
            }
            let rows = self.flock.update(rows, ease);
            self.flock.texts(&rows, &done, message.clone(), now, text_ease);
            rows
        } else {
            // Folded: nothing to open or close; reopened rows don't rise in.
            self.flock = FlockCard::default();
            Vec::new()
        };
        let row_elements: Vec<AnyElement> = rows
            .iter()
            .map(|(row, motion)| {
                let elapsed = spans
                    .get(&row.name)
                    .map(|(start, end)| {
                        let took = span(*start, *end);
                        if end.is_none() {
                            self.clock_drawn(compact_change(took));
                        }
                        SharedString::from(compact_span(took))
                    })
                    .unwrap_or_default();
                let (activity, chip) = match self.flock.texts.get(&row.name) {
                    Some((activity, chip)) => (
                        swap_cell(div().flex_1().min_w_0().h_full(), "agent-flock-activity", activity, text_ease, |text| {
                            activity_text(text, t)
                        }),
                        swap_cell(div().flex_none().w(px(CHIP_W)).h_full(), "agent-flock-chip", chip, text_ease, |chip| {
                            chip_cell(*chip, t)
                        }),
                    ),
                    None => (
                        div().flex_1().min_w_0().h_full().child(activity_text(&row.activity, t)),
                        div().flex_none().w(px(CHIP_W)).h_full().child(chip_cell(row.chip, t)),
                    ),
                };
                let element = self.flock_row(row, activity, chip, elapsed, t, cx);
                open_close(element, format!("agent-flock-row-motion-{}", row.name), *motion, ease, ROW_H)
            })
            .collect();
        let title = div()
            .flex_none()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text)
            .child("Flock");
        let muted = |text: String| {
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(SharedString::from(text))
        };
        let (board_done, board_total) = board;

        if !live {
            let mut summary = vec![if total == 1 {
                "1 agent finished".to_string()
            } else {
                format!("{total} agents finished")
            }];
            summary.extend(elapsed.map(|elapsed| format_span(elapsed).to_string()));
            if board_total > 0 {
                summary.push(format!("{board_done} / {board_total} tasks"));
            }
            if messages > 0 {
                summary.push(plural(messages, "message", "messages"));
            }
            let expanded = self.flock.expanded;
            let (muted_c, hover) = (t.text_muted, t.text);
            let toggle = h_flex()
                .id("agent-flock-toggle")
                .flex_none()
                .gap(px(4.))
                .text_color(muted_c)
                .cursor_pointer()
                .hover(move |this| this.text_color(hover))
                .child(div().text_size(px(11.5)).child(if expanded { "Hide agents" } else { "Show agents" }))
                .child(Icon::new(if expanded { IconName::ChevronUp } else { IconName::ChevronDown }).size(px(11.)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.flock.expanded = !this.flock.expanded;
                    this.remeasure_where(|block| *block == Block::Flock, cx);
                    cx.notify();
                }));
            let header = h_flex()
                .w_full()
                .gap(px(8.))
                .px(px(14.))
                .py(px(9.))
                .when(expanded, |this| this.border_b_1().border_color(t.border))
                .child(flock_logo(px(16.), t))
                .child(title)
                .child(muted(summary.join(" · ")))
                .child(div().flex_1())
                .child(self.open_pr_link(t, cx))
                .child(toggle);
            return cards::card(t)
                .child(header)
                .when(expanded, |this| {
                    this.child(v_flex().w_full().py(px(4.)).children(row_elements))
                })
                .into_any_element();
        }

        let count = |chip: Chip| rows.iter().filter(|(row, motion)| row.chip == chip && !is_leaving(*motion)).count();
        let (failed, interrupted) = (count(Chip::Failed), count(Chip::Interrupted));
        let working = total - done.len() - failed - interrupted;
        let mut subtitle = Vec::new();
        if working > 0 || interrupted == 0 {
            subtitle.push(format!("{working} working"));
        }
        if interrupted > 0 {
            subtitle.push(format!("{interrupted} interrupted"));
        }
        if !done.is_empty() {
            subtitle.push(format!("{} done", done.len()));
        }
        if failed > 0 {
            subtitle.push(format!("{failed} failed"));
        }
        subtitle.extend(elapsed.map(|elapsed| format_span(elapsed).to_string()));
        let progress = (board_total > 0).then(|| {
            let fraction = board_done as f32 / board_total as f32;
            h_flex()
                .flex_none()
                .gap(px(6.))
                .child(
                    div()
                        .relative()
                        .w(px(BAR_W))
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(t.line_number.opacity(0.4))
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .h(px(4.))
                                .w(px(BAR_W * fraction))
                                .rounded(px(2.))
                                .bg(t.status_done),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("{board_done} / {board_total} tasks"))),
                )
        });
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(14.))
            .py(px(9.))
            .border_b_1()
            .border_color(t.border)
            .child(flock_logo(px(16.), t))
            .child(title)
            .child(muted(subtitle.join(" · ")))
            .child(div().flex_1())
            .children(progress)
            .child(div().flex_none().w(px(6.)))
            .child(self.watch_link("agent-flock-watch", t, cx));
        let has_footer = !done.is_empty() || message.is_some();
        let footer_born = self.flock.footer(has_footer, now, ease);
        let footer = match (&self.flock.done_line, &self.flock.message) {
            (Some(done_line), Some(message_line)) if has_footer => {
                let done_shown = !done_line.shown.is_empty() || done_line.leaving(now, text_ease).is_some();
                let footer = h_flex()
                    .w_full()
                    .h(px(FOOTER_H))
                    .flex_none()
                    .gap(px(8.))
                    .px(px(14.))
                    .border_t_1()
                    .border_color(t.border)
                    .when(done_shown, |this| {
                        this.child(swap_cell(div().min_w_0().h_full(), "agent-flock-done", done_line, text_ease, |names| {
                            done_text(names, t)
                        }))
                    })
                    .child(swap_cell(
                        div().flex_grow(1.).min_w_0().h_full(),
                        "agent-flock-message",
                        message_line,
                        text_ease,
                        |message| message_text(message.as_ref(), t),
                    ));
                Some(open_close(footer, "agent-flock-footer-motion".into(), footer_born.map(|at| (at, false)), ease, FOOTER_H))
            }
            _ => None,
        };
        cards::card(t)
            .child(header)
            .when(!row_elements.is_empty(), |this| {
                this.child(v_flex().w_full().py(px(4.)).children(row_elements))
            })
            .children(footer)
            .into_any_element()
    }

    /// One agent's row; a click watches it.
    fn flock_row(
        &self,
        row: &Row,
        activity: Div,
        chip: Div,
        elapsed: SharedString,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let name = row.name.clone();
        let hover = t.hover_bg;
        h_flex()
            .id(SharedString::from(format!("agent-flock-row-{}", row.name)))
            .w_full()
            .h(px(ROW_H))
            .flex_none()
            .gap(px(10.))
            .pl(px(14. + NEST_INDENT * row.depth as f32))
            .pr(px(14.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .when(row.chip == Chip::Done, |this| this.opacity(0.55))
            .child(flock_logo(px(22.), t))
            .child(
                div()
                    .flex_none()
                    .w(px(NAME_W))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(SharedString::from(row.name.to_string())),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(ROLE_W))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(row.role.clone()),
            )
            .child(activity)
            .child(chip)
            .child(
                div()
                    .flex_none()
                    .w(px(ELAPSED_W))
                    .text_right()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(elapsed),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open_watch_on(Some(name.clone()), window, cx)
            }))
    }

    /// "Open PR": the Open pull request sheet, its description written
    /// from this run (the run's ship step).
    fn open_pr_link(&self, t: &Tokens, cx: &Context<Self>) -> Stateful<Div> {
        let (muted, hover) = (t.text_muted, t.text);
        h_flex()
            .id("agent-flock-open-pr")
            .flex_none()
            .gap(px(4.))
            .mr(px(8.))
            .text_color(muted)
            .cursor_pointer()
            .hover(move |this| this.text_color(hover))
            .child(Icon::new(IconName::GitPullRequest).size(px(11.)))
            .child(div().text_size(px(11.5)).child("Open PR"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let Some(session) = this.session.as_ref() else { return };
                let facts = crate::pr_flock::describe::RunFacts::of(session.read(cx));
                let root = this.deps.project.read(cx).git_root().map_or_else(|| this.cwd.clone(), Into::into);
                crate::pr_flock::sheet::open(root, Some(facts), window, cx);
            }))
    }

    /// "Watch ›": opens the orchestration view of the run.
    pub(super) fn watch_link(&self, id: &'static str, t: &Tokens, cx: &Context<Self>) -> Stateful<Div> {
        let (muted, hover) = (t.text_muted, t.text);
        h_flex()
            .id(id)
            .flex_none()
            .gap(px(4.))
            .text_color(muted)
            .cursor_pointer()
            .hover(move |this| this.text_color(hover))
            .child(div().text_size(px(11.5)).child("Watch"))
            .child(Icon::new(IconName::ChevronRight).size(px(11.)))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_orchestration(window, cx)))
    }

    /// The orchestration view of this session's run (one already open is
    /// focused).
    fn open_orchestration(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_orchestration(session, window, cx));
        });
    }

    /// The bar pinned over the transcript while agents work and the lead
    /// is idle; a click watches the lead.
    pub(super) fn render_background(&self, t: &Tokens, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.as_ref()?.read(cx);
        if session.is_working() {
            return None;
        }
        let subagents = session.subagents();
        let working: Vec<(usize, &Subagent)> = subagents
            .iter()
            .enumerate()
            .filter(|(_, agent)| is_running(&agent.status))
            .collect();
        if working.is_empty() {
            return None;
        }
        let title = if working.len() == 1 {
            "1 agent working in the background".to_string()
        } else {
            format!("{} agents working in the background", working.len())
        };
        let detail = working
            .iter()
            .map(|(_, agent)| {
                let doing = match &agent.status {
                    Status::NeedsYou => "needs you".to_string(),
                    _ => agent
                        .activity
                        .as_deref()
                        .map(first_line)
                        .filter(|activity| !activity.is_empty())
                        .map_or_else(|| "working".to_string(), humanize_activity),
                };
                format!("{} {}", agent.name, clip(&doing, 36))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let pulse = motion::duration(PULSE, cx);
        let accent = t.accent;
        let dot = div().flex_none().size(px(8.)).rounded_full().bg(accent).shadow(vec![BoxShadow {
            color: accent.opacity(0.667),
            offset: point(px(0.), px(0.)),
            blur_radius: px(6.),
            spread_radius: px(0.),
            inset: false,
        }]);
        let dot = if pulse.is_zero() {
            dot.into_any_element()
        } else {
            dot.with_animation("agent-background-pulse", Animation::new(pulse).repeat(), |dot, t| {
                dot.opacity(0.55 + 0.45 * (0.5 + 0.5 * (t * std::f32::consts::TAU).cos()))
            })
            .into_any_element()
        };
        let ring = t.panel_bg;
        let (muted, hover) = (t.text_muted, t.text);
        Some(
            div()
                .flex_none()
                .px(px(24.))
                .pt(px(10.))
                .child(
                    h_flex()
                        .id("agent-background")
                        .w_full()
                        .gap(px(9.))
                        .px(px(12.))
                        .py(px(7.))
                        .rounded(px(10.))
                        .bg(accent.opacity(0.08))
                        .border_1()
                        .border_color(accent.opacity(0.25))
                        .cursor_pointer()
                        .child(dot)
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(SharedString::from(title)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child(SharedString::from(detail)),
                        )
                        .child(div().flex_1())
                        .child(h_flex().flex_none().children(working.iter().take(4).enumerate().map(
                            move |(n, (ix, _))| {
                                div()
                                    .size(px(14.))
                                    .when(n > 0, |this| this.ml(px(-4.)))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(ring)
                                    .bg(agent_color(*ix, t))
                            },
                        )))
                        .child(
                            h_flex()
                                .id("agent-background-watch")
                                .flex_none()
                                .gap(px(4.))
                                .text_color(muted)
                                .hover(move |this| this.text_color(hover))
                                .child(div().text_size(px(11.5)).child("Watch"))
                                .child(Icon::new(IconName::ChevronRight).size(px(11.))),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_watch(window, cx))),
                )
                .into_any_element(),
        )
    }
}

fn is_leaving(motion: Option<(Instant, bool)>) -> bool {
    motion.is_some_and(|(_, leaving)| leaving)
}

/// A row (or the footer, `height` tall) opening or closing over `ease`:
/// its height grows from nothing or shrinks to nothing, so what is under
/// it moves smoothly, and it fades. It sits at the bottom of the space it
/// has, so it rises in from below and leaves upwards.
fn open_close(
    element: impl IntoElement,
    id: String,
    motion: Option<(Instant, bool)>,
    ease: Duration,
    height: f32,
) -> AnyElement {
    let Some((at, leaving)) = motion else {
        return element.into_any_element();
    };
    if ease.is_zero() || at.elapsed() >= ease {
        return if leaving { div().into_any_element() } else { element.into_any_element() };
    }
    let id = SharedString::from(format!("{id}-{}", if leaving { "out" } else { "in" }));
    div()
        .w_full()
        .flex()
        .flex_col()
        .justify_end()
        .overflow_hidden()
        .child(element)
        // Timed from `at`, not from the first frame it's drawn in.
        .with_animation(id, Animation::new(ease), move |this, _| {
            let p = (at.elapsed().as_secs_f32() / ease.as_secs_f32()).min(1.);
            let eased = 1. - (1. - p) * (1. - p);
            let shown = if leaving { 1. - eased } else { eased };
            this.h(px(height * shown)).opacity(shown)
        })
        .into_any_element()
}

/// `cell` (sized by the caller) showing `swap`'s value, `build` drawing a
/// value. While it changes, the old value slides up and fades out and the
/// new one rises in from below, both clipped to the cell; at rest it is
/// just the value, with nothing animating.
fn swap_cell<T: Clone + PartialEq>(
    cell: Div,
    id: &str,
    swap: &Swap<T>,
    ease: Duration,
    build: impl Fn(&T) -> AnyElement,
) -> Div {
    let cell = cell.relative().overflow_hidden();
    let Some(leaving) = swap.leaving(Instant::now(), ease) else {
        return cell.child(build(&swap.shown));
    };
    let (at, generation) = (swap.at, swap.generation);
    // Timed from the change, so a value replaced mid-change goes on from
    // where the change is.
    let progress = move || ease_out_cubic((at.elapsed().as_secs_f32() / ease.as_secs_f32()).min(1.));
    cell.child(
        div()
            .relative()
            .h_full()
            .child(build(&swap.shown))
            .with_animation(
                ElementId::NamedInteger(format!("{id}-in").into(), generation),
                Animation::new(ease),
                move |this, _| {
                    let p = progress();
                    this.top(px(SWAP_SHIFT * (1. - p))).opacity(p)
                },
            ),
    )
    .child(
        div()
            .absolute()
            .left_0()
            .top_0()
            .size_full()
            .child(build(leaving))
            .with_animation(
                ElementId::NamedInteger(format!("{id}-out").into(), generation),
                Animation::new(ease),
                move |this, _| {
                    let p = progress();
                    this.top(px(-SWAP_SHIFT * p)).opacity(1. - p)
                },
            ),
    )
}

/// A row's activity, cut with an ellipsis to its column.
fn activity_text(text: &SharedString, t: &Tokens) -> AnyElement {
    h_flex()
        .h_full()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .child(text.clone()),
        )
        .into_any_element()
}

/// A row's status chip, at the right of its column.
fn chip_cell(chip: Chip, t: &Tokens) -> AnyElement {
    h_flex().h_full().justify_end().child(status_chip(chip, t)).into_any_element()
}

/// The footer's finished agents: "✓ 2 done Server, Web".
fn done_text(names: &[SharedString], t: &Tokens) -> AnyElement {
    if names.is_empty() {
        return div().into_any_element();
    }
    h_flex()
        .h_full()
        .gap(px(8.))
        .child(Icon::new(IconName::Check).size(px(12.)).text_color(t.status_done))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(SharedString::from(format!("{} done", names.len()))),
        )
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .child(SharedString::from(names.join(", "))),
        )
        .into_any_element()
}

/// The footer's latest message, at its right: "Server → Flock  Routes
/// done · 2 messages".
fn message_text(message: Option<&MessageLine>, t: &Tokens) -> AnyElement {
    let Some((route, body, count)) = message else {
        return div().into_any_element();
    };
    h_flex()
        .h_full()
        .justify_end()
        .gap(px(8.))
        .child(Icon::new(IconName::MessageSquare).size(px(12.)).text_color(t.line_number))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_secondary)
                .child(route.clone()),
        )
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(body.clone()),
        )
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .text_color(t.line_number)
                .child(SharedString::from(format!("· {}", plural(*count, "message", "messages")))),
        )
        .into_any_element()
}

/// The chip of a row's status: working (clay), tests (amber), waiting
/// (blue), a Review pill when it needs you, failed (red), interrupted
/// (amber: it waits for Resume), done (green).
fn status_chip(chip: Chip, t: &Tokens) -> Div {
    let (label, color, dot) = match chip {
        Chip::Working => ("working", t.accent, true),
        Chip::Tests => ("tests", t.warning, true),
        Chip::Waiting => ("waiting", t.link, true),
        Chip::Review => ("Review", t.warning, false),
        Chip::Failed => ("failed", t.danger, true),
        Chip::Interrupted => ("interrupted", t.warning, true),
        Chip::Done => ("done", t.status_done, true),
    };
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(8.))
        .py(px(1.))
        .rounded(px(20.))
        .bg(color.opacity(0.133))
        .when(dot, |this| this.child(div().flex_none().size(px(6.)).rounded_full().bg(color)))
        .when(!dot, |this| this.border_1().border_color(color.opacity(0.4)))
        .child(
            div()
                .whitespace_nowrap()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(label),
        )
}

/// `1 message`, `13 messages`.
fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {many}") }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn agent(name: &str, status: Status) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.into(),
            task: format!("{name}'s task"),
            status,
            usage: Default::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: None,
            node: None,
        }
    }

    fn names(rows: &[Row]) -> Vec<(&str, usize)> {
        rows.iter().map(|row| (&*row.name, row.depth)).collect()
    }

    #[test]
    fn the_team_chip_counts_only_running_workers() {
        let agents = [
            agent("Worker", Status::Working),
            agent("Reviewer", Status::Done),
            agent("Asker", Status::NeedsYou),
            agent("Broken", Status::Failed("x".into())),
        ];
        assert_eq!(running_team(&agents), vec![0, 2]);
        assert_eq!(team_label(running_team(&agents).len()).as_deref(), Some("2 working"));
        let finished = [agent("Worker", Status::Done), agent("Reviewer", Status::Done)];
        assert!(running_team(&finished).is_empty());
        assert_eq!(team_label(0), None, "hidden when nothing runs");
    }

    #[test]
    fn rows_keep_running_and_failed_agents_and_done_ones_collapse() {
        let agents = [
            agent("Worker", Status::Done),
            agent("Csv", Status::Working),
            agent("Reviewer", Status::Done),
            agent("Json", Status::NeedsYou),
            agent("Broken", Status::Failed("x".into())),
            agent("Starter", Status::Starting),
        ];
        let live = rows(&agents, false);
        assert_eq!(names(&live), [("Csv", 0), ("Json", 0), ("Broken", 0), ("Starter", 0)]);
        assert_eq!(live[1].chip, Chip::Review);
        assert_eq!(live[2].chip, Chip::Failed);
        assert_eq!(live[0].ix, 1, "its colour follows its place among the agents");
        assert_eq!(done_names(&agents), ["Worker", "Reviewer"]);
        // Shown after the run: everyone, in start order.
        assert_eq!(rows(&agents, true).len(), 6);
        assert_eq!(rows(&agents, true)[0].chip, Chip::Done);
    }

    #[test]
    fn an_interrupted_agent_keeps_its_row_and_says_so() {
        let agents = [agent("Cut", Status::Interrupted), agent("Docs", Status::Done)];
        // Not finished: it stays among the live rows, with its own chip.
        let live = rows(&agents, false);
        assert_eq!(names(&live), [("Cut", 0)]);
        assert_eq!(live[0].chip, Chip::Interrupted);
        assert_eq!(chip(&agents[0]), Chip::Interrupted);
        assert_eq!(done_names(&agents), ["Docs"]);
        assert!(running_team(&agents).is_empty(), "it is not at work");
    }

    #[test]
    fn nested_agents_sit_under_the_agent_that_started_them() {
        let mut agents = vec![
            agent("Lead2", Status::Working),
            agent("Docs", Status::Working),
            agent("Child", Status::Working),
            agent("Grandchild", Status::Working),
            agent("Orphan", Status::Working),
        ];
        agents[2].parent = Some("Lead2".into());
        agents[3].parent = Some("Child".into());
        agents[4].parent = Some("Gone".into());
        assert_eq!(
            names(&rows(&agents, false)),
            [("Lead2", 0), ("Child", 1), ("Grandchild", 2), ("Docs", 0), ("Orphan", 0)]
        );
        // A finished parent's running child moves up to its place.
        agents[2].status = Status::Done;
        assert_eq!(
            names(&rows(&agents, false)),
            [("Lead2", 0), ("Grandchild", 1), ("Docs", 0), ("Orphan", 0)]
        );
        // A parent cycle still shows everyone once.
        agents[0].parent = Some("Grandchild".into());
        let all = rows(&agents, true);
        assert_eq!(all.len(), 5);
        let mut seen: Vec<&str> = all.iter().map(|row| &*row.name).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn chips_read_the_activity() {
        let mut csv = agent("Csv", Status::Working);
        csv.activity = Some("edit: src/csv.rs".into());
        assert_eq!(chip(&csv), Chip::Working);
        csv.activity = Some("$ cargo test --test json".into());
        assert_eq!(chip(&csv), Chip::Tests);
        csv.activity = Some("wait_agents: Budget".into());
        assert_eq!(chip(&csv), Chip::Waiting);
        let row = &rows(std::slice::from_ref(&csv), false)[0];
        assert_eq!(row.activity.as_ref(), "waiting for Budget");
        assert_eq!(row.role.as_ref(), "worker");
        csv.activity = None;
        assert_eq!(rows(std::slice::from_ref(&csv), false)[0].activity.as_ref(), "Csv's task");
    }

    #[test]
    fn activities_and_models_read_as_the_frame_does() {
        assert_eq!(humanize_activity("yield"), "reporting back");
        assert_eq!(humanize_activity("plan"), "planning");
        assert_eq!(humanize_activity("message: @Reviewer"), "messaging Reviewer");
        assert_eq!(humanize_activity("ask_agent"), "asking");
        assert_eq!(humanize_activity("wait_agents"), "waiting");
        assert_eq!(humanize_activity("task"), "starting agents");
        assert_eq!(humanize_activity("read: src"), "reading src");
        assert_eq!(humanize_activity("edit: src/csv.rs"), "editing src/csv.rs");
        assert_eq!(humanize_activity("write: tests/cli.rs"), "writing tests/cli.rs");
        assert_eq!(humanize_activity("grep: over_budget"), "searching over_budget");
        assert_eq!(humanize_activity("$ cargo test --test json"), "running cargo test --test json");
        assert_eq!(humanize_activity("Reading the docs"), "Reading the docs");
        assert_eq!(short_model("anthropic/claude-opus-5-5"), "opus-5-5");
        assert_eq!(short_model("claude-opus-5-5"), "opus-5-5");
        assert_eq!(short_model("openai/gpt-5"), "gpt-5");
    }

    #[test]
    fn spans_and_the_board_read_like_the_frame() {
        assert_eq!(compact_span(Duration::from_secs(48)), "48s");
        assert_eq!(compact_span(Duration::from_secs(100)), "1m40s");
        assert_eq!(compact_span(Duration::from_secs(3900)), "1h05m");
        let task = |id: &str, status| BoardTask {
            id: id.into(),
            title: id.into(),
            detail: None,
            status,
            claimed_by: None,
            note: None,
        };
        let board = [
            task("T-1", TaskState::Done),
            task("T-2", TaskState::Claimed),
            task("T-3", TaskState::Dropped),
            task("T-4", TaskState::Open),
        ];
        assert_eq!(board_progress(&board), (1, 3));
    }

    #[test]
    fn the_card_sits_in_the_turn_that_started_agents() {
        let shapes = [
            Shape::User,
            Shape::Tool(ToolKind::Task),
            Shape::Assistant,
            Shape::User,
            Shape::Assistant,
        ];
        let all = super::super::turns::turns(&shapes);
        let refs: Vec<&Turn> = all.iter().collect();
        assert_eq!(flock_turn(&refs, &shapes, false), Some(0));
        assert_eq!(flock_turn(&refs, &shapes, true), Some(1), "agents still at it follow the latest turn");
        let plain = [Shape::User, Shape::Assistant];
        let all = super::super::turns::turns(&plain);
        let refs: Vec<&Turn> = all.iter().collect();
        assert_eq!(flock_turn(&refs, &plain, false), Some(0), "else the latest");
        assert_eq!(flock_turn(&[], &[], false), None);
    }

    #[test]
    fn rows_that_come_and_go_open_and_close() {
        let row = |name: &str| Row {
            name: name.into(),
            ix: 0,
            role: "worker".into(),
            activity: "".into(),
            chip: Chip::Working,
            depth: 0,
        };
        let ease = Duration::from_secs(60);
        let mut card = FlockCard::default();
        let first = card.update(vec![row("A"), row("B")], ease);
        assert!(first.iter().all(|(_, motion)| motion.is_none()), "there from the start");
        let next = card.update(vec![row("B"), row("C")], ease);
        let seen: Vec<(&str, Option<bool>)> =
            next.iter().map(|(row, motion)| (&*row.name, motion.map(|(_, leaving)| leaving))).collect();
        assert_eq!(seen, [("A", Some(true)), ("B", None), ("C", Some(false))]);
        // Without motion nothing lingers.
        let mut still = FlockCard::default();
        still.update(vec![row("A")], Duration::ZERO);
        assert_eq!(still.update(vec![], Duration::ZERO).len(), 0);
    }

    #[test]
    fn a_result_reads_as_its_first_readable_line() {
        let wrapped = |output: &str| format!("<agent-report from=\"Server\" agent=\"worker\">\n<output>\n{output}\n</output>\n</agent-report>");
        // A JSON result reads as its summary, else its first text value.
        assert_eq!(plain_line(&wrapped("{\n  \"summary\": \"Server routes done\",\n  \"files\": [\"a.rs\"]\n}")), "Server routes done");
        assert_eq!(plain_line(&wrapped("{\n  \"files\": [\"src/api.rs\"],\n  \"ok\": true\n}")), "src/api.rs");
        assert_eq!(plain_line(&wrapped("```json\n{\"status\": \"blocked on the schema\"}\n```")), "blocked on the schema");
        // Lines with nothing to read are passed over; prose stays as it is.
        assert_eq!(plain_line(&wrapped("```\n\nAdded the icons to web/src/icons.rs.")), "Added the icons to web/src/icons.rs.");
        assert_eq!(plain_line("writing Vec<u8> buffers"), "writing Vec<u8> buffers");
        assert_eq!(plain_line(&wrapped("{}")), "done");
        // The footer's line as a worker's result posts it: the tag with
        // its attributes on one line, the output on the next.
        let posted = "<agent-report from=\"Server\" agent=\"worker\" model=\"anthropic/claude-opus-5-5\" status=\"done\" took=\"9m 00s\">\n\
                      <output>\nServer: the routes answer under /api.\nDetails follow.\n</output>\n</agent-report>";
        assert_eq!(plain_line(posted), "Server: the routes answer under /api.");
        // A plain message stays as it is.
        assert_eq!(plain_line("Can you check the schema?\nThanks"), "Can you check the schema?");
    }

    #[test]
    fn a_changed_line_slides_once_and_a_change_under_way_takes_the_new_text() {
        let ease = Duration::from_millis(180);
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut swap = Swap::new("reading src", start);
        assert_eq!(swap.leaving(start, ease), None, "nothing slides at first");
        swap.set("reading src", at(10), ease);
        assert_eq!((swap.leaving(at(10), ease), swap.generation), (None, 0), "the same text doesn't slide");
        swap.set("editing a.rs", at(20), ease);
        assert_eq!((swap.shown, swap.leaving(at(20), ease), swap.generation), ("editing a.rs", Some(&"reading src"), 1));
        // Mid-change: the incoming text is replaced, the change goes on.
        swap.set("running cargo test", at(100), ease);
        assert_eq!((swap.shown, swap.leaving(at(100), ease), swap.generation), ("running cargo test", Some(&"reading src"), 1));
        assert_eq!(swap.at, at(20));
        // Over: at rest, then the next change slides from what shows.
        assert_eq!(swap.leaving(at(200), ease), None);
        swap.set("reporting back", at(300), ease);
        assert_eq!((swap.leaving(at(300), ease), swap.generation), (Some(&"running cargo test"), 2));
        // Without motion it just changes.
        let mut still = Swap::new("a", start);
        still.set("b", at(1), Duration::ZERO);
        assert_eq!((still.shown, still.leaving(at(1), Duration::ZERO), still.generation), ("b", None, 0));
    }

    #[test]
    fn the_footer_opens_when_it_first_appears_after_the_first_draw() {
        let ease = Duration::from_millis(200);
        let start = Instant::now();
        let mut card = FlockCard::default();
        assert_eq!(card.footer(true, start, ease), None, "there from the start");
        let mut card = FlockCard::default();
        assert_eq!(card.footer(false, start, ease), None);
        let opened = start + Duration::from_millis(50);
        assert_eq!(card.footer(true, opened, ease), Some(opened));
        assert_eq!(card.footer(true, opened + Duration::from_millis(100), ease), Some(opened));
        assert_eq!(card.footer(true, opened + ease, ease), None, "open");
        let mut still = FlockCard::default();
        still.footer(false, start, Duration::ZERO);
        assert_eq!(still.footer(true, opened, Duration::ZERO), None);
    }
}
