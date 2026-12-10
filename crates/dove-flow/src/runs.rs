//! Flow runs kept on this computer (a flow's Runs tab): what each run was
//! asked, what every step did and cost, where it ended, and the moments a
//! replay steps through.
//!
//! One JSON-lines file per run, `<agent dir>/flow-runs/<flow id>/<run id>.jsonl`:
//! the [`RunHead`] on the first line, then one [`Stamped`] event per line,
//! appended as the run goes, so a crash keeps everything up to it (a cut
//! last line is skipped). Runs older than [`KEEP_DAYS`] are dropped when the
//! list is read, and every flow's when dove starts ([`RunStore::prune`]).
//! The runtime writes ([`RunStore::begin`], [`RunWriter`]);
//! the Runs tab reads and derives everything it shows from the events
//! ([`RunRecord`]'s methods, [`stats`], [`compare`]).

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use crate::{Flow, FlowId, NodeKind, WireKind, validate::node_title};

/// How long runs are kept ("Runs are kept for 90 days on this computer").
pub const KEEP_DAYS: i64 = 90;
pub const DAY_MS: i64 = 86_400_000;
/// What a wire's payload keeps of its text (a replay's wire popover shows it).
pub const TEXT_MAX: usize = 64 * 1024;
/// How long a wire stays lit in a replay after something went through it.
pub const LIT_MS: u64 = 4_000;

/// A run's first line: what started it and the flow as it ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunHead {
    pub id: String,
    pub flow: FlowId,
    #[serde(default)]
    pub flow_name: String,
    /// `#21`: counts up per flow, never reused.
    #[serde(default)]
    pub number: u32,
    /// What it was asked (the task's request, the PR comment).
    pub asked: String,
    pub by: StartedBy,
    /// A Try it run (on a copy of the files).
    #[serde(default)]
    pub try_run: bool,
    /// The task (agent session) it ran in.
    #[serde(default)]
    pub session: Option<String>,
    /// Unix ms.
    pub started_at: i64,
    /// The flow as it ran (its file's JSON): a replay draws this, never a newer edit.
    #[serde(default)]
    pub flow_file: String,
    /// "Run again from Coder": the run and the step it goes on from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again_from: Option<AgainFrom>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgainFrom {
    pub run: String,
    pub number: u32,
    pub node: String,
}

/// What started a run (the list's "Started by").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StartedBy {
    Task,
    TryIt,
    PrComment {
        pr: Option<u64>,
    },
    /// A pull request opened (On PR).
    PullRequest {
        pr: Option<u64>,
    },
    /// A pull request merged (On merge).
    Merge {
        pr: Option<u64>,
    },
    /// A new issue (On issue).
    Issue {
        issue: Option<u64>,
    },
    Schedule,
    FileSave,
}

impl StartedBy {
    /// "Task", "Try it", "PR #38".
    pub fn label(&self) -> String {
        match self {
            StartedBy::Task => "Task".into(),
            StartedBy::TryIt => "Try it".into(),
            StartedBy::PrComment { pr: Some(pr) } => format!("PR #{pr}"),
            StartedBy::PrComment { pr: None } => "PR comment".into(),
            StartedBy::PullRequest { pr: Some(pr) } => format!("PR #{pr} opened"),
            StartedBy::PullRequest { pr: None } => "PR opened".into(),
            StartedBy::Merge { pr: Some(pr) } => format!("PR #{pr} merged"),
            StartedBy::Merge { pr: None } => "Merge".into(),
            StartedBy::Issue { issue: Some(issue) } => format!("Issue #{issue}"),
            StartedBy::Issue { issue: None } => "Issue".into(),
            StartedBy::Schedule => "Schedule".into(),
            StartedBy::FileSave => "File save".into(),
        }
    }

    /// "Started from a task" (a replay's first moment).
    pub fn started_from(&self) -> String {
        match self {
            StartedBy::Task => "Started from a task".into(),
            StartedBy::TryIt => "Started from Try it".into(),
            StartedBy::PrComment { pr: Some(pr) } => format!("Started from a comment on PR #{pr}"),
            StartedBy::PrComment { pr: None } => "Started from a PR comment".into(),
            StartedBy::PullRequest { pr: Some(pr) } => format!("Started when PR #{pr} opened"),
            StartedBy::PullRequest { pr: None } => "Started when a PR opened".into(),
            StartedBy::Merge { pr: Some(pr) } => format!("Started when PR #{pr} merged"),
            StartedBy::Merge { pr: None } => "Started by a merge".into(),
            StartedBy::Issue { issue: Some(issue) } => format!("Started from issue #{issue}"),
            StartedBy::Issue { issue: None } => "Started from a new issue".into(),
            StartedBy::Schedule => "Started on schedule".into(),
            StartedBy::FileSave => "Started by a file save".into(),
        }
    }
}

/// A node's state as the run kept it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mark {
    Queued,
    Running,
    Waiting,
    NeedsYou,
    Done,
    Failed,
    Skipped,
    /// It can't go on (a key stopped working, a limit): its work is kept.
    Paused,
}

/// What one agent said to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Said {
    Message,
    Question,
    Answer,
    Handoff,
    Result,
}

/// One thing that happened in a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Ev {
    Node {
        node: String,
        mark: Mark,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// A copy of an agent node: binds the agent's name to its node.
    Copy {
        node: String,
        agent: String,
    },
    /// Something went through a wire (`scope/wire`): a token, or a result
    /// with what it carried.
    Wire {
        wire: String,
        #[serde(default)]
        label: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
    },
    /// Agents talking (by agent name).
    Said {
        from: String,
        to: String,
        said: Said,
        body: String,
    },
    /// A node's spend so far (`None`: the run's own, a judge).
    Spend {
        #[serde(default)]
        node: Option<String>,
        usd: f64,
    },
    /// A node's tokens so far.
    Tokens {
        node: String,
        input: u64,
        output: u64,
    },
    /// The run asked you (an Ask me node): what it showed, who can redo
    /// their work, and what starts when you approve.
    AskedYou {
        node: String,
        question: String,
        /// The approval's id on the session's desk.
        #[serde(default)]
        approval: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        shows: Vec<Shown>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        back_to: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<String>,
        #[serde(default)]
        answers: crate::AskAnswers,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_mins: Option<u32>,
    },
    /// Your answer: `approved`, `changed`, `stopped`, a choice or typed text;
    /// `note` the words you sent back with it.
    Answered {
        node: String,
        answer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// A step can't go on (a key stopped working, a provider is down…).
    Paused {
        node: String,
        reason: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
    },
    /// It went on: how ("You switched Reverser to Opus 5.5 via OpenRouter").
    Resumed {
        node: String,
        how: String,
    },
    End {
        outcome: Outcome,
        cost: f64,
    },
    /// The run is kept with this task (agent session) from now on.
    Session {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Outcome {
    Success,
    Failure { why: String },
    Stopped,
}

/// An event and when it happened (ms since the run started).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stamped {
    pub t: u64,
    #[serde(flatten)]
    pub ev: Ev,
}

// ===== the files =====

/// Every flow's runs, under the agent directory.
#[derive(Clone, Debug)]
pub struct RunStore {
    dir: PathBuf,
}

/// Appends a run's events to its file as they happen.
pub struct RunWriter {
    pub head: RunHead,
    path: PathBuf,
    file: Mutex<fs::File>,
}

impl RunStore {
    pub fn open(agent_dir: &Path) -> Self {
        Self { dir: agent_dir.join("flow-runs") }
    }

    fn flow_dir(&self, flow: &FlowId) -> PathBuf {
        self.dir.join(safe(flow.as_str()))
    }

    fn path(&self, flow: &FlowId, run: &str) -> PathBuf {
        self.flow_dir(flow).join(format!("{}.jsonl", safe(run)))
    }

    /// Start a run's file: numbers it (`head.number`) and writes the head.
    pub fn begin(&self, mut head: RunHead) -> io::Result<RunWriter> {
        let dir = self.flow_dir(&head.flow);
        fs::create_dir_all(&dir)?;
        head.number = self.take_number(&head.flow)?;
        let path = self.path(&head.flow, &head.id);
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
        let mut line = serde_json::to_string(&head).map_err(io::Error::other)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        Ok(RunWriter { head, path, file: Mutex::new(file) })
    }

    /// The next `#n` of `flow`: a counter beside its runs, so a deleted
    /// run's number is never given again. Taken under a lock on
    /// `next.lock`, so two runs starting at once (in this dove or another)
    /// never get the same one.
    fn take_number(&self, flow: &FlowId) -> io::Result<u32> {
        let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.flow_dir(flow).join("next.lock"))?;
        lock.lock()?;
        let counter = self.flow_dir(flow).join("next");
        let stored = fs::read_to_string(&counter).ok().and_then(|text| text.trim().parse::<u32>().ok());
        let next = match stored {
            Some(next) => next,
            None => self.list_all(flow).iter().map(|run| run.head.number).max().unwrap_or(0) + 1,
        };
        crate::store::write_atomic(&counter, (next + 1).to_string().as_bytes())?;
        Ok(next)
    }

    /// `flow`'s runs, newest first; those older than [`KEEP_DAYS`] at
    /// `now_ms` are deleted.
    pub fn list(&self, flow: &FlowId, now_ms: i64) -> Vec<RunRecord> {
        let mut runs = self.list_all(flow);
        runs.retain(|run| {
            let keep = now_ms - run.head.started_at < KEEP_DAYS * DAY_MS;
            if !keep {
                let _ = fs::remove_file(self.path(flow, &run.head.id));
            }
            keep
        });
        runs
    }

    /// Delete the runs older than [`KEEP_DAYS`] at `now_ms` of every flow,
    /// also of flows deleted or no longer listed (only each file's head is
    /// read).
    pub fn prune(&self, now_ms: i64) {
        let Ok(flows) = fs::read_dir(&self.dir) else { return };
        for flow in flows.flatten() {
            let Ok(runs) = fs::read_dir(flow.path()) else { continue };
            for run in runs.flatten().map(|run| run.path()).filter(|path| path.extension().is_some_and(|ext| ext == "jsonl")) {
                let Ok(file) = fs::File::open(&run) else { continue };
                let mut head = String::new();
                if io::BufRead::read_line(&mut io::BufReader::new(file), &mut head).is_err() {
                    continue;
                }
                let Ok(head) = serde_json::from_str::<RunHead>(&head) else { continue };
                if now_ms - head.started_at >= KEEP_DAYS * DAY_MS {
                    let _ = fs::remove_file(&run);
                }
            }
        }
    }

    fn list_all(&self, flow: &FlowId) -> Vec<RunRecord> {
        let Ok(entries) = fs::read_dir(self.flow_dir(flow)) else { return Vec::new() };
        let mut runs: Vec<RunRecord> = entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            .filter_map(|entry| fs::read_to_string(entry.path()).ok())
            .filter_map(|text| RunRecord::parse(&text))
            .collect();
        runs.sort_by(|a, b| b.head.started_at.cmp(&a.head.started_at).then(b.head.number.cmp(&a.head.number)));
        runs
    }

    pub fn load(&self, flow: &FlowId, run: &str) -> Option<RunRecord> {
        RunRecord::parse(&fs::read_to_string(self.path(flow, run)).ok()?)
    }

    /// Finds a run by id in any flow (a task knows its run, not its flow).
    pub fn find(&self, run: &str) -> Option<RunRecord> {
        let name = format!("{}.jsonl", safe(run));
        fs::read_dir(&self.dir).ok()?.flatten().find_map(|dir| RunRecord::parse(&fs::read_to_string(dir.path().join(&name)).ok()?))
    }

    pub fn delete(&self, flow: &FlowId, run: &str) -> io::Result<()> {
        fs::remove_file(self.path(flow, run))
    }
}

impl RunWriter {
    /// Append one event (`t`: ms since the run started).
    pub fn write(&self, t: u64, ev: Ev) {
        let Ok(mut line) = serde_json::to_string(&Stamped { t, ev }) else { return };
        line.push('\n');
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = file.write_all(line.as_bytes());
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// A file name part from an id (ids are uuids and slugs; anything else is
/// replaced so it can't leave the folder).
fn safe(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// `text` cut to at most `max` bytes on a character boundary.
pub fn clip(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut at = max;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    &text[..at]
}

// ===== what a run says =====

/// One input an Ask me node shows: its pin, the node it came from, the text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shown {
    pub port: String,
    #[serde(default)]
    pub from: Option<String>,
    pub text: String,
}

/// One run as kept.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecord {
    pub head: RunHead,
    pub events: Vec<Stamped>,
}

/// Where a run stands (the list's icon and filter).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Waiting,
    Paused,
    Finished,
    Failed,
    Stopped,
}

/// How a line of text is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Good,
    Needs,
    Bad,
}

/// One step in "Each step" (and in Compare): a node the run reached.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub node: String,
    pub name: String,
    pub kind: StepKind,
    pub mark: Mark,
    pub cost: f64,
    /// "ran twice", "asked Analyst 3×", "no, then yes", "2 of 14 failed".
    pub note: String,
    pub tone: Tone,
    /// Activations (a retry or a send-back runs it again).
    pub runs: u32,
    pub questions: u32,
    pub tokens: Option<(u64, u64)>,
    /// When it first started and last ended (ms since the run started).
    pub from: u64,
    pub to: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Agent,
    Check,
    Tool,
    Ask,
    Report,
    Other,
}

/// One line of a replay's "What happened".
#[derive(Clone, Debug, PartialEq)]
pub struct Moment {
    pub t: u64,
    pub kind: MomentKind,
    pub node: Option<String>,
    pub title: String,
    pub sub: Option<String>,
    pub tone: Tone,
    /// The event it came from (its index in `events`).
    pub event: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MomentKind {
    Started,
    StepStarted,
    StepDone,
    Asked,
    Said,
    Decided,
    Back,
    Failed,
    AskedYou,
    Answered,
    Paused,
    Resumed,
    Reported,
    Ended,
}

/// A replay's state at a moment: each node's mark, spend so far and the
/// wires lit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub marks: BTreeMap<String, (Mark, Option<String>)>,
    pub spend: BTreeMap<String, f64>,
    pub total: f64,
    /// Wires that carried something in the last [`LIT_MS`], with their label.
    pub lit: Vec<(String, String)>,
    /// A wire that went back and its reason ("no: the table at … isn't explained").
    pub back: Option<(String, String)>,
}

impl RunRecord {
    /// A run file's text (a cut or damaged event line is skipped).
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let head: RunHead = serde_json::from_str(lines.next()?).ok()?;
        let events = lines.filter_map(|line| serde_json::from_str::<Stamped>(line).ok()).collect();
        Some(Self { head, events })
    }

    pub fn flow(&self) -> Option<Flow> {
        crate::parse(&self.head.flow_file).ok()
    }

    /// Every node path's name, swarms' inner nodes as `swarm/inner`.
    pub fn names(&self) -> HashMap<String, String> {
        let mut names = HashMap::new();
        if let Some(flow) = self.flow() {
            for node in &flow.graph.nodes {
                names.insert(node.id.as_str().to_owned(), node_title(node, &flow.swarms));
                if let NodeKind::Swarm { swarm } = &node.kind
                    && let Some(swarm) = flow.swarms.get(swarm)
                {
                    for inner in &swarm.graph.nodes {
                        names.insert(format!("{}/{}", node.id, inner.id), node_title(inner, &flow.swarms));
                    }
                }
            }
        }
        names
    }

    pub fn name(&self, names: &HashMap<String, String>, node: &str) -> String {
        names.get(node).cloned().unwrap_or_else(|| node.rsplit('/').next().unwrap_or(node).to_owned())
    }

    fn end(&self) -> Option<(&Outcome, f64)> {
        self.events.iter().rev().find_map(|stamped| match &stamped.ev {
            Ev::End { outcome, cost } => Some((outcome, *cost)),
            _ => None,
        })
    }

    /// The task (agent session) it ran in.
    pub fn session(&self) -> Option<String> {
        self.head.session.clone().or_else(|| {
            self.events.iter().find_map(|stamped| match &stamped.ev {
                Ev::Session { id } => Some(id.clone()),
                _ => None,
            })
        })
    }

    pub fn ended(&self) -> bool {
        self.end().is_some()
    }

    /// How long it ran (to its last event).
    pub fn took_ms(&self) -> u64 {
        self.events.last().map_or(0, |stamped| stamped.t)
    }

    /// The run's cost: its end's, else the spend so far.
    pub fn cost(&self) -> f64 {
        match self.end() {
            Some((_, cost)) => cost,
            None => self.spend_at(u64::MAX).values().sum(),
        }
    }

    /// Each node's spend at `t` (the last `Spend` of each before it).
    fn spend_at(&self, t: u64) -> BTreeMap<String, f64> {
        let mut spend = BTreeMap::new();
        for stamped in self.events.iter().take_while(|stamped| stamped.t <= t) {
            if let Ev::Spend { node, usd } = &stamped.ev {
                spend.insert(node.clone().unwrap_or_default(), *usd);
            }
        }
        spend
    }

    /// The last mark of each node.
    pub fn marks(&self) -> BTreeMap<String, (Mark, Option<String>)> {
        self.frame(u64::MAX).marks
    }

    /// `live`: the run still goes in this dove (a run without an end that
    /// isn't live was cut off when dove closed).
    pub fn status(&self, live: bool) -> Status {
        match self.end() {
            Some((Outcome::Success, _)) => Status::Finished,
            Some((Outcome::Failure { .. }, _)) => Status::Failed,
            Some((Outcome::Stopped, _)) => Status::Stopped,
            None if !live => Status::Stopped,
            None => {
                let marks = self.marks();
                if marks.values().any(|(mark, _)| *mark == Mark::Paused) {
                    Status::Paused
                } else if marks.values().any(|(mark, _)| *mark == Mark::NeedsYou) {
                    Status::Waiting
                } else {
                    Status::Running
                }
            }
        }
    }

    /// The node the run is at or stopped at: the last one that needed you,
    /// was paused, failed or ran.
    pub fn at_node(&self) -> Option<String> {
        let marks = self.marks();
        for wanted in [Mark::Paused, Mark::NeedsYou, Mark::Failed, Mark::Running] {
            let last = self.events.iter().rev().find_map(|stamped| match &stamped.ev {
                Ev::Node { node, mark, .. } if *mark == wanted && marks.get(node).is_some_and(|(now, _)| *now == wanted) => {
                    Some(node.clone())
                }
                _ => None,
            });
            if last.is_some() {
                return last;
            }
        }
        // Stopped after a node finished: the last one that ran.
        self.events.iter().rev().find_map(|stamped| match &stamped.ev {
            Ev::Node { node, mark: Mark::Done, .. } => Some(node.clone()),
            _ => None,
        })
    }

    /// The list's "Ended": "Finished · 14 tests pass", "Failed at Run tests
    /// · 2 of 14 failed", "Stopped by you at Enough?", "Waiting for you at
    /// Ask you".
    pub fn ended_text(&self, live: bool) -> (String, Tone) {
        let names = self.names();
        let at = self.at_node().map(|node| self.name(&names, &node));
        let at_text = |prefix: &str| match &at {
            Some(at) => format!("{prefix} at {at}"),
            None => prefix.to_owned(),
        };
        match self.status(live) {
            Status::Running => (at.clone().map_or_else(|| "Running".to_owned(), |at| format!("Running · {at}")), Tone::Plain),
            Status::Waiting => (at_text("Waiting for you"), Tone::Needs),
            Status::Paused => {
                let why = self.events.iter().rev().find_map(|stamped| match &stamped.ev {
                    Ev::Paused { reason, .. } => Some(reason.clone()),
                    _ => None,
                });
                (join(at_text("Paused"), why), Tone::Bad)
            }
            Status::Stopped if !self.ended() => (at_text("Stopped when dove closed"), Tone::Plain),
            Status::Stopped => (at_text("Stopped by you"), Tone::Plain),
            Status::Failed => {
                let why = at.as_ref().and_then(|_| {
                    let node = self.at_node()?;
                    self.marks().get(&node).and_then(|(_, detail)| detail.clone())
                });
                let why = why.or_else(|| match self.end() {
                    Some((Outcome::Failure { why }, _)) => Some(why.clone()),
                    _ => None,
                });
                (join(at_text("Failed"), why), Tone::Bad)
            }
            Status::Finished => {
                let note = self.finished_note(&names);
                (join("Finished".to_owned(), note), Tone::Plain)
            }
        }
    }

    /// What a finished run's line adds: the last check's result ("14 tests
    /// pass"), else a loop ("went back to Analyst once"), else "try".
    fn finished_note(&self, names: &HashMap<String, String>) -> Option<String> {
        let flow = self.flow();
        let check = self.events.iter().rev().find_map(|stamped| match &stamped.ev {
            Ev::Node { node, mark: Mark::Done, detail: Some(detail) }
                if flow.as_ref().and_then(|flow| flow.graph.node(&crate::NodeId::new(node.as_str()))).is_some_and(|found| {
                    matches!(found.kind, NodeKind::RunTests { .. } | NodeKind::Build { .. } | NodeKind::RunCommand { .. })
                }) =>
            {
                Some(detail.clone())
            }
            _ => None,
        });
        if check.is_some() {
            return check;
        }
        let steps = self.steps();
        if let Some(again) = steps.iter().find(|step| step.kind == StepKind::Agent && step.runs > 1) {
            return Some(format!("went back to {} {}", self.name(names, &again.node), times(again.runs - 1)));
        }
        self.head.try_run.then(|| "try".to_owned())
    }

    /// The steps the run reached, in the order they first started.
    pub fn steps(&self) -> Vec<Step> {
        let names = self.names();
        let flow = self.flow();
        let kind_of = |node: &str| -> StepKind {
            let found = flow.as_ref().and_then(|flow| find_node(flow, node));
            match found {
                Some(NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }) => StepKind::Agent,
                Some(NodeKind::Branch { .. } | NodeKind::LoopUntil { .. }) => StepKind::Check,
                Some(
                    NodeKind::RunCommand { .. }
                    | NodeKind::RunTests { .. }
                    | NodeKind::Build { .. }
                    | NodeKind::Commit { .. }
                    | NodeKind::OpenPullRequest { .. }
                    | NodeKind::McpTool { .. },
                ) => StepKind::Tool,
                Some(NodeKind::AskMeFirst { .. }) => StepKind::Ask,
                Some(NodeKind::ReportToYou(_)) => StepKind::Report,
                Some(_) => StepKind::Other,
                None => StepKind::Agent,
            }
        };
        let skip = |node: &str| {
            flow.as_ref().and_then(|flow| find_node(flow, node)).is_some_and(|kind| {
                kind.is_trigger()
                    || matches!(
                        kind,
                        NodeKind::SwarmInput | NodeKind::SwarmOutput { .. } | NodeKind::Parallel { .. } | NodeKind::WaitForAll { .. }
                    )
            })
        };
        let agents = self.agents();
        let spend = self.spend_at(u64::MAX);
        let mut order: Vec<String> = Vec::new();
        let mut steps: HashMap<String, Step> = HashMap::new();
        for stamped in &self.events {
            let Ev::Node { node, mark, detail } = &stamped.ev else { continue };
            if skip(node) || matches!(mark, Mark::Queued | Mark::Skipped) {
                continue;
            }
            let step = steps.entry(node.clone()).or_insert_with(|| {
                order.push(node.clone());
                Step {
                    node: node.clone(),
                    name: self.name(&names, node),
                    kind: kind_of(node),
                    mark: *mark,
                    cost: 0.,
                    note: String::new(),
                    tone: Tone::Plain,
                    runs: 0,
                    questions: 0,
                    tokens: None,
                    from: stamped.t,
                    to: stamped.t,
                }
            });
            // A check or a tool that ran is done the moment it says so.
            let starts = *mark == Mark::Running
                || (step.mark != Mark::Running
                    && matches!(step.kind, StepKind::Check | StepKind::Tool | StepKind::Ask)
                    && *mark == Mark::Done
                    && step.runs == 0);
            if starts {
                step.runs += 1;
            }
            step.mark = *mark;
            step.to = stamped.t;
            if let Some(detail) = detail
                && matches!(mark, Mark::Done | Mark::Failed | Mark::Paused)
                && step.kind != StepKind::Agent
            {
                step.note = detail.clone();
            }
            if let (Mark::Failed | Mark::Paused, Some(detail)) = (mark, detail) {
                step.note = detail.clone();
            }
        }
        // Who asked whom, and tokens.
        let mut asked: HashMap<String, HashMap<String, u32>> = HashMap::new();
        for stamped in &self.events {
            match &stamped.ev {
                Ev::Said { from, to, said: Said::Question, .. } => {
                    if let (Some(from), Some(to)) = (agents.get(from), agents.get(to.as_str())) {
                        *asked.entry(from.clone()).or_default().entry(to.clone()).or_default() += 1;
                    }
                }
                Ev::Tokens { node, input, output } => {
                    if let Some(step) = steps.get_mut(node) {
                        step.tokens = Some((*input, *output));
                    }
                }
                _ => {}
            }
        }
        let decisions = self.decisions();
        for step in steps.values_mut() {
            step.cost = spend.get(&step.node).copied().unwrap_or(0.);
            step.tone = match step.mark {
                Mark::Failed | Mark::Paused => Tone::Bad,
                Mark::NeedsYou => Tone::Needs,
                _ => Tone::Plain,
            };
            if matches!(step.mark, Mark::Failed | Mark::Paused) && !step.note.is_empty() {
                continue;
            }
            match step.kind {
                StepKind::Agent => {
                    let questions = asked.get(&step.node).map(|to| to.values().sum::<u32>()).unwrap_or(0);
                    step.questions = questions;
                    step.note = if questions > 0 {
                        let top =
                            asked[&step.node].iter().max_by_key(|(_, n)| **n).map(|(to, _)| self.name(&names, to)).unwrap_or_default();
                        if questions == 1 { format!("asked {top} once") } else { format!("asked {top} {questions}×") }
                    } else if step.runs > 1 {
                        format!("ran {}", times(step.runs))
                    } else {
                        match self.result_files(&step.node) {
                            0 => self.result_line(&step.node),
                            1 => "1 file".to_owned(),
                            n => format!("{n} files"),
                        }
                    };
                }
                StepKind::Check => {
                    if let Some(said) = decisions.get(&step.node) {
                        step.note = said.join(", then ");
                    }
                }
                StepKind::Ask => {
                    if let Some(answer) = self.events.iter().rev().find_map(|stamped| match &stamped.ev {
                        Ev::Answered { node, answer, .. } if *node == step.node => Some(answer.clone()),
                        _ => None,
                    }) {
                        step.note = answer;
                    }
                }
                _ => {}
            }
        }
        order.into_iter().filter_map(|node| steps.remove(&node)).collect()
    }

    /// Agent name → its node.
    fn agents(&self) -> HashMap<String, String> {
        self.events
            .iter()
            .filter_map(|stamped| match &stamped.ev {
                Ev::Copy { node, agent } => Some((agent.clone(), node.clone())),
                _ => None,
            })
            .collect()
    }

    /// The files the node's last result carried.
    fn result_files(&self, node: &str) -> usize {
        let Some(flow) = self.flow() else { return 0 };
        self.events
            .iter()
            .rev()
            .find_map(|stamped| match &stamped.ev {
                Ev::Wire { wire, files, .. } if wire_from(&flow, wire).as_deref() == Some(node) && !files.is_empty() => Some(files.len()),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// What the node's last result says first, as a note ("decompiled
    /// crc_update"): its first line, lower-cased, no full stop.
    fn result_line(&self, node: &str) -> String {
        let Some(flow) = self.flow() else { return String::new() };
        let text = self.events.iter().rev().find_map(|stamped| match &stamped.ev {
            Ev::Wire { wire, text, .. } if !text.trim().is_empty() && wire_from(&flow, wire).as_deref() == Some(node) => {
                Some(text.as_str())
            }
            _ => None,
        });
        let line = text.and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty())).unwrap_or("").trim_end_matches('.');
        let mut chars = line.chars();
        let lowered: String = match chars.next() {
            Some(first) if chars.clone().next().is_some_and(char::is_lowercase) => first.to_lowercase().chain(chars).collect(),
            Some(first) => std::iter::once(first).chain(chars).collect(),
            None => String::new(),
        };
        excerpt(&lowered, 40)
    }

    /// Each check's answers in order ("no", "yes"), from the wires it fired.
    fn decisions(&self) -> HashMap<String, Vec<String>> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        let Some(flow) = self.flow() else { return out };
        for stamped in &self.events {
            if let Ev::Wire { wire, label, .. } = &stamped.ev
                && matches!(label.as_str(), "yes" | "no")
                && let Some(from) = wire_from(&flow, wire)
            {
                out.entry(from).or_default().push(label.clone());
            }
        }
        out
    }

    /// "What happened": loops and what they were for, then the failure.
    pub fn story(&self) -> String {
        let names = self.names();
        let mut parts = Vec::new();
        for (node, said) in self.decisions() {
            let backs = said.iter().filter(|said| *said == "no").count();
            if backs == 0 {
                continue;
            }
            let reason = self.events.iter().find_map(|stamped| match &stamped.ev {
                Ev::Node { node: at, mark: Mark::Done, detail: Some(detail) }
                    if *at == node && !detail.is_empty() && detail != "no" && detail != "yes" =>
                {
                    Some(detail.trim_start_matches("no: ").to_owned())
                }
                _ => None,
            });
            let name = self.name(&names, &node);
            parts.push(match reason {
                Some(reason) => format!("{name} sent it back {}: {}.", times(backs as u32), reason.trim_end_matches('.')),
                None => format!("{name} sent it back {}.", times(backs as u32)),
            });
        }
        for stamped in &self.events {
            match &stamped.ev {
                Ev::Answered { node, answer, note } if answer == "changed" => {
                    let name = self.name(&names, node);
                    parts.push(match note {
                        Some(note) => format!("You sent it back at {name}: “{note}”."),
                        None => format!("You sent it back at {name}."),
                    });
                }
                Ev::Paused { node, reason, .. } => {
                    parts.push(format!("{} paused: {}.", self.name(&names, node), reason.trim_end_matches('.')))
                }
                Ev::Resumed { how, .. } => parts.push(format!("{}.", how.trim_end_matches('.'))),
                _ => {}
            }
        }
        if let Some((Outcome::Failure { why }, _)) = self.end() {
            let at = self.at_node().map(|node| self.name(&names, &node));
            let detail = self.at_node().and_then(|node| self.marks().get(&node).and_then(|(_, detail)| detail.clone()));
            parts.push(match (at, detail) {
                // "Run tests: 2 of 14 failed." (its detail says how it failed).
                (Some(at), Some(detail)) => format!("{at}: {}.", detail.trim_end_matches('.')),
                _ => format!("{}.", why.trim_end_matches('.')),
            });
        }
        if parts.is_empty() {
            match self.status(false) {
                Status::Finished => parts.push("Every step ran once and the run finished.".to_owned()),
                Status::Stopped if self.ended() => parts.push("You stopped the run; what was done is kept.".to_owned()),
                _ => {}
            }
        }
        parts.join(" ")
    }

    /// The replay's moments, in time order.
    pub fn moments(&self) -> Vec<Moment> {
        let names = self.names();
        let flow = self.flow();
        let agents = self.agents();
        let name = |node: &str| self.name(&names, node);
        let agent_name = |agent: &str| agents.get(agent).map_or_else(|| agent.to_owned(), |node| name(node));
        let mut out = vec![Moment {
            t: 0,
            kind: MomentKind::Started,
            node: None,
            title: self.head.by.started_from(),
            sub: None,
            tone: Tone::Plain,
            event: 0,
        }];
        let mut runs: HashMap<String, u32> = HashMap::new();
        let mut back_wires: HashMap<String, (u8, u32)> = HashMap::new();
        let spend = |t: u64, node: &str| self.spend_at(t).get(node).copied().unwrap_or(0.);
        let mut last_wire: Option<(String, String)> = None;
        for (ix, stamped) in self.events.iter().enumerate() {
            let t = stamped.t;
            let moment = |kind, node: Option<&str>, title: String, sub: Option<String>, tone| Moment {
                t,
                kind,
                node: node.map(str::to_owned),
                title,
                sub,
                tone,
                event: ix,
            };
            match &stamped.ev {
                Ev::Wire { wire, label, text, .. } => {
                    if let Some(flow) = &flow
                        && let Some(retry) = back_edge(flow, wire)
                    {
                        let used = back_wires.entry(wire.clone()).or_insert((retry, 0));
                        used.1 += 1;
                    }
                    last_wire = Some((wire.clone(), if text.is_empty() { label.clone() } else { text.clone() }));
                }
                Ev::Node { node, mark: Mark::Running, .. } => {
                    let count = runs.entry(node.clone()).or_default();
                    *count += 1;
                    let kind = flow.as_ref().and_then(|flow| find_node(flow, node));
                    if !matches!(kind, Some(NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }) | None) {
                        continue;
                    }
                    if *count > 1 {
                        let limit =
                            back_wires.values().find(|(_, used)| *used > 0).map(|(retry, used)| format!("{used} of at most {retry}"));
                        out.push(moment(MomentKind::Back, Some(node), format!("Back to {}", name(node)), limit, Tone::Plain));
                    } else {
                        let got =
                            last_wire.as_ref().filter(|(_, text)| !text.is_empty()).map(|(_, text)| format!("got {}", excerpt(text, 40)));
                        out.push(moment(MomentKind::StepStarted, Some(node), format!("{} started", name(node)), got, Tone::Plain));
                    }
                }
                Ev::Node { node, mark: Mark::Done, detail } => {
                    let kind = flow.as_ref().and_then(|flow| find_node(flow, node));
                    let plumbing = |kind: &NodeKind| {
                        kind.is_trigger()
                            || matches!(
                                kind,
                                NodeKind::SwarmInput
                                    | NodeKind::SwarmOutput { .. }
                                    | NodeKind::Parallel { .. }
                                    | NodeKind::WaitForAll { .. }
                            )
                    };
                    if kind.is_some_and(plumbing) {
                        continue;
                    }
                    match kind {
                        Some(NodeKind::Branch { .. } | NodeKind::LoopUntil { .. }) => {
                            let said = detail.clone().unwrap_or_default();
                            let (answer, reason) = match said.split_once(": ") {
                                Some((answer, reason)) => (answer.to_owned(), Some(reason.to_owned())),
                                None => (said.clone(), None),
                            };
                            let tone = if answer == "no" { Tone::Bad } else { Tone::Good };
                            out.push(moment(MomentKind::Decided, Some(node), format!("{} said {answer}", name(node)), reason, tone));
                        }
                        Some(NodeKind::ReportToYou(_)) => {
                            out.push(moment(MomentKind::Reported, Some(node), "Reported to you".into(), None, Tone::Plain));
                        }
                        Some(
                            NodeKind::RunCommand { .. }
                            | NodeKind::RunTests { .. }
                            | NodeKind::Build { .. }
                            | NodeKind::Commit { .. }
                            | NodeKind::OpenPullRequest { .. }
                            | NodeKind::McpTool { .. },
                        ) => {
                            let title = match detail {
                                Some(detail) => format!("{}: {detail}", name(node)),
                                None => format!("{} passed", name(node)),
                            };
                            out.push(moment(MomentKind::StepDone, Some(node), title, None, Tone::Good));
                        }
                        Some(NodeKind::AskMeFirst { .. }) => {}
                        _ => {
                            let result = last_result(self, ix, node, flow.as_ref());
                            let title = match result.as_ref().map(|text| first_words(text, 32)) {
                                Some(words) if !words.is_empty() => format!("{} {words}", name(node)),
                                _ => format!("{} finished", name(node)),
                            };
                            let mut sub = Vec::new();
                            if let Some(text) = &result {
                                sub.push(lines(text));
                            }
                            let usd = spend(t, node);
                            if usd > 0. {
                                sub.push(money(usd));
                            }
                            out.push(moment(
                                MomentKind::StepDone,
                                Some(node),
                                title,
                                (!sub.is_empty()).then(|| sub.join(" · ")),
                                Tone::Plain,
                            ));
                        }
                    }
                }
                Ev::Node { node, mark: Mark::Failed, detail } => {
                    let title = format!("{}: {}", name(node), detail.clone().unwrap_or_else(|| "failed".into()));
                    out.push(moment(MomentKind::Failed, Some(node), title, None, Tone::Bad));
                }
                Ev::Said { from, to, said: Said::Question, body } => {
                    out.push(moment(
                        MomentKind::Asked,
                        agents.get(from).map(String::as_str),
                        format!("{} asked {}", agent_name(from), agent_name(to)),
                        Some(excerpt(body, 40)),
                        Tone::Plain,
                    ));
                }
                Ev::AskedYou { node, question, .. } => {
                    out.push(moment(
                        MomentKind::AskedYou,
                        Some(node),
                        format!("{} asked you", name(node)),
                        Some(excerpt(question, 40)),
                        Tone::Needs,
                    ));
                }
                Ev::Answered { node, answer, note } => {
                    let title = match answer.as_str() {
                        "approved" => "You approved".to_owned(),
                        "changed" => "You sent it back".to_owned(),
                        "stopped" => "You stopped the run".to_owned(),
                        other => format!("You answered: {}", excerpt(other, 30)),
                    };
                    out.push(moment(MomentKind::Answered, Some(node), title, note.as_ref().map(|note| excerpt(note, 40)), Tone::Plain));
                }
                Ev::Paused { node, reason, .. } => {
                    out.push(moment(MomentKind::Paused, Some(node), format!("Paused at {}", name(node)), Some(reason.clone()), Tone::Bad));
                }
                Ev::Resumed { node, how } => {
                    out.push(moment(MomentKind::Resumed, Some(node), format!("Resumed {}", name(node)), Some(how.clone()), Tone::Good));
                }
                Ev::End { outcome: Outcome::Stopped, .. } => {
                    out.push(moment(MomentKind::Ended, None, "Stopped by you".into(), None, Tone::Plain));
                }
                _ => {}
            }
        }
        out
    }

    /// The replay's state at `t`.
    pub fn frame(&self, t: u64) -> Frame {
        let mut frame = Frame::default();
        let flow = self.flow();
        let mut lit: BTreeMap<String, (u64, String)> = BTreeMap::new();
        let mut back: Option<(String, String)> = None;
        for stamped in self.events.iter().take_while(|stamped| stamped.t <= t) {
            match &stamped.ev {
                Ev::Node { node, mark, detail } => {
                    frame.marks.insert(node.clone(), (*mark, detail.clone()));
                    // The loop's node running again ends its back wire's glow
                    // once the loop's target finished.
                    if *mark == Mark::Done
                        && let Some((wire, _)) = &back
                        && flow.as_ref().and_then(|flow| wire_to(flow, wire)).as_deref() == Some(node.as_str())
                    {
                        back = None;
                    }
                }
                Ev::Spend { node, usd } => {
                    frame.spend.insert(node.clone().unwrap_or_default(), *usd);
                }
                Ev::Wire { wire, label, .. } => {
                    lit.insert(wire.clone(), (stamped.t, label.clone()));
                    if let Some(flow) = &flow
                        && back_edge(flow, wire).is_some()
                    {
                        let from = wire_from(flow, wire);
                        let reason = from
                            .and_then(|from| frame.marks.get(&from).and_then(|(_, detail)| detail.clone()))
                            .unwrap_or_else(|| label.clone());
                        back = Some((wire.clone(), reason));
                    }
                }
                _ => {}
            }
        }
        frame.total = frame.spend.values().sum();
        frame.lit =
            lit.into_iter().filter(|(_, (at, _))| t.saturating_sub(*at) <= LIT_MS).map(|(wire, (_, label))| (wire, label)).collect();
        frame.back = back;
        frame
    }

    /// What went through `wire` last at or before `t`: its text (or label)
    /// and files.
    pub fn wire_at(&self, wire: &str, t: u64) -> Option<(u64, String, String, Vec<String>)> {
        self.events.iter().rev().filter(|stamped| stamped.t <= t).find_map(|stamped| match &stamped.ev {
            Ev::Wire { wire: found, label, text, files } if found == wire => Some((stamped.t, label.clone(), text.clone(), files.clone())),
            _ => None,
        })
    }

    /// The exchange a moment is part of: a question and its answer (by
    /// agent name), with when each was said.
    pub fn exchange(&self, event: usize) -> Vec<(u64, String, String)> {
        let Some(Stamped { ev: Ev::Said { from, to, body, .. }, t }) = self.events.get(event) else { return Vec::new() };
        let mut out = vec![(*t, from.clone(), body.clone())];
        if let Some(answer) = self.events[event + 1..].iter().find_map(|stamped| match &stamped.ev {
            Ev::Said { from: by, to: back, said: Said::Answer, body } if by == to && back.split(", ").any(|name| name == from) => {
                Some((stamped.t, by.clone(), body.clone()))
            }
            _ => None,
        }) {
            out.push(answer);
        }
        out
    }

    /// Which node an agent name belongs to.
    pub fn node_of_agent(&self, agent: &str) -> Option<String> {
        self.agents().get(agent).cloned()
    }

    /// What one message `agent` said at `t` cost: its node's spend from
    /// that node's previous message (or its step's start) to this one.
    /// Spend is sent at most four times a second, so each end reads a
    /// second later.
    pub fn said_cost(&self, agent: &str, t: u64) -> Option<f64> {
        const LATE: u64 = 1_000;
        let agents = self.agents();
        let node = agents.get(agent)?;
        let since = self
            .events
            .iter()
            .take_while(|stamped| stamped.t < t)
            .filter_map(|stamped| match &stamped.ev {
                Ev::Said { from, .. } if agents.get(from) == Some(node) => Some(stamped.t),
                Ev::Node { node: at, mark: Mark::Running, .. } if at == node => Some(stamped.t),
                _ => None,
            })
            .last()?;
        let spent_by = |until: u64| {
            self.events
                .iter()
                .take_while(|stamped| stamped.t <= until)
                .filter_map(|stamped| match &stamped.ev {
                    Ev::Spend { node: Some(at), usd } if at == node => Some(*usd),
                    _ => None,
                })
                .last()
                .unwrap_or(0.)
        };
        let cost = spent_by(t + LATE) - spent_by(since + LATE);
        (cost > 0.).then_some(cost)
    }

    /// Cost by step (the replay's bottom left): steps that spent, in order.
    pub fn cost_by_step(&self) -> Vec<(String, String, f64)> {
        self.steps().into_iter().filter(|step| step.cost > 0.).map(|step| (step.node, step.name, step.cost)).collect()
    }

    /// The text a node's model wrote (its spend events' node), for "What X
    /// had by now": the results that reached it before `t`.
    pub fn inputs_by(&self, node: &str, t: u64) -> Vec<(String, String)> {
        let Some(flow) = self.flow() else { return Vec::new() };
        let mut out: Vec<(String, String)> = Vec::new();
        for stamped in self.events.iter().take_while(|stamped| stamped.t <= t) {
            if let Ev::Wire { wire, label, text, .. } = &stamped.ev
                && wire_to(&flow, wire).as_deref() == Some(node)
                && !text.is_empty()
            {
                let port = wire_port(&flow, wire).unwrap_or_else(|| "input".into());
                let from = wire_from(&flow, wire).map(|from| self.name(&self.names(), &from)).unwrap_or_default();
                let what = if label.is_empty() || label == "result" { lines(text) } else { label.clone() };
                out.retain(|(name, _)| *name != port);
                out.push((port, format!("from {from} · {what}")));
            }
        }
        out
    }

    /// "Copy a summary": the run in a few lines. `when` is the start as the
    /// list shows it.
    pub fn summary(&self, when: &str) -> String {
        let (ended, _) = self.ended_text(false);
        let mut text = format!("Run #{} of {}: {}\n", self.head.number, self.head.flow_name, ended);
        text.push_str(&format!("Asked: {}\n", self.head.asked.trim()));
        text.push_str(&format!(
            "Started {when} by {} · took {} · {}\n",
            self.head.by.label(),
            took(self.took_ms(), false),
            money(self.cost())
        ));
        for step in self.steps() {
            let note = if step.note.is_empty() { String::new() } else { format!(" ({})", step.note) };
            text.push_str(&format!("- {}{note} · {}\n", step.name, money(step.cost)));
        }
        let story = self.story();
        if !story.is_empty() {
            text.push_str(&format!("{story}\n"));
        }
        text
    }
}

fn join(text: String, more: Option<String>) -> String {
    match more.filter(|more| !more.trim().is_empty()) {
        Some(more) => format!("{text} · {}", more.trim()),
        None => text,
    }
}

/// "once", "twice", "3 times".
pub fn times(n: u32) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

/// "$0.71", "$12.40", "<$0.01".
pub fn money(usd: f64) -> String {
    if !usd.is_finite() || usd <= 0. {
        return "$0.00".into();
    }
    if usd < 0.005 {
        return "<$0.01".into();
    }
    format!("${usd:.2}")
}

/// "41s", "2m 41s", "11m 02s", "1h 12m"; `short` (a run still going): "9m".
pub fn took(ms: u64, short: bool) -> String {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, m) if short => format!("{m}m"),
        (0, m) if m < 10 => format!("{m}m {s}s"),
        (0, m) => format!("{m}m {s:02}s"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// "3:12", "11:02": a replay's clock.
pub fn clock(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// "212 lines".
pub fn lines(text: &str) -> String {
    match text.lines().count() {
        1 => "1 line".into(),
        n => format!("{n} lines"),
    }
}

/// `text` on one line, cut at `max` characters with an ellipsis.
pub fn excerpt(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    format!("{}…", flat.chars().take(max.saturating_sub(1)).collect::<String>().trim_end())
}

/// The first sentence of a result, lowercased at its start, when it reads
/// as what was done ("Decompiled crc_update." → "decompiled crc_update").
fn first_words(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let line = line.trim_start_matches(['#', '*', '-', ' ']);
    let sentence = line.split(['.', '\n', ':']).next().unwrap_or("").trim();
    if sentence.is_empty() || sentence.chars().count() > max {
        return String::new();
    }
    let mut chars = sentence.chars();
    match chars.next() {
        Some(first) if first.is_uppercase() && chars.clone().next().is_some_and(char::is_lowercase) => {
            first.to_lowercase().chain(chars).collect()
        }
        Some(_) => sentence.to_owned(),
        None => String::new(),
    }
}

/// The result `node` gave at or before event `ix`.
fn last_result(run: &RunRecord, ix: usize, node: &str, flow: Option<&Flow>) -> Option<String> {
    let flow = flow?;
    run.events[..=ix].iter().rev().find_map(|stamped| match &stamped.ev {
        Ev::Wire { wire, text, .. } if !text.is_empty() && wire_from(flow, wire).as_deref() == Some(node) => Some(text.clone()),
        _ => None,
    })
}

/// A node by its path (`swarm/inner` inside a swarm).
fn find_node<'a>(flow: &'a Flow, path: &str) -> Option<&'a NodeKind> {
    let mut graph = &flow.graph;
    let mut parts = path.split('/').peekable();
    while let Some(id) = parts.next() {
        let node = graph.nodes.iter().find(|node| node.id.as_str() == id)?;
        if parts.peek().is_none() {
            return Some(&node.kind);
        }
        let NodeKind::Swarm { swarm } = &node.kind else { return None };
        graph = &flow.swarms.get(swarm)?.graph;
    }
    None
}

/// A scoped wire (`n3/w2`) → its graph's wire and the scope prefix.
fn find_wire<'a>(flow: &'a Flow, path: &str) -> Option<(String, &'a crate::Wire)> {
    let (prefix, id) = match path.rfind('/') {
        Some(at) => (&path[..=at], &path[at + 1..]),
        None => ("", path),
    };
    let graph = if prefix.is_empty() {
        &flow.graph
    } else {
        let NodeKind::Swarm { swarm } = find_node(flow, prefix.trim_end_matches('/'))? else { return None };
        &flow.swarms.get(swarm)?.graph
    };
    let wire = graph.wires.iter().find(|wire| wire.id.as_str() == id)?;
    Some((prefix.to_owned(), wire))
}

pub fn wire_from(flow: &Flow, path: &str) -> Option<String> {
    find_wire(flow, path).map(|(prefix, wire)| format!("{prefix}{}", wire.from.node))
}

pub fn wire_to(flow: &Flow, path: &str) -> Option<String> {
    find_wire(flow, path).map(|(prefix, wire)| format!("{prefix}{}", wire.to.node))
}

pub fn wire_port(flow: &Flow, path: &str) -> Option<String> {
    find_wire(flow, path).map(|(_, wire)| wire.to.port.as_str().to_owned())
}

/// A runs-next back-edge's retry limit.
fn back_edge(flow: &Flow, path: &str) -> Option<u8> {
    find_wire(flow, path).and_then(|(_, wire)| (wire.kind == WireKind::RunsNext).then_some(wire.retry).flatten())
}

/// A flow's steps in the order a run meets them ("step 3 of 6"): from its
/// triggers along every wire but back-edges and talk, top level only,
/// without triggers and plumbing (parallel, joins).
pub fn steps_of(flow: &Flow) -> Vec<String> {
    let graph = &flow.graph;
    let mut seen: Vec<&crate::NodeId> = graph.nodes.iter().filter(|node| node.kind.is_trigger()).map(|node| &node.id).collect();
    let mut at = 0;
    while at < seen.len() {
        let from = seen[at];
        at += 1;
        for wire in &graph.wires {
            if &wire.from.node == from && wire.retry.is_none() && wire.kind != WireKind::CanTalk && !seen.contains(&&wire.to.node) {
                seen.push(&wire.to.node);
            }
        }
    }
    seen.into_iter()
        .filter_map(|id| graph.node(id))
        .filter(|node| !node.kind.is_trigger() && !matches!(node.kind, NodeKind::Parallel { .. } | NodeKind::WaitForAll { .. }))
        .map(|node| node.id.as_str().to_owned())
        .collect()
}

// ===== the list =====

/// The list's filter chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Finished,
    Failed,
    Stopped,
    Tries,
}

impl Filter {
    pub const ALL: [Filter; 5] = [Filter::All, Filter::Finished, Filter::Failed, Filter::Stopped, Filter::Tries];

    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Finished => "Finished",
            Filter::Failed => "Failed",
            Filter::Stopped => "Stopped",
            Filter::Tries => "Tries",
        }
    }

    pub fn matches(self, run: &RunRecord, live: bool) -> bool {
        match self {
            Filter::All => true,
            Filter::Finished => run.status(live) == Status::Finished,
            Filter::Failed => run.status(live) == Status::Failed,
            Filter::Stopped => run.status(live) == Status::Stopped,
            Filter::Tries => run.head.try_run,
        }
    }
}

/// The list's date range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Today,
    Week,
    Month,
    Kept,
}

impl Range {
    pub const ALL: [Range; 4] = [Range::Today, Range::Week, Range::Month, Range::Kept];

    pub fn label(self) -> &'static str {
        match self {
            Range::Today => "Today",
            Range::Week => "Last 7 days",
            Range::Month => "Last 30 days",
            Range::Kept => "Last 90 days",
        }
    }

    pub fn days(self) -> i64 {
        match self {
            Range::Today => 1,
            Range::Week => 7,
            Range::Month => 30,
            Range::Kept => KEEP_DAYS,
        }
    }

    /// Whether `run` started in this range; Today is since `day_start_ms`,
    /// the local midnight that began today.
    pub fn contains(self, run: &RunRecord, now_ms: i64, day_start_ms: i64) -> bool {
        match self {
            Range::Today => run.head.started_at >= day_start_ms,
            _ => now_ms - run.head.started_at < self.days() * DAY_MS,
        }
    }
}

/// Whether `run` matches the search ("what runs were asked").
pub fn search_matches(run: &RunRecord, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || run.head.asked.to_lowercase().contains(&query) || format!("#{}", run.head.number) == query
}

/// A flow's runs as the Flows list counts them: how many are kept (the
/// last [`KEEP_DAYS`]) and the average cost of those that ended.
pub fn usage(agent_dir: &Path, flow: &FlowId, now_ms: i64) -> (usize, Option<f64>) {
    let runs = RunStore::open(agent_dir).list(flow, now_ms);
    let ended: Vec<f64> = runs.iter().filter(|run| run.ended()).map(RunRecord::cost).collect();
    let average = (!ended.is_empty()).then(|| ended.iter().sum::<f64>() / ended.len() as f64);
    (runs.len(), average)
}

/// The four tiles over the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub runs: usize,
    pub finished: usize,
    pub failed: usize,
    pub stopped: usize,
    /// The median finished run's cost and time.
    pub typical: Option<(f64, u64)>,
    /// The step with the biggest share of the cost: name, share (0..1), its model.
    pub top: Option<(String, f64, String)>,
}

/// The tiles for `runs` (already the range's).
pub fn stats(runs: &[RunRecord], live: &dyn Fn(&RunRecord) -> bool) -> Stats {
    let mut stats = Stats { runs: runs.len(), finished: 0, failed: 0, stopped: 0, typical: None, top: None };
    let mut finished: Vec<(f64, u64)> = Vec::new();
    let mut by_step: BTreeMap<String, f64> = BTreeMap::new();
    let mut models: HashMap<String, String> = HashMap::new();
    let mut total = 0.;
    for run in runs {
        match run.status(live(run)) {
            Status::Finished => {
                stats.finished += 1;
                finished.push((run.cost(), run.took_ms()));
            }
            Status::Failed => stats.failed += 1,
            Status::Stopped => stats.stopped += 1,
            _ => {}
        }
        let names = run.names();
        let flow = run.flow();
        for (node, usd) in run.spend_at(u64::MAX) {
            let name = run.name(&names, &node);
            if let Some(model) =
                flow.as_ref().and_then(|flow| find_node(flow, &node)).and_then(NodeKind::agent).map(|agent| agent.model.clone())
            {
                models.insert(name.clone(), model);
            }
            *by_step.entry(name).or_default() += usd;
            total += usd;
        }
    }
    if !finished.is_empty() {
        let mut costs: Vec<f64> = finished.iter().map(|(cost, _)| *cost).collect();
        let mut times: Vec<u64> = finished.iter().map(|(_, ms)| *ms).collect();
        costs.sort_by(f64::total_cmp);
        times.sort_unstable();
        stats.typical = Some((costs[costs.len() / 2], times[times.len() / 2]));
    }
    if total > 0. {
        stats.top = by_step
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(name, usd)| (name.clone(), usd / total, models.get(&name).cloned().unwrap_or_default()));
    }
    stats
}

// ===== compare =====

/// One step's row in Compare: what each run did there.
#[derive(Clone, Debug, PartialEq)]
pub struct CompareRow {
    pub name: String,
    pub a: String,
    pub a_tone: Tone,
    pub b: String,
    pub b_tone: Tone,
    pub differs: bool,
}

/// Step by step, `a` against `b`: the steps that work (a report to you only
/// passes their results on).
pub fn compare(a: &RunRecord, b: &RunRecord) -> Vec<CompareRow> {
    let (sa, sb) = (a.steps(), b.steps());
    let mut names: Vec<String> = Vec::new();
    for step in sa.iter().chain(&sb) {
        if step.kind != StepKind::Report && !names.contains(&step.name) {
            names.push(step.name.clone());
        }
    }
    let cell = |steps: &[Step], name: &str| -> (String, Tone) {
        match steps.iter().find(|step| step.name == name) {
            None => ("not reached".into(), Tone::Plain),
            Some(step) => {
                let note = if step.note.is_empty() {
                    match (step.kind, step.runs) {
                        (StepKind::Agent, 1) => "once".to_owned(),
                        (StepKind::Agent, n) => format!("ran {}", times(n)),
                        (_, _) if step.mark == Mark::Done => "passed".to_owned(),
                        _ => String::new(),
                    }
                } else {
                    step.note.clone()
                };
                let text = match (note.is_empty(), step.cost > 0.) {
                    (false, true) => format!("{note} · {}", money(step.cost)),
                    (false, false) => note,
                    (true, true) => money(step.cost),
                    (true, false) => String::new(),
                };
                (text, if step.mark == Mark::Failed { Tone::Bad } else { Tone::Plain })
            }
        }
    };
    names
        .into_iter()
        .map(|name| {
            let (a_text, a_tone) = cell(&sa, &name);
            let (b_text, b_tone) = cell(&sb, &name);
            let shape = |steps: &[Step]| steps.iter().find(|step| step.name == name).map(|step| (step.runs, step.questions, step.mark));
            CompareRow { differs: shape(&sa) != shape(&sb) || a_tone != b_tone, name, a: a_text, a_tone, b: b_text, b_tone }
        })
        .collect()
}

/// Compare's last line: what the extra work in `a` came from.
pub fn compare_note(a: &RunRecord, b: &RunRecord) -> String {
    let (sa, sb) = (a.steps(), b.steps());
    let loops =
        |steps: &[Step]| steps.iter().filter(|step| step.kind == StepKind::Agent).map(|step| step.runs.saturating_sub(1)).sum::<u32>();
    let questions = |steps: &[Step]| steps.iter().map(|step| step.questions).sum::<u32>();
    let (more_loops, more_questions) = (loops(&sa) as i64 - loops(&sb) as i64, questions(&sa) as i64 - questions(&sb) as i64);
    let story = a.story();
    let why = story.split(": ").nth(1).map(|why| why.split('.').next().unwrap_or(why).trim().to_owned());
    let mut cost = Vec::new();
    if more_loops > 0 {
        cost.push(if more_loops == 1 { "one loop".to_owned() } else { format!("{more_loops} loops") });
    }
    if more_questions > 0 {
        cost.push(if more_questions == 1 { "1 extra question".to_owned() } else { format!("{more_questions} extra questions") });
    }
    let delta = a.cost() - b.cost();
    match (why, cost.is_empty()) {
        (Some(why), false) => format!("#{}: {why}; that cost {}.", a.head.number, cost.join(" and ")),
        (None, false) => format!("#{} took {} more than #{}.", a.head.number, cost.join(" and "), b.head.number),
        _ if delta.abs() >= 0.01 => {
            format!("#{} cost {} {} than #{}.", a.head.number, money(delta.abs()), if delta > 0. { "more" } else { "less" }, b.head.number)
        }
        _ => format!("#{} and #{} went the same way.", a.head.number, b.head.number),
    }
}

/// The steps a "Run again from `node`" keeps: those done that started
/// before `node` first started and sent nothing after it (a step reads done
/// a moment after the step it handed to starts; a step still working
/// beside `node` sends its results later and runs again).
pub fn kept_before(run: &RunRecord, node: &str) -> Vec<Step> {
    let steps = run.steps();
    let Some(start) = steps.iter().find(|step| step.node == node).map(|step| step.from) else { return Vec::new() };
    let flow = run.flow();
    let sent_later = |from: &str| {
        run.events.iter().any(|stamped| stamped.t > start && matches!(&stamped.ev, Ev::Wire { wire, .. } if flow.as_ref().and_then(|flow| wire_from(flow, wire)).as_deref() == Some(from)))
    };
    steps
        .into_iter()
        .filter(|step| step.node != node && step.mark == Mark::Done && (step.to <= start || (step.from < start && !sent_later(&step.node))))
        .collect()
}

#[cfg(test)]
mod tests;
