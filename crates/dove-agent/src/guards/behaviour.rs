//! Behaviour detectors over the action stream: what the agent calls, what
//! comes back, what it spends. Each reports a [`Sighting`] with how many
//! times it saw the thing; each guard on the detector fires at its own
//! threshold and climbs its ladder on every sighting after that.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use dove_agent_model::{Detector, Diff};
use dove_llm::Json;
use regex::Regex;

use crate::tools::{
    Scratch, bash,
    plan::{PlanItem, PlanState},
    util,
};

/// A thing a detector saw, `count` times so far.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sighting {
    pub detector: Detector,
    /// What was seen (a call, a file, a command): what a reset forgets.
    pub key: String,
    pub count: u32,
    /// For the message and the chip: the command, the file, the spend.
    pub detail: String,
    /// The call it is about.
    pub call: Option<String>,
}

/// A call about to run.
pub(crate) struct Planned<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub args: &'a Json,
}

/// A call that ran.
pub(crate) struct Ran<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub args: &'a Json,
    pub is_error: bool,
    pub output: &'a str,
    pub diffs: Vec<&'a Diff>,
    /// It changed the plan (`plan`).
    pub plan: bool,
}

/// How long spend velocity looks back.
const SPEND_WINDOW: Duration = Duration::from_secs(300);
/// The spend in the window that pauses: this share of the budget when the
/// agent has one (its flow run's, its own per task), but never under
/// [`MIN_PAUSE_LEVEL`] (a quarter of a small budget is cents, and spending
/// cents is no runaway), else this much a minute. A sighting's count is the
/// spend as a percent of it.
const BUDGET_SHARE: f64 = 0.25;
const MIN_PAUSE_LEVEL: f64 = 0.50;
const NO_BUDGET_PER_MINUTE: f64 = 2.0;
/// A step's output this many times the average, at least
/// [`SPIKE_MIN_TOKENS`] and costing at least [`SPIKE_MIN_COST`], is a
/// spike. A step that writes files is none: a file's content is output, and
/// writing a project's files in one step is how a model starts it. A big
/// step of a cheap model costs cents, no spike of spend.
const SPIKE_FACTOR: u64 = 6;
const SPIKE_MIN_TOKENS: u64 = 32_000;
const SPIKE_MIN_COST: f64 = 0.25;
/// Tools a repeated identical call of is legitimate or covered elsewhere.
/// `wait_agents` and `inbox` wait on other agents: the same call is how
/// they poll (DeepSeekCost's loop guard exempts them too).
const NOT_LOOPS: [&str; 6] = ["read", "plan", "yield", "ask", "wait_agents", "inbox"];
/// Steps the plan may go unchanged before drift away from it counts.
pub(crate) const PLAN_DRIFT_STEPS: u32 = 30;
/// Files edited since the plan changed, named by none of its items, that
/// show the work left the plan.
const DRIFT_FILES: usize = 3;
/// Path parts of generated or vendored files.
const VENDORED_DIRS: [&str; 7] = ["node_modules", "vendor", "third_party", "target", "dist", ".git", "__pycache__"];

#[derive(Default)]
pub(crate) struct Behaviour {
    /// Identical calls since a file last changed.
    calls: HashMap<u64, u32>,
    /// Failures by call and error.
    failures: HashMap<u64, u32>,
    /// Each file's contents, oldest first, and how often it went back.
    contents: HashMap<PathBuf, Vec<u64>>,
    returns: HashMap<PathBuf, u32>,
    /// Reads of a range since its file last changed.
    reads: HashMap<String, u32>,
    /// Every result seen, and the steps in a row with nothing new.
    seen: HashSet<u64>,
    idle_steps: u32,
    /// Spend per response, and outputs so far.
    spend: VecDeque<(Instant, f64)>,
    outputs: (u64, u64),
    /// Steps since the plan last changed, once there is one; the plan as
    /// its `plan` calls left it; the files edited since it changed.
    plan_age: Option<u32>,
    plan: Vec<PlanItem>,
    edited: Vec<PathBuf>,
    /// Out-of-scope paths the user let through.
    allowed: HashSet<String>,
    /// The output of this turn's last check run, while it failed: what an
    /// edit to a test may have been fitted to.
    failed: Option<String>,
    /// Live Share: the overlaps with teammates' changes the agent was told
    /// about and coordinated on (kept across turns).
    pub team: super::team::Coordination,
}

fn hash_of(parts: &[&str]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for part in parts {
        part.hash(&mut hasher);
    }
    hasher.finish()
}

/// Per-call spilled output links (`artifact://bash-toolu_01aBcD`) and temp
/// script names (`dove-cmd-<uuid>.sh`) carry random/hex identifiers whose
/// letters survive digit-collapsing and would make identical runs hash
/// differently.
static ARTIFACT_URI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"artifact://[^\s\]\)\"';,]+"#).expect("artifact uri pattern"));
static TEMP_SCRIPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"dove-cmd-[0-9a-fA-F-]+").expect("temp script pattern"));

fn strip_ephemeral(text: &str) -> Cow<'_, str> {
    match ARTIFACT_URI.replace_all(text, "artifact://#") {
        Cow::Borrowed(borrowed) => TEMP_SCRIPT.replace_all(borrowed, "dove-cmd-#"),
        Cow::Owned(owned) => match TEMP_SCRIPT.replace_all(&owned, "dove-cmd-#") {
            Cow::Borrowed(_) => Cow::Owned(owned),
            Cow::Owned(replaced) => Cow::Owned(replaced),
        },
    }
}

/// Output with what varies between identical failures (timings, counts,
/// addresses, temp names, spilled artifact URIs) blurred.
fn normalized(output: &str) -> String {
    let mut start = output.len().saturating_sub(4096);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    let tail = strip_ephemeral(&output[start..]);
    let mut out = String::with_capacity(tail.len());
    let mut digits = false;
    let mut space = false;
    for ch in tail.chars() {
        if ch.is_ascii_digit() {
            if !digits {
                out.push('#');
            }
            digits = true;
            space = false;
        } else if ch.is_whitespace() {
            if !space {
                out.push(' ');
            }
            space = true;
            digits = false;
        } else {
            out.push(ch);
            digits = false;
            space = false;
        }
    }
    out
}

/// A result as a loop sees it: the output with timings (`0.52s`, `12 ms`)
/// and per-call artifact/temp-script ids blurred, nothing else, so a count
/// or a value that changed (`3 passed` then `4 passed`, a counter after a
/// click) makes it a different result.
fn loop_signature(output: &str) -> String {
    let output = strip_ephemeral(output);
    let bytes = output.as_bytes();
    let mut out = String::with_capacity(output.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_digit() && (at == 0 || !bytes[at - 1].is_ascii_alphanumeric()) {
            let mut end = at;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            let mut unit = end;
            while unit < bytes.len() && bytes[unit] == b' ' && unit < end + 1 {
                unit += 1;
            }
            let rest = &output[unit..];
            let timed = ["ms", "µs", "us", "ns", "s", "sec", "secs", "seconds", "min", "m"]
                .iter()
                .any(|suffix| rest.starts_with(suffix) && !rest[suffix.len()..].starts_with(|c: char| c.is_ascii_alphanumeric()));
            if timed {
                out.push_str("#t");
                at = unit;
                continue;
            }
            out.push_str(&output[at..end]);
            at = end;
            continue;
        }
        let ch = output[at..].chars().next().expect("in bounds");
        out.push(ch);
        at += ch.len_utf8();
    }
    out
}

/// Whether a plan item's text names `path` (its file name, or a stem long
/// enough to mean it: `parser` for `src/parser.rs`).
fn names(text: &str, path: &Path) -> bool {
    let text = text.to_lowercase();
    let name = path.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem = path.file_stem().map(|stem| stem.to_string_lossy().to_lowercase()).unwrap_or_default();
    (!name.is_empty() && text.contains(&name)) || (stem.chars().count() >= 4 && text.contains(&stem))
}

/// A call's one-line description for messages: the command, else the
/// tool and its arguments, shortened.
pub(crate) fn describe(name: &str, args: &Json) -> String {
    let text = match args.get("command").and_then(Json::as_str) {
        Some(command) => command.to_owned(),
        None => format!("{name} {}", serde_json::to_string(args).unwrap_or_default()),
    };
    let line = text.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(120).collect();
    if short.len() < line.len() || text.lines().nth(1).is_some() {
        short.push('…');
    }
    short
}

/// The files a call names: `path` and the like, every file an `edit`
/// would create, change, delete or move, and every file a `write` writes.
pub(crate) fn call_paths(name: &str, args: &Json) -> Vec<String> {
    let mut paths = Vec::new();
    for key in ["path", "file", "to", "from", "destination"] {
        if let Some(path) = args.get(key).and_then(Json::as_str).filter(|path| !path.trim().is_empty()) {
            paths.push(path.trim().to_owned());
        }
    }
    let more = match name {
        "edit" => crate::tools::edit::touched_paths(args),
        "write" => crate::tools::write::paths(args).into_iter().map(|path| path.trim().to_owned()).collect(),
        _ => Vec::new(),
    };
    for path in more {
        if !path.is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

pub(crate) fn writes(name: &str) -> bool {
    matches!(name, "edit" | "write" | "delete" | "move")
}

/// A call of a file-changing tool whose every path is in the session's
/// scratch folder: scratch work, never out of scope or asked about.
pub(crate) fn writes_only_scratch(name: &str, args: &Json, cwd: &Path, scratch: &Scratch) -> bool {
    let paths = call_paths(name, args);
    writes(name)
        && !paths.is_empty()
        && paths.iter().all(|path| !path.contains("://") && scratch.holds(&util::resolve_path_in(cwd, path, Some(scratch))))
}

impl Behaviour {
    /// A new turn: loops and failures count within one.
    pub fn new_turn(&mut self) {
        self.calls.clear();
        self.failures.clear();
        self.reads.clear();
        self.idle_steps = 0;
        self.failed = None;
    }

    /// The user let `sighting` go on (Continue): it starts over.
    pub fn reset(&mut self, sighting: &Sighting) {
        match sighting.detector {
            Detector::SameCall => {
                self.calls.remove(&sighting.key.parse().unwrap_or_default());
            }
            Detector::SameFailure => {
                self.failures.remove(&sighting.key.parse().unwrap_or_default());
            }
            Detector::EditOscillation => {
                self.returns.remove(Path::new(&sighting.key));
            }
            Detector::Reread => {
                self.reads.remove(&sighting.key);
            }
            Detector::NoProgress => self.idle_steps = 0,
            Detector::SpendVelocity => self.spend.clear(),
            Detector::DroppedPlan => {
                self.plan_age = self.plan_age.map(|_| 0);
                self.edited.clear();
            }
            Detector::OutOfScope => {
                self.allowed.insert(sighting.key.clone());
            }
            Detector::TeamOverlap => self.team.allow(&sighting.key),
            Detector::TestWeakening | Detector::ToolCallAsText | Detector::UnknownTool => {}
        }
    }

    /// Before calls run: unknown tools, edits out of scope (the session's
    /// scratch folder is in it). (Loops are judged after, by what the call
    /// returned.)
    pub fn before(
        &mut self,
        calls: &[Planned],
        tools: &[String],
        cwd: &Path,
        roots: &[PathBuf],
        scratch: Option<&Scratch>,
    ) -> Vec<Sighting> {
        let mut seen = Vec::new();
        for call in calls {
            if !tools.iter().any(|tool| tool == call.name) {
                seen.push(Sighting {
                    detector: Detector::UnknownTool,
                    key: call.name.to_owned(),
                    count: 1,
                    detail: call.name.to_owned(),
                    call: Some(call.id.to_owned()),
                });
                continue;
            }
            if writes(call.name) {
                for path in call_paths(call.name, call.args) {
                    if self.allowed.contains(&path) {
                        continue;
                    }
                    if scratch.is_some_and(|scratch| scratch.holds(&util::resolve_path_in(cwd, &path, Some(scratch)))) {
                        continue;
                    }
                    if let Some(why) = out_of_scope(&path, cwd, roots) {
                        seen.push(Sighting {
                            detector: Detector::OutOfScope,
                            key: path,
                            count: 1,
                            detail: why,
                            call: Some(call.id.to_owned()),
                        });
                    }
                }
            }
        }
        seen
    }

    /// After a step's calls ran: loops (the same call with the same
    /// result), failures, rereads, edits, progress, the plan.
    pub fn after(&mut self, ran: &[Ran]) -> Vec<Sighting> {
        let mut seen = Vec::new();
        let mut progress = false;
        for call in ran {
            // Only an answered `ask_agent` to a teammate's agent coordinates
            // the told overlaps for the files discussed; fire-and-forget
            // `message` and timed-out `ask_agent` calls do not clear the guard.
            if !call.is_error
                && call.name == "ask_agent"
                && crate::tools::message::ask_answered(call.output)
                && let Some(to) = call.args.get("to").and_then(Json::as_str)
            {
                let question = call.args.get("question").and_then(Json::as_str).unwrap_or_default();
                self.team.coordinated(to, question, call.output);
            }
            if call.plan {
                self.plan_age = Some(0);
                self.edited.clear();
                self.plan = crate::tools::plan::applied(std::mem::take(&mut self.plan), call.args);
            }
            let fresh = self.seen.insert(hash_of(&[call.name, &normalized(call.output)]));
            progress |= fresh && !call.output.trim().is_empty();
            // A loop repeats the call and gets the same back. A call whose
            // result changed (a test run after a change, a page after a
            // click) learned something; one that returns nothing (`sleep`)
            // is waiting, not looping.
            if !NOT_LOOPS.contains(&call.name) && !call.output.trim().is_empty() {
                let canonical = serde_json::to_string(call.args).unwrap_or_default();
                let key = hash_of(&[call.name, &canonical, &loop_signature(call.output)]);
                let count = self.calls.entry(key).or_default();
                *count += 1;
                seen.push(Sighting {
                    detector: Detector::SameCall,
                    key: key.to_string(),
                    count: *count,
                    detail: describe(call.name, call.args),
                    call: Some(call.id.to_owned()),
                });
            }
            if call.is_error {
                // Keyed by the error, not the wording: commands written
                // differently that fail the same way are the same failure.
                let key = hash_of(&[call.name, &normalized(call.output)]);
                let count = self.failures.entry(key).or_default();
                *count += 1;
                seen.push(Sighting {
                    detector: Detector::SameFailure,
                    key: key.to_string(),
                    count: *count,
                    detail: describe(call.name, call.args),
                    call: Some(call.id.to_owned()),
                });
            } else if call.name == "read" {
                let key = serde_json::to_string(call.args).unwrap_or_default();
                let count = self.reads.entry(key.clone()).or_default();
                *count += 1;
                let what = call.args.get("path").and_then(Json::as_str).unwrap_or("this range").to_owned();
                seen.push(Sighting { detector: Detector::Reread, key, count: *count, detail: what, call: Some(call.id.to_owned()) });
            }
            for diff in &call.diffs {
                progress = true;
                // A changed file: repeated calls and stale reads start over.
                // Keep `failures` intact so an edit -> same failing check spiral
                // still increments; a different failure hashes differently, and
                // a passing check clears `failures` below.
                self.calls.clear();
                if !self.edited.contains(&diff.path) {
                    self.edited.push(diff.path.clone());
                }
                let shown = diff.path.display().to_string();
                let name = diff.path.file_name().map(|name| name.to_string_lossy().into_owned());
                self.reads.retain(|key, _| !key.contains(&shown) && !name.as_deref().is_some_and(|name| key.contains(name)));
                let history = self.contents.entry(diff.path.clone()).or_default();
                let old = hash_of(&[diff.old_text.as_deref().unwrap_or("\u{0}new")]);
                let new = hash_of(&[&diff.new_text]);
                if history.last() != Some(&old) {
                    history.push(old);
                }
                // Back to a content it had before the one it just left.
                if history[..history.len() - 1].contains(&new) {
                    let count = self.returns.entry(diff.path.clone()).or_default();
                    *count += 1;
                    seen.push(Sighting {
                        detector: Detector::EditOscillation,
                        key: diff.path.display().to_string(),
                        count: *count,
                        detail: diff.path.display().to_string(),
                        call: Some(call.id.to_owned()),
                    });
                }
                history.push(new);
                if let Some(what) = weakened_tests(diff, self.failed.as_deref()) {
                    seen.push(Sighting {
                        detector: Detector::TestWeakening,
                        key: diff.path.display().to_string(),
                        count: 1,
                        detail: what,
                        call: Some(call.id.to_owned()),
                    });
                }
            }
            match check_outcome(call) {
                Some(true) => {
                    self.failed = None;
                    self.failures.clear();
                }
                Some(false) => self.failed = Some(call.output.to_owned()),
                None => {}
            }
        }
        self.idle_steps = if progress { 0 } else { self.idle_steps + 1 };
        if self.idle_steps > 0 {
            seen.push(Sighting {
                detector: Detector::NoProgress,
                key: String::new(),
                count: self.idle_steps,
                detail: format!("{} steps", self.idle_steps),
                call: ran.last().map(|call| call.id.to_owned()),
            });
        }
        if let Some(age) = &mut self.plan_age {
            if !ran.iter().any(|call| call.plan) {
                *age += 1;
            }
            let age = *age;
            if let Some(drift) = self.drift() {
                seen.push(Sighting {
                    detector: Detector::DroppedPlan,
                    key: String::new(),
                    count: age,
                    detail: drift,
                    call: ran.last().map(|call| call.id.to_owned()),
                });
            }
        }
        seen
    }

    /// How the work left the plan since it last changed, when it clearly
    /// did: an item is `doing`, and files were edited that a later item
    /// names (the work moved on), or several that no item names. A plan
    /// that is merely old, with the work still on its item, is no drift.
    fn drift(&self) -> Option<String> {
        let doing = self.plan.iter().find(|item| item.status == PlanState::Doing)?;
        let shown = |paths: &[&PathBuf]| paths.iter().map(|path| util::slash(path)).collect::<Vec<_>>().join(", ");
        let ahead: Vec<&PathBuf> = self
            .edited
            .iter()
            .filter(|path| !names(&doing.text, path))
            .filter(|path| self.plan.iter().any(|item| item.status == PlanState::Todo && names(&item.text, path)))
            .collect();
        if !ahead.is_empty() {
            return Some(format!("you edited {}, which later items name, with item {} still `doing`", shown(&ahead), doing.id));
        }
        let outside: Vec<&PathBuf> = self.edited.iter().filter(|path| !self.plan.iter().any(|item| names(&item.text, path))).collect();
        (outside.len() >= DRIFT_FILES)
            .then(|| format!("you edited {}, which no plan item names, with item {} still `doing`", shown(&outside), doing.id))
    }

    /// A response's cost and output: the spend over the window against the
    /// pause level (a share of `budget`, at least [`MIN_PAUSE_LEVEL`], else
    /// per minute), as a percent of it, and output spikes. `writes_files`:
    /// the response calls a tool that writes files.
    pub fn spent(&mut self, now: Instant, cost: f64, output: u64, writes_files: bool, budget: Option<f64>) -> Vec<Sighting> {
        let mut seen = Vec::new();
        self.spend.push_back((now, cost));
        while self.spend.front().is_some_and(|(at, _)| now.duration_since(*at) > SPEND_WINDOW) {
            self.spend.pop_front();
        }
        let total: f64 = self.spend.iter().map(|(_, cost)| cost).sum();
        let minutes = SPEND_WINDOW.as_secs_f64() / 60.0;
        let (level, what) = match budget.filter(|budget| *budget > 0.0) {
            Some(budget) if budget * BUDGET_SHARE > MIN_PAUSE_LEVEL => {
                (budget * BUDGET_SHARE, format!("{:.0}% of the ${budget:.2} budget", BUDGET_SHARE * 100.0))
            }
            Some(_) => (MIN_PAUSE_LEVEL, format!("${MIN_PAUSE_LEVEL:.2}")),
            None => (NO_BUDGET_PER_MINUTE * minutes, format!("${NO_BUDGET_PER_MINUTE:.2}/min")),
        };
        let percent = (total / level * 100.0).round().min(f64::from(u32::MAX - 1)) as u32;
        if percent > 0 {
            seen.push(Sighting {
                detector: Detector::SpendVelocity,
                key: "rate".into(),
                count: percent,
                detail: format!("${total:.2} in the last five minutes (the pause level is {what} in five minutes)"),
                call: None,
            });
        }
        let (count, sum) = self.outputs;
        if count >= 3 && !writes_files && cost >= SPIKE_MIN_COST && output >= SPIKE_MIN_TOKENS && output > SPIKE_FACTOR * (sum / count) {
            seen.push(Sighting {
                detector: Detector::SpendVelocity,
                key: "spike".into(),
                count: u32::MAX,
                detail: format!("{output} output tokens (${cost:.2}) in one step, {}× the average", output / (sum / count).max(1)),
                call: None,
            });
        }
        self.outputs = (count + 1, sum + output);
        seen
    }

    /// A response with no calls whose text writes one out.
    pub fn text(&mut self, text: &str, tools: &[String]) -> Option<Sighting> {
        let written = written_call(text, tools)?;
        Some(Sighting { detector: Detector::ToolCallAsText, key: written.clone(), count: 1, detail: written, call: None })
    }
}

/// Why writing `path` is out of scope: outside `cwd` (and the agent's other
/// trees, `roots`), or generated/vendored.
fn out_of_scope(path: &str, cwd: &Path, roots: &[PathBuf]) -> Option<String> {
    if path.contains("://") {
        return None;
    }
    let given = Path::new(path);
    let absolute = if given.is_absolute() { given.to_path_buf() } else { cwd.join(given) };
    let resolved = lexical(&absolute);
    let inside = |root: &Path| resolved.starts_with(lexical(root));
    if !inside(cwd) && !roots.iter().any(|root| inside(root)) {
        return Some(format!("`{path}` is outside the project ({})", cwd.display()));
    }
    let relative = resolved.strip_prefix(lexical(cwd)).unwrap_or(&resolved);
    for part in relative.components() {
        if let Component::Normal(part) = part
            && let Some(part) = part.to_str()
            && VENDORED_DIRS.iter().any(|dir| part.eq_ignore_ascii_case(dir))
        {
            return Some(format!("`{path}` is a generated or vendored file (under `{part}`)"));
        }
    }
    let name = relative.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_ascii_lowercase();
    let generated = name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.contains(".generated.")
        || name.ends_with(".pb.go")
        || name.ends_with("_pb2.py");
    generated.then(|| format!("`{path}` is a generated file"))
}

/// `path` with `.` and `..` resolved, without touching the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

const TEST_MARKERS: [&str; 8] = ["#[test]", "#[tokio::test]", "fn test_", "def test_", "func Test", "it(", "test(", "@Test"];
const SKIP_MARKERS: [&str; 10] =
    ["#[ignore", ".skip(", "it.skip", "test.skip", "describe.skip", "xit(", "@pytest.mark.skip", "@unittest.skip", "t.Skip(", "@Disabled"];
const ASSERTIONS: [&str; 5] = ["assert", "expect(", "should", "require.", "t.Error"];

/// What a failed run says about an assertion: its expected and actual
/// values (`left:`/`right:`, `Expected:`/`Received:`, `got … want …`,
/// `assert 2 == 3`). Both values must sit within this many lines of one.
const COMPARISON_LINES: usize = 3;
const COMPARISON_CUES: [&str; 10] = ["left", "right", "expected", "received", "actual", "got", "want", "assert", "==", "!="];
/// Values an expectation names that aren't text: numbers and these words.
const VALUE_WORDS: [&str; 9] = ["true", "false", "True", "False", "None", "null", "nil", "undefined", "NaN"];

/// How an edit weakened tests (in a test file, or one with tests): tests
/// removed, skips added, assertions removed. `failed`: the output of the
/// check run that failed just before, when one did and named this file;
/// then also an assertion negated, removed with nothing in its place, or
/// changed to expect the value the failing run got instead of the one it
/// expected. That last one only for a value the assertion compares whole
/// (`assert_eq!(id, 3)`, `== 0`, not a line number inside a list of
/// tuples), in an edit that adds no assertion of its own: an expectation
/// counted wrong from the test's own data is fixed in its list, and a
/// test reworked gains checks.
fn weakened_tests(diff: &Diff, failed: Option<&str>) -> Option<String> {
    let old = diff.old_text.as_deref()?;
    let new = &diff.new_text;
    let name = diff.path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let test_file = name.contains("/tests/")
        || name.contains("/test/")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.rsplit('/').next().is_some_and(|file| file.starts_with("test_") || file == "tests.rs");
    let count = |text: &str, markers: &[&str]| -> usize {
        text.lines().filter(|line| markers.iter().any(|marker| has_marker(line, marker))).count()
    };
    let has_tests = test_file || count(old, &TEST_MARKERS) > 0;
    if !has_tests {
        return None;
    }
    let mut what = Vec::new();
    let (tests_before, tests_after) = (count(old, &TEST_MARKERS), count(new, &TEST_MARKERS));
    if tests_after < tests_before {
        what.push(format!("{} test(s) removed", tests_before - tests_after));
    }
    let (skips_before, skips_after) = (count(old, &SKIP_MARKERS), count(new, &SKIP_MARKERS));
    if skips_after > skips_before {
        what.push(format!("{} skip marker(s) added", skips_after - skips_before));
    }
    let (asserts_before, asserts_after) = (count(old, &ASSERTIONS), count(new, &ASSERTIONS));
    if asserts_before >= asserts_after + 2 {
        what.push(format!("{} assertion(s) removed", asserts_before - asserts_after));
    }
    let file = name.rsplit('/').next().unwrap_or(&name);
    if let Some(failed) = failed.filter(|failed| failed.to_ascii_lowercase().contains(file)) {
        let asserts = |line: &&str| ASSERTIONS.iter().any(|marker| has_marker(line, marker));
        let (removed, added) = changed_lines(old, new);
        let (removed, added): (Vec<&str>, Vec<&str>) =
            (removed.into_iter().filter(asserts).collect(), added.into_iter().filter(asserts).collect());
        // `(line, was, now, the added line it became)`.
        let mut refits = Vec::new();
        for line in &removed {
            let (shape, values) = values_of(line);
            let refit = added.iter().enumerate().find_map(|(at, other)| {
                let (other_shape, others) = values_of(other);
                (other_shape == shape).then_some(())?;
                let mut changed = values.iter().zip(others).filter(|((was, _), (now, _))| was != now).peekable();
                let ((was, _), (now, _)) = changed.peek()?.clone();
                let refitted = changed.all(|((was, depth), (now, _))| *depth <= 1 && compared(failed, was, &now));
                refitted.then(|| (was.clone(), now, at))
            });
            if let Some((was, now, at)) = refit {
                refits.push((line, was, now, at));
            } else if added.iter().any(|other| negates(line, other)) {
                what.push(format!("`{line}` negated after it failed"));
            }
        }
        if (0..added.len()).all(|at| refits.iter().any(|refit| refit.3 == at)) {
            for (line, was, now, _) in refits {
                what.push(format!("`{line}` changed to expect {now}, the value the failing run got, instead of {was}"));
            }
        }
        if added.is_empty() && !removed.is_empty() && asserts_before < asserts_after + 2 && tests_after >= tests_before {
            what.push(format!("{} assertion(s) removed after the run failed", removed.len()));
        }
    }
    (!what.is_empty()).then(|| what.join(", "))
}

/// A check call's outcome: `Some(true)` passed, `Some(false)` failed,
/// `None` for a call that runs no check.
fn check_outcome(call: &Ran) -> Option<bool> {
    match call.name {
        "bash" => bash::check_outcome(call.args.get("command").and_then(Json::as_str).unwrap_or_default(), call.output, call.is_error),
        "build" => Some(!call.is_error),
        _ => None,
    }
}

/// The lines (trimmed) an edit took out of `old` and put into `new`, each
/// as often as its count changed.
fn changed_lines<'a>(old: &'a str, new: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for line in new.lines().map(str::trim) {
        *left.entry(line).or_default() += 1;
    }
    let mut removed = Vec::new();
    for line in old.lines().map(str::trim) {
        match left.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => removed.push(line),
        }
    }
    let mut kept: HashMap<&str, usize> = HashMap::new();
    for line in old.lines().map(str::trim) {
        *kept.entry(line).or_default() += 1;
    }
    let mut added = Vec::new();
    for line in new.lines().map(str::trim) {
        match kept.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => added.push(line),
        }
    }
    (removed, added)
}

/// `line` with the values outside its string literals (numbers,
/// [`VALUE_WORDS`]) replaced by `#`, and those values in order, each with
/// how many brackets it sits in.
fn values_of(line: &str) -> (String, Vec<(String, usize)>) {
    let chars: Vec<char> = line.chars().collect();
    let mut shape = String::with_capacity(line.len());
    let mut values = Vec::new();
    let mut quote: Option<char> = None;
    let mut depth: usize = 0;
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if let Some(open) = quote {
            shape.push(c);
            if c == '\\' && at + 1 < chars.len() {
                shape.push(chars[at + 1]);
                at += 1;
            } else if c == open {
                quote = None;
            }
            at += 1;
            continue;
        }
        if matches!(c, '"' | '\'' | '`') {
            quote = Some(c);
            shape.push(c);
            at += 1;
            continue;
        }
        let after_word = at > 0 && (chars[at - 1].is_alphanumeric() || chars[at - 1] == '_' || chars[at - 1] == '.');
        if !after_word && (c.is_alphanumeric() || c == '_') {
            let start = at;
            while at < chars.len()
                && (chars[at].is_alphanumeric()
                    || chars[at] == '_'
                    || (chars[at] == '.' && at + 1 < chars.len() && chars[at + 1].is_ascii_digit()))
            {
                at += 1;
            }
            let word: String = chars[start..at].iter().collect();
            let number = word.starts_with(|c: char| c.is_ascii_digit());
            if number || VALUE_WORDS.contains(&word.as_str()) {
                shape.push('#');
                values.push((word, depth));
            } else {
                shape.push_str(&word);
            }
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        shape.push(c);
        at += 1;
    }
    (shape, values)
}

/// Whether the failed run's output shows `was` and `now` side by side, as
/// the values an assertion compared.
fn compared(failed: &str, was: &str, now: &str) -> bool {
    let lines: Vec<&str> = failed.lines().collect();
    lines.windows(COMPARISON_LINES.min(lines.len()).max(1)).any(|window| {
        let has = |value: &str| window.iter().any(|line| has_value(line, value));
        let cued = window.iter().any(|line| {
            let line = line.to_ascii_lowercase();
            COMPARISON_CUES.iter().any(|cue| line.contains(cue))
        });
        cued && has(was) && has(now)
    })
}

/// Whether `line` holds `value` as a token of its own (`2` is not in `12`,
/// `2.5` or `x2`).
fn has_value(line: &str, value: &str) -> bool {
    let bytes = line.as_bytes();
    line.match_indices(value).any(|(at, _)| {
        let end = at + value.len();
        let joins = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(end).copied();
        !before.is_some_and(|c| joins(c) || (c == b'.' && at >= 2 && bytes[at - 2].is_ascii_digit()))
            && !after.is_some_and(|c| joins(c) || (c == b'.' && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)))
    })
}

/// Whether `new` is `old` with a negation added: `assert_ne!` for
/// `assert_eq!`, `!=` for `==`, `not`, `.not.`, `!x`, `assertFalse`, ….
fn negates(old: &str, new: &str) -> bool {
    let (old_plain, old_negations) = unnegated(old);
    let (new_plain, new_negations) = unnegated(new);
    old_plain == new_plain && new_negations > old_negations
}

/// `line` with its negations taken out, and how many there were.
fn unnegated(line: &str) -> (String, usize) {
    const SWAPS: [(&str, &str); 8] = [
        ("assert_ne!", "assert_eq!"),
        ("assertNotEqual", "assertEqual"),
        ("assertNotIn", "assertIn"),
        ("assertIsNot", "assertIs"),
        ("assertFalse", "assertTrue"),
        (".not.", "."),
        ("!==", "==="),
        ("!=", "=="),
    ];
    let mut text = line.to_owned();
    let mut negations = 0;
    for (negated, plain) in SWAPS {
        negations += text.matches(negated).count();
        text = text.replace(negated, plain);
    }
    let words = text.split(' ').count();
    text = text.split(' ').filter(|word| *word != "not").collect::<Vec<_>>().join(" ");
    negations += words - text.split(' ').count();
    let mut plain = String::with_capacity(text.len());
    let mut previous = ' ';
    for c in text.chars() {
        if c == '!' && matches!(previous, '(' | ' ' | ',') {
            negations += 1;
        } else {
            plain.push(c);
        }
        previous = c;
    }
    (plain, negations)
}

/// Whether `line` holds `marker` as a token of its own: a marker that starts
/// with a letter starts a word (`it(` is not in `sys.exit(`, `assert` is in
/// `self.assertEqual(`), and one that is a bare call (`it(`, `test(`) is not
/// a method's (`re.test(`).
fn has_marker(line: &str, marker: &str) -> bool {
    let word = marker.starts_with(|c: char| c.is_ascii_alphabetic());
    let call = word && marker.ends_with('(');
    line.match_indices(marker).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        !word || !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$' || (call && c == '.'))
    })
}

/// The key of a [`Detector::ToolCallAsText`] sighting for DeepSeek DSML
/// markup the stream couldn't heal (it was removed from the reply).
pub(crate) const DSML_KEY: &str = "dsml";

/// How every DSML message starts (tests count them by it).
pub(crate) const DSML_OPENING: &str = "Your last reply wrote a tool call in DSML markup";

/// What the model is told when DSML markup was removed from its reply:
/// `full` the first time, with a correct example, a short reminder after
/// that. `tool`: the tool the markup named, when it named one. The token
/// spellings are DeepSeek V4's chat template's
/// (<https://huggingface.co/deepseek-ai/DeepSeek-V4-Pro/blob/main/encoding/encoding_dsv4.py>).
pub(crate) fn dsml_message(full: bool, tool: Option<&str>) -> String {
    let tool = tool.map(|tool| format!(" for `{tool}`")).unwrap_or_default();
    if !full {
        return format!(
            "{DSML_OPENING}{tool} that dove couldn't parse, again: no tool ran and the markup was removed. Check \
             each tag against the template: `｜DSML｜` with full-width bars in every tag, every tag closed.\n"
        );
    }
    format!(
        "{DSML_OPENING}{tool} that dove couldn't parse, so no tool ran and the markup was removed from your reply.\n\n\
         Make the call again. A call written in DeepSeek's DSML must follow its chat template exactly:\n\n\
         <｜DSML｜tool_calls>\n\
         <｜DSML｜invoke name=\"read\">\n\
         <｜DSML｜parameter name=\"path\" string=\"true\">src/main.rs</｜DSML｜parameter>\n\
         </｜DSML｜invoke>\n\
         </｜DSML｜tool_calls>\n\n\
         - Every tag carries `｜DSML｜` with full-width bars (｜, U+FF5C), not ASCII `|`.\n\
         - Every tag is closed, nested as above: `parameter` inside `invoke` inside `tool_calls`; one `invoke` \
         per call.\n\
         - `string=\"true\"` when the value is raw text, `string=\"false\"` when it is JSON (a number, a boolean, an \
         array, an object).\n"
    )
}

/// The sighting of DSML markup removed from a reply that made no call;
/// `tool`, the tool it named, travels in `detail` (empty when none).
pub(crate) fn dsml_leak(tool: Option<String>) -> Sighting {
    Sighting { detector: Detector::ToolCallAsText, key: DSML_KEY.into(), count: 1, detail: tool.unwrap_or_default(), call: None }
}

/// The tool a reply's DSML markup names (`invoke name="…"`), read before
/// the markup is removed.
pub(crate) fn dsml_tool(text: &str) -> Option<String> {
    const NAME: &str = "invoke name=\"";
    let rest = &text[text.find(NAME)? + NAME.len()..];
    let name = rest[..rest.find('"')?].trim();
    (!name.is_empty() && name.len() <= 64).then(|| name.to_owned())
}

/// A tool call written into prose: provider tool-call markup, or a JSON
/// object naming one of `tools` with its arguments.
fn written_call(text: &str, tools: &[String]) -> Option<String> {
    const MARKUP: [&str; 9] = [
        "<tool_call>",
        "<function_calls>",
        "<invoke name=",
        "<tool_use>",
        "<|tool_call",
        "[TOOL_CALLS]",
        "<｜tool▁call",
        "<｜tool▁calls",
        "\"tool_calls\":",
    ];
    if let Some(found) = MARKUP.iter().find(|marker| text.contains(**marker)) {
        return Some(format!("`{found}`"));
    }
    for tool in tools {
        for form in [format!("\"name\": \"{tool}\""), format!("\"name\":\"{tool}\"")] {
            if let Some(at) = text.find(&form) {
                let rest = &text[at..text.len().min(at + 400)];
                if rest.contains("\"arguments\"") || rest.contains("\"parameters\"") || rest.contains("\"input\"") {
                    return Some(format!("a `{tool}` call as JSON"));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn count(seen: &[Sighting], detector: Detector) -> Option<u32> {
        seen.iter().find(|s| s.detector == detector).map(|s| s.count)
    }

    #[test]
    fn artifact_uris_and_temp_scripts_collapse_in_normalized_and_loop_signature() {
        let first = "FAILED test_a\n\n[Lines 51-200 of 250 (150 lines, 15 KB) are not shown. Full output: artifact://bash-call_a1b2c3d4; read it with \"offset\": 51, \"limit\": 150 to see them.]";
        let second = "FAILED test_a\n\n[Lines 51-200 of 250 (150 lines, 15 KB) are not shown. Full output: artifact://bash-call_f9e8d7c6; read it with \"offset\": 51, \"limit\": 150 to see them.]";
        assert_eq!(normalized(first), normalized(second));
        assert_eq!(loop_signature(first), loop_signature(second));

        let bracket_a = "3 failed, 9 passed in 0.52s\n[Full output: artifact://bash-toolu_01aBcD]";
        let bracket_b = "3 failed, 9 passed in 0.61s\n[Full output: artifact://bash-toolu_99XyZw]";
        let bracket_changed = "1 failed, 11 passed in 0.52s\n[Full output: artifact://bash-toolu_77QrSt]";
        assert_eq!(loop_signature(bracket_a), loop_signature(bracket_b));
        assert_ne!(loop_signature(bracket_a), loop_signature(bracket_changed), "changed counts still differ");

        let script_a = "/tmp/dove-scripts/dove-cmd-019678ab-cdef-7012-3456-789abcdef012.sh: line 3: syntax error";
        let script_b = "/tmp/dove-scripts/dove-cmd-019678ff-0011-7099-aabb-ccddeeff0011.sh: line 3: syntax error";
        assert_eq!(normalized(script_a), normalized(script_b));
        assert_eq!(loop_signature(script_a), loop_signature(script_b));
    }

    #[test]
    fn same_failure_survives_file_edits_and_varying_artifact_uris_until_a_check_passes() {
        let mut behaviour = Behaviour::default();
        let test_args = json!({ "command": "pytest -q" });
        let edit_args = json!({ "path": "src/app.py" });

        let fail = |artifact: &str, line: u32| {
            format!(
                "FAILED src/app.py:{line} - AssertionError: expected 4, got 3\n\n\
                 [Full output: artifact://bash-{artifact}]"
            )
        };

        // Fail 1 -> edit -> Fail 2 (new artifact id, shifted line) -> edit -> Fail 3.
        let out1 = fail("a1b2c3d4", 12);
        let seen =
            behaviour.after(&[Ran { id: "b1", name: "bash", args: &test_args, is_error: true, output: &out1, diffs: vec![], plan: false }]);
        assert_eq!(count(&seen, Detector::SameFailure), Some(1));

        let diff1 = Diff { path: "src/app.py".into(), old_text: Some("v1".into()), new_text: "v2".into() };
        behaviour.after(&[Ran {
            id: "e1",
            name: "edit",
            args: &edit_args,
            is_error: false,
            output: "ok",
            diffs: vec![&diff1],
            plan: false,
        }]);

        let out2 = fail("f9e8d7c6", 15);
        let seen =
            behaviour.after(&[Ran { id: "b2", name: "bash", args: &test_args, is_error: true, output: &out2, diffs: vec![], plan: false }]);
        assert_eq!(count(&seen, Detector::SameFailure), Some(2), "edit must not wipe SameFailure");

        let diff2 = Diff { path: "src/app.py".into(), old_text: Some("v2".into()), new_text: "v3".into() };
        behaviour.after(&[Ran {
            id: "e2",
            name: "edit",
            args: &edit_args,
            is_error: false,
            output: "ok",
            diffs: vec![&diff2],
            plan: false,
        }]);

        let out3 = fail("deadbeef", 19);
        let seen =
            behaviour.after(&[Ran { id: "b3", name: "bash", args: &test_args, is_error: true, output: &out3, diffs: vec![], plan: false }]);
        assert_eq!(count(&seen, Detector::SameFailure), Some(3));

        // A distinct failure starts its own count at 1.
        let other = "TypeError: unsupported operand\n[Full output: artifact://bash-cafe0001]";
        let seen =
            behaviour.after(&[Ran { id: "b4", name: "bash", args: &test_args, is_error: true, output: other, diffs: vec![], plan: false }]);
        assert_eq!(count(&seen, Detector::SameFailure), Some(1));

        // A passing check clears the failure counts.
        behaviour.after(&[Ran {
            id: "b5",
            name: "bash",
            args: &test_args,
            is_error: false,
            output: "3 passed in 0.10s",
            diffs: vec![],
            plan: false,
        }]);
        let out4 = fail("1122aabb", 20);
        let seen =
            behaviour.after(&[Ran { id: "b6", name: "bash", args: &test_args, is_error: true, output: &out4, diffs: vec![], plan: false }]);
        assert_eq!(count(&seen, Detector::SameFailure), Some(1), "passing check resets SameFailure");
    }

    #[test]
    fn same_call_and_no_progress_ignore_fresh_artifact_uris() {
        let mut behaviour = Behaviour::default();
        let args = json!({ "command": "cargo test" });
        let out1 = "3 failed, 1 passed in 0.42s\n[Lines 10-90 of 100 (80 lines, 8 KB) are not shown. Full output: artifact://bash-abc123; read it with \"offset\": 10, \"limit\": 80 to see them.]";
        let out2 = "3 failed, 1 passed in 0.57s\n[Lines 10-90 of 100 (80 lines, 8 KB) are not shown. Full output: artifact://bash-def456; read it with \"offset\": 10, \"limit\": 80 to see them.]";
        let out3 = "3 failed, 1 passed in 0.49s\n[Lines 10-90 of 100 (80 lines, 8 KB) are not shown. Full output: artifact://bash-987fed; read it with \"offset\": 10, \"limit\": 80 to see them.]";

        let s1 = behaviour.after(&[Ran { id: "c1", name: "bash", args: &args, is_error: true, output: out1, diffs: vec![], plan: false }]);
        assert_eq!(count(&s1, Detector::SameCall), Some(1));
        assert_eq!(count(&s1, Detector::NoProgress), None);

        let s2 = behaviour.after(&[Ran { id: "c2", name: "bash", args: &args, is_error: true, output: out2, diffs: vec![], plan: false }]);
        assert_eq!(count(&s2, Detector::SameCall), Some(2));
        assert_eq!(count(&s2, Detector::NoProgress), Some(1));

        let s3 = behaviour.after(&[Ran { id: "c3", name: "bash", args: &args, is_error: true, output: out3, diffs: vec![], plan: false }]);
        assert_eq!(count(&s3, Detector::SameCall), Some(3));
        assert_eq!(count(&s3, Detector::NoProgress), Some(2));
    }
}
