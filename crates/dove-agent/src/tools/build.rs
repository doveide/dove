//! `build`: the project's build, check or test, with structured results.
//! Errors and warnings come back as `file:line:col: message` (deduplicated,
//! capped), failing tests by name with their assertion message and where
//! they failed, and the raw tail of the output when nothing could be parsed.
//!
//! The project is the nearest folder up from `path` that `dove_build`
//! recognises (Cargo, CMake, ninja, make, go, package.json scripts), or for
//! test one a `dove_tests` runner serves without a build system (pytest's
//! configuration or `tests` folder, .NET test projects). Build and check run
//! its [`dove_build::Plan`]; test goes through `dove_tests` (libtest, CTest,
//! go test, vitest, jest, `node --test`, pytest, dotnet), after a build for
//! CMake (CTest runs what is built), else the build system's own test
//! command. `command` runs a command of the model's
//! instead, read by the parser of the tool it names. The whole output goes
//! to a log file under the session's artifacts.
//!
//! The embedding app may watch runs ([`BuildWatch`]): dove picks the
//! configuration selected in its run configuration menu and shows the run
//! in its Build pane and the diagnostics in Problems.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dove_agent_model::{BuildCard, BuildJob, BuildState, CardDiagnostic, Place, Severity as CardSeverity, TestFailure, ToolCard};
use dove_build::{BuildEvent, Diagnostic, Job, Plan, Scope, Severity, Step};
use dove_llm::{Json, ToolSpec};
use dove_tests::{Outcome, TestEvent, TestResult};
use serde_json::json;

use super::{
    Tier, Tool, ToolCx, ToolOutput, ToolTier,
    bash::{ShellKind, shell},
    util,
};

const DEFAULT_TIMEOUT_SECS: u64 = 900;
const MAX_TIMEOUT_SECS: u64 = 3600;
const MAX_ERRORS: usize = 30;
const MAX_WARNINGS: usize = 20;
const MAX_FAILURES: usize = 30;
/// Lines of a failing test's output shown when it has no message.
const FAILURE_OUTPUT_LINES: usize = 6;
/// Plain output lines kept for the raw tail.
const TAIL_LINES: usize = 40;
const MESSAGE_CHARS: usize = 400;
const POLL: Duration = Duration::from_millis(25);
/// Failing tests and diagnostics a card lists (its counts are whole).
const CARD_FAILURES: usize = 8;
const CARD_DIAGNOSTICS: usize = 8;
/// Lines of a failure's message a card shows.
const CARD_MESSAGE_LINES: usize = 3;
/// How often a running build's card updates at most.
const CARD_EVERY: Duration = Duration::from_millis(250);

const DESCRIPTION: &str = "Build, check or test the project (Cargo, CMake, ninja, make, go, npm scripts; tests through \
libtest, CTest, vitest, jest, node --test, pytest, go test) and get structured results: errors/warnings as \
file:line:col, failing tests with their assertion messages; raw output tail when unparsed. `op`: build, check or test. \
`path`: a folder in the project (default cwd). `filter`: run only tests whose name contains it. `command`: run this \
instead of the detected one. `timeout` s, default 900.";

/// The embedding app's view of builds (dove's Build pane and Problems).
pub trait BuildWatch: Send + Sync {
    /// The configuration to build the project in `root` with (the one the
    /// user selected).
    fn scope(&self, _root: &Path) -> Scope {
        Scope::default()
    }

    /// A run of `job` in `root` starts; where its events go, if the app
    /// shows them.
    fn started(&self, job: Job, root: &Path, command: &str) -> Option<BuildMirror>;
}

impl std::fmt::Debug for dyn BuildWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BuildWatch")
    }
}

/// Where a watched run's events go, and how the app stops it.
pub struct BuildMirror {
    pub events: smol::channel::Sender<BuildEvent>,
    /// Set by the app (its Stop button): the run is killed.
    pub stop: Arc<AtomicBool>,
}

pub struct BuildTool {
    watch: Option<Arc<dyn BuildWatch>>,
}

impl BuildTool {
    pub fn new(watch: Option<Arc<dyn BuildWatch>>) -> Self {
        Self { watch }
    }
}

impl Tool for BuildTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "build".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": { "enum": ["build", "check", "test"] },
                    "path": { "type": "string" },
                    "filter": { "type": "string" },
                    "command": { "type": "string" },
                    "timeout": { "type": "number" }
                },
                "required": ["op"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Exec, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let job = match util::str_arg(&args, "op") {
            Some("build") => Job::Build,
            Some("check") => Job::Check,
            Some("test") => Job::Test,
            Some(other) => return util::err(format!("Unknown op `{other}`: build, check or test.")),
            None => return util::err("`op` is required: build, check or test."),
        };
        let start = util::str_arg(&args, "path")
            .filter(|path| !path.trim().is_empty())
            .map_or_else(|| cx.cwd.to_path_buf(), |path| util::resolve_path(cx.cwd, path));
        if !start.exists() {
            return util::err(format!("No such folder: {}", util::display_path(cx.cwd, &start)));
        }
        let timeout = util::num_arg(&args, "timeout")
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .map_or(DEFAULT_TIMEOUT_SECS, |secs| (secs.ceil() as u64).clamp(1, MAX_TIMEOUT_SECS));
        let filter = util::str_arg(&args, "filter").map(str::trim).filter(|filter| !filter.is_empty());
        let mut run = Run::new(cx, job, Instant::now() + Duration::from_secs(timeout), timeout, self.watch.clone());

        if let Some(command) = util::str_arg(&args, "command").filter(|command| !command.trim().is_empty()) {
            let cwd = if start.is_dir() { start } else { start.parent().map_or_else(|| cx.cwd.to_path_buf(), Path::to_path_buf) };
            let (plan, _script) = custom_plan(job, command, &cwd, cx.env, Some(cx.artifacts_dir));
            run.plan(plan, &cwd);
            return run.finish(cx);
        }

        let project = match find_project(&start, job) {
            Some(Found::Build(project)) => project,
            Some(Found::Tests(tests)) => {
                run.tests(&tests, filter);
                return run.finish(cx);
            }
            None => {
                let tests = if job == Job::Test { ", pytest configuration or a tests folder with test_*.py files" } else { "" };
                return util::err(format!(
                    "No build system found in {} or above it: dove looks for Cargo.toml, CMakeLists.txt, build.ninja, a \
                     Makefile, go.mod or package.json scripts{tests}. Pass `command` to run one yourself.",
                    util::display_path(cx.cwd, &start)
                ));
            }
        };
        let scope = self.watch.as_ref().map(|watch| watch.scope(&project.root)).unwrap_or_default();
        if job != Job::Test {
            match project.plan_in(job, &scope) {
                Ok(plan) => {
                    run.plan(with_env(plan, cx.env), &project.root);
                }
                Err(message) => return util::err(format!("Can't {} {}: {message}", job.label().to_lowercase(), project.label())),
            }
            return run.finish(cx);
        }

        // CTest runs what the build made: build (and configure) first.
        let cmake = matches!(project.system, dove_build::System::CMake { .. });
        if cmake {
            match project.plan_in(Job::Build, &scope) {
                Ok(plan) => {
                    if !run.plan(with_env(plan, cx.env), &project.root) {
                        return run.finish(cx);
                    }
                }
                Err(message) => return util::err(format!("Can't build {}: {message}", project.label())),
            }
        }
        match test_project(&project.root) {
            Some(tests) => {
                run.tests(&tests, filter);
            }
            None if cmake => {
                run.note("No CTest tests: the project has no enable_testing()/add_test(), or CMake isn't configured.".into());
            }
            None => match project.plan_in(Job::Test, &scope) {
                Ok(mut plan) => {
                    if let Some(filter) = filter {
                        add_filter(&mut plan, filter);
                    }
                    run.plan(with_env(plan, cx.env), &project.root);
                }
                Err(message) => return util::err(format!("Can't test {}: {message}", project.label())),
            },
        }
        run.finish(cx)
    }
}

/// What runs a job: a build system, or for tests a test runner's project
/// that has none (pytest, dotnet).
enum Found {
    Build(dove_build::Project),
    Tests(dove_tests::Project),
}

/// The nearest folder at or above `start` with a build system, or for
/// [`Job::Test`] tests a runner serves.
fn find_project(start: &Path, job: Job) -> Option<Found> {
    let start = if start.is_file() { start.parent()? } else { start };
    start.ancestors().find_map(|dir| {
        if let Some(project) = dove_build::detect(dir) {
            return Some(Found::Build(project));
        }
        if job != Job::Test {
            return None;
        }
        let dirs = [dir.to_path_buf()];
        dove_tests::all().into_iter().find_map(|runner| runner.detect(&dirs).into_iter().next()).map(Found::Tests)
    })
}

/// The `dove_tests` project of `root`: the one in `root` itself, else the
/// first below it.
fn test_project(root: &Path) -> Option<dove_tests::Project> {
    let projects = dove_tests::detect(root, None);
    let here = projects.iter().position(|project| same_dir(&project.root, root));
    let ix = here.or((!projects.is_empty()).then_some(0))?;
    projects.into_iter().nth(ix)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    a == b || canonical(a) == canonical(b)
}

fn with_env(mut plan: Plan, env: &[(String, String)]) -> Plan {
    for step in &mut plan.steps {
        step.env.extend(env.iter().cloned());
    }
    plan
}

/// A test filter on the build system's own test command (no `dove_tests`
/// runner served it): go's `-run`, else arguments to the test script.
fn add_filter(plan: &mut Plan, filter: &str) {
    let Some(step) = plan.steps.last_mut() else {
        return;
    };
    match step.tool {
        dove_build::Tool::GoTest => step.args.extend(["-run".to_owned(), filter.to_owned()]),
        dove_build::Tool::Node => step.args.extend(["--".to_owned(), filter.to_owned()]),
        _ => step.args.push(filter.to_owned()),
    }
    step.display = format!("{} {filter}", step.display);
}

/// `command` through the bash tool's shell, read by the parser of the tool
/// it starts with; cargo gets its JSON diagnostics.
fn custom_plan(
    job: Job,
    command: &str,
    cwd: &Path,
    env: &[(String, String)],
    script_dir: Option<&Path>,
) -> (Plan, Option<super::bash::ScriptFile>) {
    let first = command.split_whitespace().next().unwrap_or_default();
    let program = Path::new(first).file_stem().map(|stem| stem.to_string_lossy().to_lowercase()).unwrap_or_default();
    let tool = match program.as_str() {
        "cargo" => dove_build::Tool::Cargo,
        "go" => dove_build::Tool::Go,
        "npm" | "pnpm" | "yarn" | "bun" | "npx" | "node" | "tsc" | "eslint" => dove_build::Tool::Node,
        _ => dove_build::Tool::CFamily,
    };
    let mut line = command.trim().to_owned();
    let cargo_verb = command.split_whitespace().nth(1).unwrap_or_default();
    if tool == dove_build::Tool::Cargo
        && matches!(cargo_verb, "build" | "check" | "test" | "clippy" | "b" | "c" | "t")
        && !command.contains("--message-format")
    {
        // Before a `--` that hands the rest to the test binary.
        let flag = " --message-format=json-diagnostic-rendered-ansi";
        match line.find(" -- ") {
            Some(at) => line.insert_str(at, flag),
            None => line.push_str(flag),
        }
    }
    let shell = shell();
    let inline_args = |line: String| match shell.kind {
        ShellKind::Bash => vec!["-c".to_owned(), line],
        ShellKind::PowerShell => {
            ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"].into_iter().map(str::to_owned).chain([line]).collect()
        }
    };
    let (args, script) = if shell.needs_script(&line) {
        match shell.script_args_for(&line, script_dir) {
            Some((args, script)) => (args, Some(script)),
            None => (inline_args(line), None),
        }
    } else {
        (inline_args(line), None)
    };
    let step =
        Step { program: shell.program.clone(), args, cwd: cwd.to_path_buf(), display: command.trim().to_owned(), tool, env: env.to_vec() };
    (Plan { job, command: step.display.clone(), steps: vec![step] }, script)
}

/// How a run ended early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    TimedOut,
    Aborted,
    /// Stopped from the app.
    Stopped,
}

/// One tool call's runs and what they reported.
struct Run<'a> {
    job: Job,
    deadline: Instant,
    timeout: u64,
    watch: Option<Arc<dyn BuildWatch>>,
    started: Instant,
    commands: Vec<String>,
    success: bool,
    cut: Option<Cut>,
    diagnostics: Vec<Diagnostic>,
    seen: HashSet<(Option<PathBuf>, u32, u32, Severity, String)>,
    /// Test names by id, from discovery and the run.
    names: HashMap<String, (String, Option<dove_tests::Location>)>,
    /// One per test: a runner may report a test again with more detail
    /// (pytest's verbose line, then its summary, then its JUnit report).
    results: Vec<TestResult>,
    /// Where each test's result is in `results`, by id.
    result_ix: HashMap<String, usize>,
    tail: VecDeque<String>,
    lines: usize,
    notes: Vec<String>,
    log: Option<File>,
    log_path: PathBuf,
    abort: &'a dove_llm::AbortSignal,
    env: &'a [(String, String)],
    card: &'a (dyn Fn(ToolCard) + Sync),
    /// When the running card last went out, and what it had counted.
    carded: Option<(Instant, usize)>,
    /// The app shows a run (its Build pane and Problems).
    watched: bool,
    /// The `dove_tests` project the tests ran in, by key.
    tests: Option<String>,
}

impl<'a> Run<'a> {
    fn new(cx: &ToolCx<'a>, job: Job, deadline: Instant, timeout: u64, watch: Option<Arc<dyn BuildWatch>>) -> Self {
        let _ = std::fs::create_dir_all(cx.artifacts_dir);
        let id: String = cx.call_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let log_path = cx.artifacts_dir.join(format!("build-{id}.log"));
        Self {
            job,
            deadline,
            timeout,
            watch,
            started: Instant::now(),
            commands: Vec::new(),
            success: true,
            cut: None,
            diagnostics: Vec::new(),
            seen: HashSet::new(),
            names: HashMap::new(),
            results: Vec::new(),
            result_ix: HashMap::new(),
            tail: VecDeque::new(),
            lines: 0,
            notes: Vec::new(),
            log: File::create(&log_path).ok(),
            log_path,
            abort: cx.abort,
            env: cx.env,
            card: cx.card,
            carded: None,
            watched: false,
            tests: None,
        }
    }

    fn note(&mut self, note: String) {
        self.notes.push(note);
    }

    /// A test's result; a later one for the same test replaces it.
    fn finished(&mut self, result: TestResult) {
        match self.result_ix.get(&result.id) {
            Some(&ix) => self.results[ix] = result,
            None => {
                self.result_ix.insert(result.id.clone(), self.results.len());
                self.results.push(result);
            }
        }
    }

    fn line(&mut self, line: &str) {
        let plain = dove_build::ansi::strip(line);
        if let Some(log) = self.log.as_mut() {
            let _ = writeln!(log, "{plain}");
        }
        self.lines += 1;
        self.tail.push_back(plain.into_owned());
        if self.tail.len() > TAIL_LINES {
            self.tail.pop_front();
        }
    }

    fn diagnostic(&mut self, diagnostic: Diagnostic) {
        let key = (diagnostic.path.clone(), diagnostic.line, diagnostic.col, diagnostic.severity, diagnostic.message.clone());
        if self.seen.insert(key) {
            self.diagnostics.push(diagnostic);
        }
    }

    /// Why to stop waiting, if anything.
    fn cut_now(&self, mirror: Option<&BuildMirror>) -> Option<Cut> {
        if self.abort.is_aborted() {
            Some(Cut::Aborted)
        } else if Instant::now() >= self.deadline {
            Some(Cut::TimedOut)
        } else if mirror.is_some_and(|mirror| mirror.stop.load(Ordering::SeqCst)) {
            Some(Cut::Stopped)
        } else {
            None
        }
    }

    fn mirror(&mut self, job: Job, root: &Path, command: &str) -> Option<BuildMirror> {
        let mirror = self.watch.as_ref().and_then(|watch| watch.started(job, root, command));
        self.watched |= mirror.is_some();
        mirror
    }

    /// Send the running card when something new came in (at most every
    /// [`CARD_EVERY`]), or now when `force`.
    fn stream(&mut self, force: bool) {
        let mark = self.results.len() + self.diagnostics.len();
        let recent = self.carded.is_some_and(|(at, _)| at.elapsed() < CARD_EVERY);
        let same = self.carded.is_some_and(|(_, seen)| seen == mark);
        if !force && (same || recent) {
            return;
        }
        self.carded = Some((Instant::now(), mark));
        (self.card)(self.card_of(BuildState::Running));
    }

    /// The card of the run so far, in `state`.
    fn card_of(&self, state: BuildState) -> ToolCard {
        let count = |outcome| self.results.iter().filter(|result| result.outcome == outcome).count() as u32;
        let failures = self
            .results
            .iter()
            .filter(|result| result.outcome == Outcome::Failed)
            .take(CARD_FAILURES)
            .map(|result| {
                let (name, case_location) = self
                    .names
                    .get(&result.id)
                    .map_or_else(|| (short_id(&result.id).to_owned(), None), |(name, location)| (name.clone(), location.clone()));
                let failure = result.failure.clone().unwrap_or_default();
                let mut message: Vec<String> = failure
                    .message
                    .lines()
                    .map(str::trim_end)
                    .filter(|line| !line.trim().is_empty())
                    .take(CARD_MESSAGE_LINES)
                    .map(|line| util::truncate_chars(line, MESSAGE_CHARS).0.into_owned())
                    .collect();
                if message.is_empty() {
                    let tail = result.output.len().saturating_sub(CARD_MESSAGE_LINES);
                    message.extend(result.output[tail..].iter().map(|line| dove_build::ansi::strip(line).trim_end().to_owned()));
                }
                TestFailure {
                    name,
                    id: result.id.clone(),
                    message: message.join("\n"),
                    expected: failure.expected.map(|value| util::truncate_chars(&value, MESSAGE_CHARS).0.into_owned()),
                    actual: failure.actual.map(|value| util::truncate_chars(&value, MESSAGE_CHARS).0.into_owned()),
                    location: failure.location.or(case_location).map(|location| Place {
                        path: location.path,
                        line: location.line,
                        col: location.col,
                    }),
                }
            })
            .collect();
        let rank = |severity: Severity| match severity {
            Severity::Error => 0,
            Severity::Warning => 1,
            _ => 2,
        };
        let mut shown: Vec<&Diagnostic> = self.diagnostics.iter().filter(|diagnostic| rank(diagnostic.severity) < 2).collect();
        shown.sort_by_key(|diagnostic| rank(diagnostic.severity));
        let diagnostics = shown
            .into_iter()
            .take(CARD_DIAGNOSTICS)
            .map(|diagnostic| CardDiagnostic {
                severity: if diagnostic.severity == Severity::Error { CardSeverity::Error } else { CardSeverity::Warning },
                location: diagnostic.path.clone().map(|path| Place { path, line: diagnostic.line, col: diagnostic.col }),
                message: util::truncate_chars(model_line(&diagnostic.message), MESSAGE_CHARS).0.into_owned(),
            })
            .collect();
        let severity_count =
            |severity: Severity| self.diagnostics.iter().filter(|diagnostic| diagnostic.severity == severity).count() as u32;
        ToolCard::Build(BuildCard {
            job: match self.job {
                Job::Build => BuildJob::Build,
                Job::Check => BuildJob::Check,
                Job::Test => BuildJob::Test,
            },
            command: self.commands.join(" && "),
            state,
            passed: count(Outcome::Passed),
            failed: count(Outcome::Failed),
            skipped: count(Outcome::Skipped),
            failures,
            diagnostics,
            errors: severity_count(Severity::Error),
            warnings: severity_count(Severity::Warning),
            duration: (state != BuildState::Running).then(|| self.started.elapsed().as_secs_f64()),
            watched: self.watched,
            tests: self.tests.clone(),
        })
    }

    /// Run a `dove_build` plan to its end; whether it succeeded.
    fn plan(&mut self, plan: Plan, root: &Path) -> bool {
        self.commands.push(plan.command.clone());
        let mirror = self.mirror(plan.job, root, &plan.command);
        self.stream(true);
        let handle = dove_build::spawn(plan);
        let mut success = false;
        loop {
            match handle.events.try_recv() {
                Ok(event) => {
                    if let Some(mirror) = &mirror {
                        let _ = mirror.events.try_send(event.clone());
                    }
                    match event {
                        BuildEvent::Line(line) => self.line(&line),
                        BuildEvent::Diagnostic(diagnostic) => self.diagnostic(diagnostic),
                        BuildEvent::Finished { success: done, .. } => {
                            success = done;
                            break;
                        }
                        BuildEvent::Started { .. } | BuildEvent::Progress { .. } => {}
                    }
                }
                Err(smol::channel::TryRecvError::Empty) => {
                    if let Some(cut) = self.cut_now(mirror.as_ref()) {
                        handle.stop();
                        self.cut = Some(cut);
                    }
                    self.stream(false);
                    std::thread::sleep(POLL);
                }
                Err(smol::channel::TryRecvError::Closed) => break,
            }
        }
        self.success &= success;
        success && self.cut.is_none()
    }

    /// Run a `dove_tests` project's tests (those whose name contains
    /// `filter`); whether they passed.
    fn tests(&mut self, project: &dove_tests::Project, filter: Option<&str>) -> bool {
        let runner = dove_tests::runner(project.kind);
        let cases;
        let selection = match filter {
            None => dove_tests::Selection::All,
            Some(filter) => {
                let discovery = match runner.discover(project) {
                    Ok(discovery) => discovery,
                    Err(error) => {
                        self.note(format!("Listing the tests failed: {}", error.trim()));
                        self.success = false;
                        return false;
                    }
                };
                for diagnostic in discovery.diagnostics {
                    self.diagnostic(diagnostic);
                }
                let needle = filter.to_lowercase();
                for case in &discovery.cases {
                    self.names.insert(case.id.clone(), (case.name.clone(), case.location.clone()));
                }
                cases = discovery
                    .cases
                    .into_iter()
                    .filter(|case| case.name.to_lowercase().contains(&needle) || case.id.to_lowercase().contains(&needle))
                    .collect::<Vec<_>>();
                if cases.is_empty() {
                    self.note(format!("No test's name contains `{filter}`."));
                    self.success = false;
                    return false;
                }
                dove_tests::Selection::Cases(&cases)
            }
        };
        let plan = match runner.plan(project, selection) {
            Ok(plan) => plan,
            Err(error) => {
                self.note(format!("Can't run the tests: {error}"));
                self.success = false;
                return false;
            }
        };
        let mut plan = plan;
        for step in &mut plan.steps {
            step.env.extend(self.env.iter().cloned());
        }
        let command = plan.steps.first().map(dove_tests::Command::display).unwrap_or_default();
        self.commands.push(command.clone());
        let mirror = self.mirror(Job::Test, &project.root, &command);
        if let Some(mirror) = &mirror {
            let _ = mirror.events.try_send(BuildEvent::Started { command: command.clone() });
        }
        self.tests = Some(project.key());
        self.stream(true);
        let started = Instant::now();
        let handle = dove_tests::spawn(plan);
        let mut success = false;
        loop {
            match handle.events.try_recv() {
                Ok(event) => {
                    let mirrored = match &event {
                        TestEvent::Line(line) => Some(BuildEvent::Line(line.clone())),
                        TestEvent::Diagnostic(diagnostic) => Some(BuildEvent::Diagnostic(diagnostic.clone())),
                        TestEvent::Done { success, .. } => Some(BuildEvent::Finished { success: *success, duration: started.elapsed() }),
                        _ => None,
                    };
                    if let (Some(mirror), Some(event)) = (&mirror, mirrored) {
                        let _ = mirror.events.try_send(event);
                    }
                    match event {
                        TestEvent::Line(line) => self.line(&line),
                        TestEvent::Diagnostic(diagnostic) => self.diagnostic(diagnostic),
                        TestEvent::Discovered(case) => {
                            self.names.insert(case.id, (case.name, case.location));
                        }
                        TestEvent::Finished(result) => self.finished(result),
                        TestEvent::Done { success: done, .. } => {
                            success = done;
                            break;
                        }
                        TestEvent::Plan { .. } | TestEvent::Started { .. } | TestEvent::BuildFailed => {}
                    }
                }
                Err(smol::channel::TryRecvError::Empty) => {
                    if let Some(cut) = self.cut_now(mirror.as_ref()) {
                        handle.stop();
                        self.cut = Some(cut);
                    }
                    self.stream(false);
                    std::thread::sleep(POLL);
                }
                Err(smol::channel::TryRecvError::Closed) => break,
            }
        }
        self.success &= success;
        success && self.cut.is_none()
    }

    /// The result the model reads.
    fn finish(self, cx: &ToolCx) -> ToolOutput {
        let shown = |path: &Option<PathBuf>, line: u32, col: u32| -> String {
            let Some(path) = path else {
                return String::new();
            };
            let mut at = util::display_path(cx.cwd, path);
            if line > 0 {
                at.push_str(&format!(":{line}"));
                if col > 0 {
                    at.push_str(&format!(":{col}"));
                }
            }
            at.push_str(": ");
            at
        };
        let mut out = String::new();
        let command = self.commands.join(" && ");
        let outcome = match self.cut {
            Some(Cut::TimedOut) => format!("timed out after {}s (stopped)", self.timeout),
            Some(Cut::Aborted) => "aborted".to_owned(),
            Some(Cut::Stopped) => "stopped from dove".to_owned(),
            None if self.success => "ok".to_owned(),
            None => "FAILED".to_owned(),
        };
        out.push_str(&format!("{command} — {outcome} in {:.1}s\n", self.started.elapsed().as_secs_f64()));

        let errors: Vec<&Diagnostic> = self.diagnostics.iter().filter(|d| d.severity == Severity::Error).collect();
        let warnings: Vec<&Diagnostic> = self.diagnostics.iter().filter(|d| d.severity == Severity::Warning).collect();
        for (label, list, cap) in [("errors", &errors, MAX_ERRORS), ("warnings", &warnings, MAX_WARNINGS)] {
            if list.is_empty() {
                continue;
            }
            out.push_str(&format!("{label} ({}):\n", list.len()));
            for diagnostic in list.iter().take(cap) {
                let code = diagnostic.code.as_deref().map_or_else(String::new, |code| format!("[{code}]"));
                let (message, _) = util::truncate_chars(model_line(&diagnostic.message), MESSAGE_CHARS);
                out.push_str(&format!(
                    "{}{}{code}: {message}\n",
                    shown(&diagnostic.path, diagnostic.line, diagnostic.col),
                    diagnostic.severity.label()
                ));
                for related in diagnostic.related.iter().take(2) {
                    let (message, _) = util::truncate_chars(model_line(&related.message), MESSAGE_CHARS);
                    out.push_str(&format!(
                        "    {}{}: {message}\n",
                        shown(&related.path, related.line, related.col),
                        related.severity.label()
                    ));
                }
            }
            if list.len() > cap {
                out.push_str(&format!("  … {} more {label} in the log\n", list.len() - cap));
            }
        }

        if !self.results.is_empty() {
            let count = |outcome| self.results.iter().filter(|result| result.outcome == outcome).count();
            let failed: Vec<&TestResult> = self.results.iter().filter(|result| result.outcome == Outcome::Failed).collect();
            out.push_str(&format!(
                "tests: {} passed, {} failed, {} skipped\n",
                count(Outcome::Passed),
                failed.len(),
                count(Outcome::Skipped)
            ));
            if !failed.is_empty() {
                out.push_str(&format!("failing tests ({}):\n", failed.len()));
            }
            for result in failed.iter().take(MAX_FAILURES) {
                let (name, case_location) = self
                    .names
                    .get(&result.id)
                    .map_or_else(|| (short_id(&result.id).to_owned(), None), |(name, location)| (name.clone(), location.clone()));
                let failure = result.failure.clone().unwrap_or_default();
                let location = failure.location.or(case_location);
                let at = location
                    .map(|location| {
                        let at = shown(&Some(location.path), location.line, location.col);
                        format!(" — {}", at.trim_end_matches(": "))
                    })
                    .unwrap_or_default();
                out.push_str(&format!("✗ {name}{at}\n"));
                let mut message: Vec<String> = failure
                    .message
                    .lines()
                    .map(str::trim_end)
                    .filter(|line| !line.trim().is_empty())
                    .take(8)
                    .map(|line| util::truncate_chars(line, MESSAGE_CHARS).0.into_owned())
                    .collect();
                if let Some(expected) = &failure.expected {
                    message.push(format!("expected: {}", util::truncate_chars(expected, MESSAGE_CHARS).0));
                }
                if let Some(actual) = &failure.actual {
                    message.push(format!("actual: {}", util::truncate_chars(actual, MESSAGE_CHARS).0));
                }
                if message.is_empty() {
                    let tail = result.output.len().saturating_sub(FAILURE_OUTPUT_LINES);
                    message.extend(result.output[tail..].iter().map(|line| dove_build::ansi::strip(line).into_owned()));
                }
                for line in message {
                    out.push_str(&format!("    {}\n", line.trim_start()));
                }
            }
            if failed.len() > MAX_FAILURES {
                out.push_str(&format!("  … {} more failing tests in the log\n", failed.len() - MAX_FAILURES));
            }
        }
        for note in &self.notes {
            out.push_str(note);
            out.push('\n');
        }
        let parsed = !errors.is_empty() || self.results.iter().any(|result| result.outcome == Outcome::Failed);
        if (!self.success || self.cut.is_some()) && !parsed && !self.tail.is_empty() {
            out.push_str(&format!("output (last {} of {} lines):\n", self.tail.len(), self.lines));
            for line in &self.tail {
                out.push_str(line);
                out.push('\n');
            }
        }
        if self.log.is_some() {
            out.push_str(&format!("log: {} ({} lines)\n", util::slash(&self.log_path), self.lines));
        }
        let failed = !self.success || self.cut.is_some();
        let state = match self.cut {
            Some(Cut::TimedOut) => BuildState::TimedOut,
            Some(Cut::Aborted | Cut::Stopped) => BuildState::Stopped,
            None if self.success => BuildState::Passed,
            None => BuildState::Failed,
        };
        let card = self.card_of(state);
        let mut output = if failed { util::err(out) } else { util::ok(out) };
        output.details.card = Some(card);
        let mut locations: Vec<PathBuf> = Vec::new();
        for path in self.diagnostics.iter().filter_map(|diagnostic| diagnostic.path.clone()) {
            if !locations.contains(&path) {
                locations.push(path);
            }
        }
        output.details.locations = locations;
        output
    }
}

/// The last part of a runner's id (cargo's `package␟target␟path`).
fn short_id(id: &str) -> &str {
    id.rsplit('\u{1f}').next().unwrap_or(id)
}

fn model_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use dove_build::Related;
    use dove_tests::{Failure, Location};

    use super::*;
    use crate::tools::testing::Harness;

    fn diagnostic(path: &Path, line: u32, severity: Severity, message: &str) -> Diagnostic {
        Diagnostic {
            path: Some(path.to_path_buf()),
            line,
            col: 5,
            end: None,
            severity,
            code: Some("E0308".into()),
            message: message.into(),
            source: "rustc",
            related: Vec::new(),
        }
    }

    #[test]
    fn results_list_deduplicated_diagnostics_and_failing_tests() {
        let h = Harness::new();
        let cx = h.cx();
        let mut run = Run::new(&cx, Job::Test, Instant::now() + Duration::from_secs(60), 60, None);
        run.commands.push("cargo test".into());
        let lib = h.path("src/lib.rs");
        let mut error = diagnostic(&lib, 3, Severity::Error, "mismatched types\nexpected `u32`, found `&str`");
        error.related.push(Related {
            path: Some(lib.clone()),
            line: 2,
            col: 1,
            severity: Severity::Help,
            message: "consider parsing it".into(),
        });
        run.diagnostic(error.clone());
        run.diagnostic(error);
        run.diagnostic(diagnostic(&lib, 9, Severity::Warning, "unused variable: `x`"));
        run.names.insert("p\u{1f}lib\u{1f}tests::adds".into(), ("tests::adds".into(), None));
        let mut failed = TestResult::new("p\u{1f}lib\u{1f}tests::adds", Outcome::Failed);
        failed.failure = Some(Failure {
            message: "assertion `left == right` failed".into(),
            expected: Some("5".into()),
            actual: Some("4".into()),
            location: Some(Location::new(&lib, 20, 9)),
        });
        run.results.push(failed);
        run.results.push(TestResult::new("p\u{1f}lib\u{1f}tests::ok", Outcome::Passed));
        let mut quiet = TestResult::new("p\u{1f}lib\u{1f}tests::quiet", Outcome::Failed);
        quiet.output = vec!["one".into(), "Error: \x1b[31mboom\x1b[0m".into()];
        run.results.push(quiet);
        run.success = false;
        let output = run.finish(&cx);
        let text = h.text(&output);
        assert!(output.is_error);
        assert!(text.starts_with("cargo test — FAILED in "), "{text}");
        assert!(
            text.contains("errors (1):\nsrc/lib.rs:3:5: error[E0308]: mismatched types\n    src/lib.rs:2:1: help: consider parsing it\n"),
            "{text}"
        );
        assert!(text.contains("warnings (1):\nsrc/lib.rs:9:5: warning[E0308]: unused variable: `x`\n"), "{text}");
        assert!(text.contains("tests: 1 passed, 2 failed, 0 skipped\n"), "{text}");
        assert!(
            text.contains("✗ tests::adds — src/lib.rs:20:9\n    assertion `left == right` failed\n    expected: 5\n    actual: 4\n"),
            "{text}"
        );
        assert!(text.contains("✗ tests::quiet\n    one\n    Error: boom\n"), "{text}");
        assert!(!text.contains("output (last"), "parsed results need no raw tail: {text}");
        assert_eq!(output.details.locations, std::slice::from_ref(&lib));
        let Some(ToolCard::Build(card)) = &output.details.card else { panic!("no build card: {:?}", output.details.card) };
        assert_eq!((card.job, card.state, card.command.as_str()), (BuildJob::Test, BuildState::Failed, "cargo test"));
        assert_eq!((card.passed, card.failed, card.skipped, card.errors, card.warnings), (1, 2, 0, 1, 1));
        let adds = &card.failures[0];
        assert_eq!((adds.name.as_str(), adds.message.as_str()), ("tests::adds", "assertion `left == right` failed"));
        assert_eq!((adds.expected.as_deref(), adds.actual.as_deref()), (Some("5"), Some("4")));
        assert_eq!(adds.location, Some(Place { path: lib.clone(), line: 20, col: 9 }));
        assert_eq!(card.failures[1].message, "one\nError: boom", "a failure without a message shows its output");
        let severities: Vec<CardSeverity> = card.diagnostics.iter().map(|diagnostic| diagnostic.severity).collect();
        assert_eq!(severities, [CardSeverity::Error, CardSeverity::Warning]);
        assert_eq!(card.diagnostics[0].message, "mismatched types");
        assert!(card.duration.is_some() && !card.watched && card.tests.is_none());
    }

    #[test]
    fn an_unparsed_failure_shows_the_raw_tail() {
        let h = Harness::new();
        let cx = h.cx();
        let mut run = Run::new(&cx, Job::Build, Instant::now() + Duration::from_secs(60), 60, None);
        run.commands.push("make".into());
        for line in ["building", "\x1b[1mmake: *** [all] Error 2\x1b[0m"] {
            run.line(line);
        }
        run.success = false;
        let text = h.text(&run.finish(&cx));
        assert!(text.contains("output (last 2 of 2 lines):\nbuilding\nmake: *** [all] Error 2\n"), "{text}");
        assert!(text.contains("log: "), "{text}");
    }

    #[test]
    fn custom_cargo_commands_get_json_diagnostics_before_the_test_arguments() {
        let (plan, _) = custom_plan(Job::Test, "cargo test -p a -- --nocapture", Path::new("."), &[], None);
        let step = &plan.steps[0];
        assert_eq!(step.tool, dove_build::Tool::Cargo);
        assert!(
            step.args.last().unwrap().starts_with("cargo test -p a --message-format=json-diagnostic-rendered-ansi -- --nocapture"),
            "{:?}",
            step.args
        );
        assert_eq!(step.display, "cargo test -p a -- --nocapture");
        let (npm, _) = custom_plan(Job::Test, "npm test", Path::new("."), &[], None);
        assert_eq!(npm.steps[0].tool, dove_build::Tool::Node);
        let (ninja, _) = custom_plan(Job::Build, "ninja -C build", Path::new("."), &[], None);
        assert_eq!(ninja.steps[0].tool, dove_build::Tool::CFamily);
    }

    #[test]
    fn the_project_is_found_above_the_path() {
        let h = Harness::new();
        h.write_file("Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\n");
        h.write_file("src/deep/x.rs", "");
        let Some(Found::Build(project)) = find_project(&h.path("src/deep"), Job::Build) else { panic!("no build system found") };
        assert_eq!(project.system, dove_build::System::Cargo);
        assert!(same_dir(&project.root, &h.root));
        let tool = BuildTool::new(None);
        let out = h.run(&tool, json!({"op": "lint"}));
        assert!(out.is_error && h.text(&out).contains("Unknown op `lint`"));
    }

    #[test]
    fn python_tests_are_found_without_a_build_system() {
        let h = Harness::new();
        h.write_file("pyproject.toml", "[project]\nname = \"wiki\"\n\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n");
        h.write_file("wiki/app.py", "");
        // The project's virtualenv runs pytest (an empty stand-in: nothing runs).
        h.write_file(".venv/bin/python", "");
        let Some(Found::Tests(tests)) = find_project(&h.path("wiki"), Job::Test) else { panic!("no pytest project found") };
        assert_eq!(tests.kind, dove_tests::Kind::Pytest);
        assert!(same_dir(&tests.root, &h.root));
        assert_eq!(tests.program, h.path(".venv/bin/python"));
        assert_eq!(tests.base_args, ["-m", "pytest"]);
        assert!(find_project(&h.path("wiki"), Job::Build).is_none(), "pytest is no build system");
        let tool = BuildTool::new(None);
        let out = h.run(&tool, json!({"op": "build"}));
        assert!(out.is_error && h.text(&out).contains("No build system found"), "{}", h.text(&out));

        // Only a tests folder.
        let h = Harness::new();
        h.write_file("tests/test_pages.py", "def test_ok():\n    pass\n");
        h.write_file(".venv/bin/python", "");
        let Some(Found::Tests(tests)) = find_project(&h.root, Job::Test) else { panic!("no pytest project found") };
        assert_eq!(tests.kind, dove_tests::Kind::Pytest);
    }

    #[test]
    fn a_test_reported_again_counts_once() {
        let h = Harness::new();
        let cx = h.cx();
        let mut run = Run::new(&cx, Job::Test, Instant::now() + Duration::from_secs(60), 60, None);
        run.commands.push("python -m pytest".into());
        // pytest's verbose line, its summary line, then its JUnit report.
        for _ in 0..3 {
            run.finished(TestResult::new("tests/test_calc.py::test_add", Outcome::Passed));
        }
        run.finished(TestResult::new("tests/test_calc.py::test_sub", Outcome::Passed));
        let mut failed = TestResult::new("tests/test_calc.py::test_sub", Outcome::Failed);
        failed.output = vec!["assert 1 == 2".into()];
        run.finished(failed);
        run.success = false;
        let text = h.text(&run.finish(&cx));
        assert!(text.contains("tests: 1 passed, 1 failed, 0 skipped\n"), "{text}");
    }
}
