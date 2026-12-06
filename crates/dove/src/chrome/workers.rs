//! A lead's workers as the agents popover, the agents manager and the
//! dock's agent chip show them (design/dove-running-agents-ivory.png, frame
//! 16919): running first, then waiting, then done, each one under the agent
//! that started it, with what it is doing in words and the status chip the
//! frame gives it. Plain data in and out, so the order is tested without a
//! window.

use std::collections::HashMap;

use dove_agents::{MessageKind, Status, Subagent};
use gpui_kit::Hsla;

use crate::{agents::FlockMessage, panes::agent::flock::humanize_activity, theme::Tokens};

/// Longest line a row shows; the row truncates it to its width anyway.
const LINE_MAX: usize = 120;

/// Where a worker is, in the order rows are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    /// Starting or at work.
    Running,
    /// Blocked: on you (an approval, or a Resume after dove's closing cut
    /// it off) or on other agents (`wait_agents`, `inbox`, `ask_agent`).
    Waiting,
    /// Finished, failed or stopped.
    Done,
}

/// The status chip a worker row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerChip {
    Starting,
    Working,
    Editing,
    Running,
    Reading,
    /// Running a test command.
    Tests,
    /// Waiting on other agents.
    Waiting,
    /// Waiting on you: the row shows the Review pill instead.
    Review,
    Done,
    Failed,
    Stopped,
    /// dove closed while it worked: it goes on when its lead is resumed.
    Interrupted,
}

impl WorkerChip {
    /// The pill's word, lower case as the frame draws pills.
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Editing => "editing",
            Self::Running => "running",
            Self::Reading => "reading",
            Self::Tests => "tests",
            Self::Waiting => "waiting",
            Self::Review => "Review",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
        }
    }

    /// The frame's colours: clay while at work, amber for tests and for
    /// you, green when done, red when failed, muted while waiting.
    pub fn color(self, t: &Tokens) -> Hsla {
        match self {
            Self::Starting | Self::Working | Self::Editing | Self::Running | Self::Reading => t.accent,
            Self::Tests | Self::Review | Self::Interrupted => t.warning,
            Self::Done => t.status_done,
            Self::Failed => t.danger,
            Self::Waiting | Self::Stopped => t.text_muted,
        }
    }
}

/// One worker row, in display order.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerRow {
    /// Its index in the session's subagents.
    pub ix: usize,
    /// 1 for the lead's own workers, 2 for theirs, and so on.
    pub depth: usize,
    pub phase: Phase,
    pub chip: WorkerChip,
    /// What it is doing, in words (or its result, or why it failed).
    pub line: String,
}

/// A lead's workers, ready to list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workers {
    pub rows: Vec<WorkerRow>,
    /// Workers still running (starting, working or waiting).
    pub running: usize,
    /// Finished workers folded into the "N finished" line.
    pub finished: usize,
}

/// The rows for `subagents`: each worker under its `parent` (by name;
/// unknown parents hang off the lead), siblings running first, then
/// waiting, then done, in the order they started. With `collapse_done`
/// (the lead is idle and the user hasn't unfolded them), finished workers
/// with nothing running under them leave the list and are counted in
/// [`Workers::finished`]. `messages` gives finished workers their result.
pub fn workers(subagents: &[Subagent], messages: &[FlockMessage], collapse_done: bool) -> Workers {
    let count = subagents.len();
    let states: Vec<(Phase, WorkerChip)> = subagents.iter().map(state).collect();
    let mut by_name: HashMap<&str, usize> = HashMap::with_capacity(count);
    for (ix, agent) in subagents.iter().enumerate() {
        by_name.entry(agent.name.as_str()).or_insert(ix);
    }
    // `None` is the lead.
    let parent_of = |ix: usize| {
        subagents[ix]
            .parent
            .as_deref()
            .and_then(|parent| by_name.get(parent).copied())
            .filter(|parent| *parent != ix)
    };
    let mut roots: Vec<usize> = Vec::new();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); count];
    for ix in 0..count {
        match parent_of(ix) {
            Some(parent) => children[parent].push(ix),
            None => roots.push(ix),
        }
    }
    let by_phase = |list: &mut Vec<usize>| list.sort_by_key(|ix| (states[*ix].0, *ix));
    by_phase(&mut roots);
    children.iter_mut().for_each(by_phase);

    // Depth-first from the lead; workers in a parent cycle (never reached)
    // follow as the lead's own.
    let mut order: Vec<(usize, usize)> = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    fn visit(ix: usize, depth: usize, children: &[Vec<usize>], seen: &mut [bool], order: &mut Vec<(usize, usize)>) {
        if seen[ix] {
            return;
        }
        seen[ix] = true;
        order.push((ix, depth));
        for &child in &children[ix] {
            visit(child, depth + 1, children, seen, order);
        }
    }
    for &root in &roots {
        visit(root, 1, &children, &mut seen, &mut order);
    }
    let mut orphans: Vec<usize> = (0..count).filter(|ix| !seen[*ix]).collect();
    by_phase(&mut orphans);
    for ix in orphans {
        visit(ix, 1, &children, &mut seen, &mut order);
    }

    // A finished worker folds only with everything under it finished.
    let mut settled = vec![true; count];
    for &(ix, _) in order.iter().rev() {
        settled[ix] = states[ix].0 == Phase::Done && children[ix].iter().all(|child| settled[*child]);
    }

    let mut list = Workers {
        running: subagents.iter().filter(|agent| is_running(&agent.status)).count(),
        ..Workers::default()
    };
    for (ix, depth) in order {
        if collapse_done && settled[ix] {
            list.finished += 1;
            continue;
        }
        let (phase, chip) = states[ix];
        list.rows.push(WorkerRow {
            ix,
            depth,
            phase,
            chip,
            line: line(&subagents[ix], chip, messages),
        });
    }
    list
}

/// Starting, working or waiting (on you or on others).
pub fn is_running(status: &Status) -> bool {
    matches!(status, Status::Starting | Status::Working | Status::NeedsYou)
}

/// The dock chip's dots: one per running worker, `true` for one at work
/// and `false` for one waiting, the working ones first.
pub fn dots(subagents: &[Subagent]) -> Vec<bool> {
    let mut dots: Vec<bool> = subagents
        .iter()
        .filter(|agent| is_running(&agent.status))
        .map(|agent| state(agent).0 == Phase::Running)
        .collect();
    dots.sort_by_key(|working| !working);
    dots
}

/// The lead row's line while workers run: "orchestrating 4 workers".
pub fn orchestrating(running: usize) -> Option<String> {
    match running {
        0 => None,
        1 => Some("orchestrating 1 worker".into()),
        count => Some(format!("orchestrating {count} workers")),
    }
}

/// A worker's phase and chip, from its status and latest tool call.
fn state(agent: &Subagent) -> (Phase, WorkerChip) {
    match &agent.status {
        Status::Starting => (Phase::Running, WorkerChip::Starting),
        Status::NeedsYou => (Phase::Waiting, WorkerChip::Review),
        Status::Done => (Phase::Done, WorkerChip::Done),
        // Not finished: it stays listed until it goes on.
        Status::Interrupted => (Phase::Waiting, WorkerChip::Interrupted),
        Status::Failed(_) => (Phase::Done, WorkerChip::Failed),
        Status::Idle | Status::Exited => (Phase::Done, WorkerChip::Stopped),
        Status::Working => match agent.activity.as_deref().map(Call::parse) {
            None => (Phase::Running, WorkerChip::Working),
            Some(Call::Shell(command)) if is_test_command(command) => (Phase::Running, WorkerChip::Tests),
            Some(Call::Shell(_)) => (Phase::Running, WorkerChip::Running),
            Some(Call::Tool(name, _)) => match name {
                "wait_agents" | "inbox" | "ask_agent" => (Phase::Waiting, WorkerChip::Waiting),
                "edit" | "write" | "ast_edit" | "notebook" | "delete" | "move" | "rename" => {
                    (Phase::Running, WorkerChip::Editing)
                }
                "read" | "search" | "files" | "grep" | "glob" | "find" | "ast_grep" | "lsp" | "fetch" | "web_search" | "web" => {
                    (Phase::Running, WorkerChip::Reading)
                }
                _ => (Phase::Running, WorkerChip::Working),
            },
            Some(Call::Intent) => (Phase::Running, WorkerChip::Working),
        },
    }
}

/// A tool call's title, as `dove_agent_model::tools::tool_title` builds it.
enum Call<'a> {
    /// `$ cargo test`.
    Shell(&'a str),
    /// `edit: src/a.rs`, `yield`.
    Tool(&'a str, Option<&'a str>),
    /// Free text (the model's stated intent): no tool to tell by.
    Intent,
}

impl<'a> Call<'a> {
    fn parse(title: &'a str) -> Self {
        let title = title.trim();
        if let Some(command) = title.strip_prefix("$ ") {
            return Self::Shell(command.trim());
        }
        let (name, subject) = match title.split_once(": ") {
            Some((name, subject)) => (name.trim(), Some(subject.trim())),
            None => (title, None),
        };
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            Self::Tool(name, subject)
        } else {
            Self::Intent
        }
    }
}

/// `cargo test`, `ctest`, `pytest -x`, `npm run test:unit`, ...
fn is_test_command(command: &str) -> bool {
    command
        .split(|c: char| c.is_whitespace() || matches!(c, '&' | ';' | '|'))
        .map(|word| {
            let word = word.rsplit(['/', '\\']).next().unwrap_or(word);
            word.strip_suffix(".exe").unwrap_or(word)
        })
        .any(|word| {
            matches!(
                word,
                "test" | "tests" | "ctest" | "pytest" | "jest" | "vitest" | "nextest" | "rspec" | "phpunit" | "unittest" | "mocha"
            ) || word.starts_with("test:")
        })
}

/// The row's second line.
fn line(agent: &Subagent, chip: WorkerChip, messages: &[FlockMessage]) -> String {
    match &agent.status {
        Status::Failed(reason) => return clip(first_line(reason)),
        Status::Done => {
            let result = messages
                .iter()
                .rev()
                .find(|message| message.kind == MessageKind::Result && *message.from == *agent.name)
                .map(|message| first_line(&message.body))
                .filter(|line| !line.is_empty());
            return result.map_or_else(|| "done".into(), clip);
        }
        Status::Idle | Status::Exited => return "stopped".into(),
        Status::Interrupted => return "interrupted · resumes with its lead".into(),
        Status::Starting => return "starting…".into(),
        Status::NeedsYou | Status::Working => {}
    }
    let Some(activity) = agent.activity.as_deref() else {
        return if chip == WorkerChip::Review { "waiting for you".into() } else { "working".into() };
    };
    if chip == WorkerChip::Review {
        // The call it asks about is its latest one.
        return match Call::parse(activity) {
            Call::Shell(command) => clip(&format!("wants to run {command}")),
            Call::Tool(name, Some(subject)) => clip(&format!("wants to {name} {subject}")),
            Call::Tool(..) | Call::Intent => "waiting for you".into(),
        };
    }
    clip(&humanize_activity(activity))
}

/// The first non-empty line of `text`, trimmed.
fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default()
}

/// At most [`LINE_MAX`] characters.
fn clip(text: &str) -> String {
    match text.char_indices().nth(LINE_MAX) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dove_agents::Usage;

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn agent(name: &str, status: Status, activity: Option<&str>, parent: Option<&str>) -> Subagent {
        Subagent {
            id: Arc::from(format!("id-{name}")),
            name: name.into(),
            task: format!("{name}'s task"),
            status,
            usage: Usage::default(),
            role: Some(Arc::from("task")),
            agent: Some(Arc::from("worker")),
            model: None,
            activity: activity.map(str::to_owned),
            parent: parent.map(Arc::from),
            node: None,
        }
    }

    fn result(from: &str, body: &str) -> FlockMessage {
        FlockMessage {
            id: Arc::from(format!("m-{from}")),
            from: Arc::from(from),
            to: Arc::from("Lead"),
            body: body.into(),
            kind: MessageKind::Result,
            reply_to: None,
        }
    }

    fn names<'a>(list: &Workers, agents: &'a [Subagent]) -> Vec<(&'a str, usize)> {
        list.rows.iter().map(|row| (agents[row.ix].name.as_str(), row.depth)).collect()
    }

    #[test]
    fn running_then_waiting_then_done_with_children_under_parents() {
        let agents = vec![
            agent("Docs", Status::Done, None, None),
            agent("Reviewer", Status::Working, Some("wait_agents"), None),
            agent("Worker", Status::Working, Some("edit: render/queue.cpp"), None),
            agent("Csv", Status::Working, Some("$ cargo test -p csv"), Some("Worker")),
            agent("Json", Status::Done, None, Some("Worker")),
            agent("Cli", Status::NeedsYou, Some("$ cmake --build build"), None),
            agent("CliTests", Status::Starting, None, Some("Cli")),
        ];
        let list = workers(&agents, &[], false);
        assert_eq!(
            names(&list, &agents),
            vec![
                ("Worker", 1),
                ("Csv", 2),
                ("Json", 2),
                ("Reviewer", 1),
                ("Cli", 1),
                ("CliTests", 2),
                ("Docs", 1),
            ]
        );
        assert_eq!(list.running, 5);
        assert_eq!(list.finished, 0);
    }

    #[test]
    fn chips_and_lines_say_what_each_does() {
        let agents = vec![
            agent("Worker", Status::Working, Some("edit: render/queue.cpp"), None),
            agent("Csv", Status::Working, Some("$ ctest --output-on-failure"), None),
            agent("Build", Status::Working, Some("$ cmake --build build"), None),
            agent("Cli", Status::NeedsYou, Some("$ cmake --build build"), None),
            agent("Reviewer", Status::Working, Some("wait_agents"), None),
            agent("Docs", Status::Done, None, None),
            agent("Budget", Status::Failed("no such file\nmore".into()), None, None),
            agent("Json", Status::Working, Some("search: \"fn parse\""), None),
        ];
        let messages = [result("Docs", "\njudged 9/10 · ready to merge\nmore detail")];
        let list = workers(&agents, &messages, false);
        let row = |name: &str| {
            list.rows
                .iter()
                .find(|row| agents[row.ix].name == name)
                .map(|row| (row.chip, row.line.as_str()))
                .unwrap()
        };
        assert_eq!(row("Worker").0, WorkerChip::Editing);
        assert_eq!(row("Csv").0, WorkerChip::Tests);
        assert_eq!(row("Build").0, WorkerChip::Running);
        assert_eq!(row("Cli"), (WorkerChip::Review, "wants to run cmake --build build"));
        assert_eq!(row("Reviewer"), (WorkerChip::Waiting, "waiting"));
        assert_eq!(row("Docs"), (WorkerChip::Done, "judged 9/10 · ready to merge"));
        assert_eq!(row("Budget"), (WorkerChip::Failed, "no such file"));
        assert_eq!(row("Json").0, WorkerChip::Reading);
        assert_eq!(row("Worker").1, humanize_activity("edit: render/queue.cpp"));
    }

    #[test]
    fn an_agent_doves_closing_cut_off_reads_interrupted_and_stays_listed() {
        let agents = vec![
            agent("Cut", Status::Interrupted, Some("$ cargo test"), None),
            agent("Docs", Status::Done, None, None),
        ];
        // Folding the finished ones keeps it: it is not finished.
        let list = workers(&agents, &[], true);
        assert_eq!(names(&list, &agents), vec![("Cut", 1)]);
        assert_eq!((list.rows[0].chip, list.rows[0].line.as_str()), (WorkerChip::Interrupted, "interrupted · resumes with its lead"));
        assert_eq!(WorkerChip::Interrupted.label(), "interrupted");
        assert_eq!((list.running, list.finished), (0, 1), "it is not at work, nor one of the finished");
        assert!(dots(&agents).is_empty(), "no dot says it runs");
    }

    #[test]
    fn finished_workers_fold_once_nothing_runs_under_them() {
        let agents = vec![
            agent("Docs", Status::Done, None, None),
            agent("Worker", Status::Done, None, None),
            agent("Csv", Status::Working, None, Some("Worker")),
            agent("Json", Status::Done, None, Some("Docs")),
        ];
        let list = workers(&agents, &[], true);
        // Docs and its child fold; Worker stays for the child still at it.
        assert_eq!(names(&list, &agents), vec![("Worker", 1), ("Csv", 2)]);
        assert_eq!(list.finished, 2);
        assert_eq!(list.running, 1);
    }

    #[test]
    fn unknown_and_cyclic_parents_hang_off_the_lead() {
        let agents = vec![
            agent("A", Status::Working, None, Some("B")),
            agent("B", Status::Working, None, Some("A")),
            agent("C", Status::Working, None, Some("Nobody")),
            agent("D", Status::Working, None, Some("D")),
        ];
        let list = workers(&agents, &[], false);
        assert_eq!(names(&list, &agents), vec![("C", 1), ("D", 1), ("A", 1), ("B", 2)]);
    }

    #[test]
    fn dots_and_the_lead_line_count_running_workers() {
        let agents = vec![
            agent("Reviewer", Status::Working, Some("inbox"), None),
            agent("Worker", Status::Working, Some("edit: a.rs"), None),
            agent("Docs", Status::Done, None, None),
        ];
        assert_eq!(dots(&agents), vec![true, false]);
        assert_eq!(orchestrating(2).as_deref(), Some("orchestrating 2 workers"));
        assert_eq!(orchestrating(1).as_deref(), Some("orchestrating 1 worker"));
        assert_eq!(orchestrating(0), None);
    }

    #[test]
    fn test_commands_are_recognised() {
        for command in ["cargo test -p dove", "ctest", "npm run test:unit", "python -m pytest -x", "./node_modules/.bin/jest"] {
            assert!(is_test_command(command), "{command}");
        }
        for command in ["cargo build", "cmake --build build", "git status"] {
            assert!(!is_test_command(command), "{command}");
        }
    }
}
