//! CTest, in a configured CMake build folder. Discovery reads `ctest -N
//! --show-only=json-v1` (each test's command, properties and the
//! `add_test` call that made it); runs read CTest's progress lines
//! (`3/9 Test #3: divides ....***Failed  0.02 sec`) and the output
//! `--output-on-failure` prints below a failing test, where GoogleTest's
//! failures (`file(42): error: Expected equality…`, `file:42: Failure`)
//! give the expected and actual values.
//!
//! Ids are test names (unique within a build folder).

use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use dove_build::{BuildEvent, Tool};
use regex::Regex;
use serde::Deserialize;

use crate::{
    Command, DebugTarget, Discovery, Failure, Kind, Location, Outcome, OutputParser, Project, RunPlan, Selection, TestCase, TestEvent,
    TestResult, TestRunner,
};

pub struct CTestRunner;

/// Keeps a command line well under Windows' 32K limit.
const MAX_COMMAND_LEN: usize = 24_000;

impl TestRunner for CTestRunner {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::CTest]
    }

    fn detect(&self, dirs: &[PathBuf]) -> Vec<Project> {
        let mut ctest: Option<Option<PathBuf>> = None;
        let mut projects = Vec::new();
        for dir in dirs {
            if !dir.join("CMakeLists.txt").is_file() {
                continue;
            }
            let Some(build) = build_dir(dir) else {
                continue;
            };
            let Some(program) = ctest.get_or_insert_with(find_ctest).clone() else {
                return Vec::new();
            };
            let cache = std::fs::read_to_string(build.join("CMakeCache.txt")).unwrap_or_default();
            let name = cache_value(&cache, "CMAKE_PROJECT_NAME")
                .map(str::to_owned)
                .or_else(|| dir.file_name().map(|name| name.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let mut base_args = vec!["--test-dir".to_owned(), build.to_string_lossy().into_owned()];
            if let Some(configs) = cache_value(&cache, "CMAKE_CONFIGURATION_TYPES") {
                let config = configs.split(';').find(|config| *config == "Debug").or_else(|| configs.split(';').next());
                if let Some(config) = config.filter(|config| !config.is_empty()) {
                    base_args.extend(["-C".to_owned(), config.to_owned()]);
                }
            }
            projects.push(Project {
                kind: Kind::CTest,
                root: dir.clone(),
                name,
                label: Kind::CTest.label(),
                program,
                base_args,
                custom: None,
            });
        }
        projects
    }

    fn discover(&self, project: &Project) -> Result<Discovery, String> {
        let tests = list(project)?;
        let cases = tests.iter().map(|test| case(project, test)).collect();
        Ok(Discovery { cases, ..Discovery::default() })
    }

    fn plan(&self, project: &Project, selection: Selection<'_>) -> Result<RunPlan, String> {
        let cmake = find_cmake(&project.program).ok_or("cmake was not found next to ctest or on PATH, so the tests can't be built")?;
        Ok(run_plan(project, selection, cmake))
    }

    fn debug(&self, project: &Project, case: &TestCase) -> Result<Command, String> {
        let DebugTarget::Native { program, args, cwd, env } = self.debug_target(project, case)? else {
            return Err(format!("{} has no command to debug", case.id));
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command = crate::runners::cargo::native_debugger(&program, &args, &cwd)?;
        command.env = env;
        Ok(command)
    }

    fn debug_target(&self, project: &Project, case: &TestCase) -> Result<DebugTarget, String> {
        let test =
            list(project)?.into_iter().find(|test| test.name == case.id).ok_or_else(|| format!("CTest no longer lists {}", case.id))?;
        native_target(test, &build_of(project))
    }
}

/// Build the project with `cmake` (as the Run view's Test job does), then
/// run `selection` with CTest: the tests run what their sources say now,
/// and a failed build stops the run before stale binaries run.
fn run_plan(project: &Project, selection: Selection<'_>, cmake: PathBuf) -> RunPlan {
    let build = build_of(project);
    let config = project.base_args.iter().position(|arg| arg == "-C").and_then(|at| project.base_args.get(at + 1));
    let compile = dove_build::cmake_build(cmake, &project.root, &build, config.map(String::as_str), None);
    let mut steps = vec![Command { program: compile.program, args: compile.args, cwd: compile.cwd, env: compile.env }];
    let base = Command::new(&project.program, &project.root).args(project.base_args.iter().cloned()).arg("--output-on-failure");
    let planned = match selection {
        Selection::All => {
            steps.push(base);
            None
        }
        Selection::Cases(cases) => {
            let used: usize = base.args.iter().map(String::len).sum();
            let mut names: Vec<String> = Vec::new();
            let mut len = used;
            for case in cases {
                let name = escape(&case.id);
                if len + name.len() + 1 > MAX_COMMAND_LEN && !names.is_empty() {
                    steps.push(base.clone().args(["-R".to_owned(), format!("^({})$", names.join("|"))]));
                    names.clear();
                    len = used;
                }
                len += name.len() + 1;
                names.push(name);
            }
            if !names.is_empty() {
                steps.push(base.clone().args(["-R".to_owned(), format!("^({})$", names.join("|"))]));
            }
            u32::try_from(cases.len()).ok()
        }
    };
    RunPlan { steps, builds: 1, parser: Box::new(CTestParser::new(&project.root, build, 1, planned)) }
}

/// A test's command for a debug adapter: in its working folder (or the
/// build folder), with its environment.
fn native_target(test: ListedTest, build: &Path) -> Result<DebugTarget, String> {
    let mut command = test.command.into_iter();
    let program = command.next().ok_or_else(|| format!("{} has no command to debug", test.name))?;
    Ok(DebugTarget::Native {
        program: PathBuf::from(program),
        args: command.collect(),
        cwd: test.working_dir.unwrap_or_else(|| build.to_path_buf()),
        env: test.env,
    })
}

/// `ctest`: on `PATH`, or next to `cmake`.
fn find_ctest() -> Option<PathBuf> {
    dove_os::paths::find_program("ctest").or_else(|| {
        let cmake = dove_os::paths::find_program("cmake")?;
        let ctest = cmake.with_file_name(dove_os::paths::exe("ctest"));
        ctest.is_file().then_some(ctest)
    })
}

/// `cmake`: next to `ctest` (they ship together), or on `PATH`.
fn find_cmake(ctest: &Path) -> Option<PathBuf> {
    let sibling = ctest.with_file_name(dove_os::paths::exe("cmake"));
    if sibling.is_file() { Some(sibling) } else { dove_os::paths::find_program("cmake") }
}

/// The configured build folder of the CMake project in `dir`: the folder
/// itself (an in-source build), `build/`, `build/*/`, `out/build/*/` (Visual
/// Studio) or `cmake-build-*/` (CLion), whichever has a `CTestTestfile.cmake`
/// and was configured last.
fn build_dir(dir: &Path) -> Option<PathBuf> {
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|entry| entry.path()).collect()
            })
            .unwrap_or_default()
    };
    let mut candidates = vec![dir.to_path_buf(), dir.join("build")];
    candidates.extend(subdirs(&dir.join("build")));
    candidates.extend(subdirs(&dir.join("out").join("build")));
    candidates.extend(
        subdirs(dir).into_iter().filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("cmake-build-"))),
    );
    candidates
        .into_iter()
        .filter_map(|candidate| {
            let modified = std::fs::metadata(candidate.join("CTestTestfile.cmake")).ok()?.modified().ok()?;
            Some((modified, candidate))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, candidate)| candidate)
}

/// `NAME:TYPE=value` in a CMakeCache.txt.
fn cache_value<'a>(cache: &'a str, name: &str) -> Option<&'a str> {
    cache.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.split(':').next() == Some(name)).then_some(value.trim())
    })
}

/// The build folder in a project's `--test-dir` argument.
fn build_of(project: &Project) -> PathBuf {
    project
        .base_args
        .iter()
        .position(|arg| arg == "--test-dir")
        .and_then(|at| project.base_args.get(at + 1))
        .map_or_else(|| project.root.clone(), |dir| crate::resolve(&project.root, dir))
}

/// `name` matched literally by CTest's regular expressions.
fn escape(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for c in name.chars() {
        if "^$.[]|()?*+\\".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Run `ctest -N --show-only=json-v1` and read it.
fn list(project: &Project) -> Result<Vec<ListedTest>, String> {
    let command = Command::new(&project.program, &project.root).args(project.base_args.iter().cloned()).args(["-N", "--show-only=json-v1"]);
    let out = crate::output(&command)?;
    if !out.success && out.stdout.trim().is_empty() {
        let error = out.stderr.lines().filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n");
        return Err(if error.is_empty() { "ctest failed without saying why".into() } else { error });
    }
    parse_list(&out.stdout)
}

/// `ctest --show-only=json-v1`.
#[derive(Deserialize)]
struct Info {
    #[serde(rename = "backtraceGraph")]
    graph: Option<Graph>,
    #[serde(default)]
    tests: Vec<InfoTest>,
}

#[derive(Deserialize)]
struct Graph {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    file: usize,
    line: Option<u32>,
}

#[derive(Deserialize)]
struct InfoTest {
    name: String,
    #[serde(default)]
    command: Vec<String>,
    backtrace: Option<usize>,
    #[serde(default)]
    properties: Vec<Property>,
}

#[derive(Deserialize)]
struct Property {
    name: String,
    value: serde_json::Value,
}

/// A test as CTest lists it.
#[derive(Clone, Debug, PartialEq)]
struct ListedTest {
    name: String,
    command: Vec<String>,
    working_dir: Option<PathBuf>,
    /// Its `ENVIRONMENT` property.
    env: Vec<(String, String)>,
    /// The `add_test` call that made it (none for tests from generated
    /// include files, like `gtest_discover_tests`'s).
    defined: Option<Location>,
}

fn parse_list(json: &str) -> Result<Vec<ListedTest>, String> {
    let info: Info = serde_json::from_str(json).map_err(|err| format!("could not read ctest's test list: {err}"))?;
    let graph = info.graph;
    Ok(info
        .tests
        .into_iter()
        .map(|test| {
            let defined = graph.as_ref().zip(test.backtrace).and_then(|(graph, at)| {
                let node = graph.nodes.get(at)?;
                let file = graph.files.get(node.file)?;
                Some(Location::new(PathBuf::from(file), node.line.unwrap_or(0), 0))
            });
            let property = |name: &str| test.properties.iter().find(|property| property.name == name).map(|p| &p.value);
            let working_dir = property("WORKING_DIRECTORY").and_then(|value| value.as_str()).map(PathBuf::from);
            // `ENVIRONMENT`: `NAME=value` entries, a list (or a `;`-joined string).
            let entries: Vec<&str> = match property("ENVIRONMENT") {
                Some(serde_json::Value::Array(values)) => values.iter().filter_map(|value| value.as_str()).collect(),
                Some(serde_json::Value::String(value)) => value.split(';').collect(),
                _ => Vec::new(),
            };
            let env = entries
                .into_iter()
                .filter_map(|entry| entry.split_once('='))
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect();
            ListedTest { name: test.name, command: test.command, working_dir, env, defined }
        })
        .collect())
}

/// GoogleTest's `Suite.Test` (also `Prefix/Suite.Test/0`).
fn gtest_suite(name: &str) -> Option<&str> {
    let (suite, test) = name.split_once('.')?;
    let word = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '/');
    (word(suite) && word(test)).then_some(suite)
}

fn case(project: &Project, test: &ListedTest) -> TestCase {
    let module = match &test.defined {
        Some(location) => location
            .path
            .strip_prefix(&project.root)
            .map_or_else(|_| location.path.to_string_lossy().into_owned(), |path| path.to_string_lossy().into_owned())
            .replace('\\', "/"),
        None => gtest_suite(&test.name).unwrap_or_default().to_owned(),
    };
    TestCase { id: test.name.clone(), package: project.name.clone(), module, name: test.name.clone(), location: test.defined.clone() }
}

static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*Start\s+\d+: (.+?)\s*$").expect("valid regex"));

/// `3/9 Test #3: divides ....***Failed  0.02 sec`; on Windows a crash reads
/// `….Exit code 0xc0000409***Exception:   5.17 sec`.
static RESULT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\d+/(\d+)\s+Test\s+#\d+: (.+?) \.*\s*(Passed|(?:Exit code 0x[0-9a-fA-F]+)?\*\*\*.+?)\s+(\d+(?:\.\d+)?) sec\s*$")
        .expect("valid regex")
});

/// A C `assert`: `Assertion failed: x == 5, file C:\t.c, line 7` (the
/// Windows CRT) or `t: t.c:7: main: Assertion `x == 5' failed.` (glibc).
static ASSERT_CRT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(Assertion failed: .+), file (.+), line (\d+)\s*$").expect("valid regex"));
static ASSERT_GLIBC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\S+: ([^:\s][^:]*):(\d+): .*?(Assertion .+ failed\.)\s*$").expect("valid regex"));

/// `C:\src\calc_test.cpp(42): error: Expected…` (MSVC) and
/// `tests/calc_test.cpp:42: Failure` / `file.c:17: error: …` (gcc, clang).
static FAILURE_AT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?)(?:\((\d+)\)|:(\d+)(?::\d+)?): (?:(Failure)\s*$|(?:fatal )?error: (.*)$)").expect("valid regex"));

/// Turns the build's and CTest's output into events.
struct CTestParser {
    /// Where relative paths in compiler output start.
    root: PathBuf,
    /// Where relative paths in test output start.
    build: PathBuf,
    /// How many of the plan's first steps build the tests.
    builds: usize,
    /// Reads the compiler's errors while a build step runs.
    compiler: Option<dove_build::Parser>,
    compiled: Vec<BuildEvent>,
    planned: Option<u32>,
    announced: bool,
    /// The test that just ended, with the status CTest gave it and the
    /// output printed below it.
    pending: Option<(TestResult, String, Vec<String>)>,
}

impl CTestParser {
    fn new(root: &Path, build: PathBuf, builds: usize, planned: Option<u32>) -> Self {
        Self { root: root.to_path_buf(), build, builds, compiler: None, compiled: Vec::new(), planned, announced: false, pending: None }
    }

    /// Hand a build step's `line` (or with `None`, its end) to the compiler
    /// output parser, passing on its lines and diagnostics.
    fn compile(&mut self, line: Option<&str>, out: &mut Vec<TestEvent>) {
        let Some(compiler) = &mut self.compiler else {
            return;
        };
        match line {
            Some(line) => compiler.line(line, &mut self.compiled),
            None => compiler.finish(&mut self.compiled),
        }
        for event in self.compiled.drain(..) {
            match event {
                BuildEvent::Line(text) => out.push(TestEvent::Line(text)),
                BuildEvent::Diagnostic(diagnostic) => out.push(TestEvent::Diagnostic(diagnostic)),
                _ => {}
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<TestEvent>) {
        let Some((mut result, status, mut output)) = self.pending.take() else {
            return;
        };
        while output.first().is_some_and(|line| line.trim().is_empty()) {
            output.remove(0);
        }
        while output.last().is_some_and(|line| line.trim().is_empty()) {
            output.pop();
        }
        if result.outcome == Outcome::Failed {
            let mut failure = parse_failure(&output, &self.build).unwrap_or_default();
            if failure.message.is_empty() {
                failure.message = status;
            } else if status != "Failed" {
                // What crashed it (an `assert`'s abort), after what it said.
                failure.message = format!("{}\n({status})", failure.message);
            }
            result.failure = Some(failure);
        }
        result.output = output;
        out.push(TestEvent::Finished(result));
    }
}

impl OutputParser for CTestParser {
    fn step(&mut self, index: usize, out: &mut Vec<TestEvent>) {
        self.compile(None, out);
        self.compiler = (index < self.builds).then(|| dove_build::Parser::new(Tool::CFamily, &self.root));
        self.flush(out);
        if !self.announced
            && let Some(count) = self.planned
        {
            out.push(TestEvent::Plan { count });
            self.announced = true;
        }
    }

    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        if self.compiler.is_some() {
            self.compile(Some(line), out);
            return;
        }
        out.push(TestEvent::Line(line.to_owned()));
        let plain = dove_build::ansi::strip(line);
        if let Some(start) = START.captures(&plain) {
            self.flush(out);
            out.push(TestEvent::Started { id: start[1].to_owned() });
            return;
        }
        if let Some(found) = RESULT.captures(&plain) {
            self.flush(out);
            if !self.announced {
                if let Ok(count) = found[1].parse() {
                    out.push(TestEvent::Plan { count });
                }
                self.announced = true;
            }
            let status = found[3].trim_start_matches('*').trim();
            // `Exit code 0xc0000409***Exception:` → `Exception: Exit code 0xc0000409`.
            let status = match status.split_once("***") {
                Some((code, kind)) => format!("{} {}", kind.trim(), code.trim()),
                None => status.to_owned(),
            };
            let outcome = if status == "Passed" {
                Outcome::Passed
            } else if status == "Skipped" || status == "Not Run (Disabled)" {
                Outcome::Skipped
            } else {
                Outcome::Failed
            };
            let mut result = TestResult::new(&found[2], outcome);
            result.duration = found[4].parse().ok().map(Duration::from_secs_f64);
            self.pending = Some((result, status, Vec::new()));
            return;
        }
        let trimmed = plain.trim_start();
        let summary = trimmed.starts_with("Total Test time")
            || trimmed.find("% tests passed").is_some_and(|at| trimmed[..at].chars().all(|c| c.is_ascii_digit()));
        if summary {
            self.flush(out);
        } else if let Some((_, _, output)) = &mut self.pending {
            output.push(plain.into_owned());
        }
    }

    fn finish(&mut self, out: &mut Vec<TestEvent>) {
        self.compile(None, out);
        self.compiler = None;
        self.flush(out);
    }
}

/// The first assertion failure in a test's output: GoogleTest's (with the
/// two values of `Expected equality`, or `Actual:`/`Expected:`), or a
/// compiler-style `file:line: error: message`.
fn parse_failure(output: &[String], base: &Path) -> Option<Failure> {
    if let Some(failure) = c_assert(output, base) {
        return Some(failure);
    }
    let (at, found) = output.iter().enumerate().find_map(|(at, line)| Some((at, FAILURE_AT.captures(line)?)))?;
    let line = found.get(2).or(found.get(3)).and_then(|number| number.as_str().parse().ok()).unwrap_or(0);
    let location = Some(Location::new(crate::resolve(base, found[1].trim()), line, 0));
    let mut lines: Vec<&str> = Vec::new();
    if let Some(first) = found.get(5).map(|text| text.as_str().trim_end()).filter(|text| !text.is_empty()) {
        lines.push(first);
    }
    let gtest = found.get(4).is_some()
        || lines.first().is_some_and(|first| first.starts_with("Expected") || first.starts_with("Value of") || *first == "Failed");
    if gtest {
        lines.extend(
            output[at + 1..].iter().map(String::as_str).take_while(|line| !line.starts_with('[') && FAILURE_AT.captures(line).is_none()),
        );
    }
    let (expected, actual) = values(&lines);
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    Some(Failure { message: lines.join("\n"), expected, actual, location })
}

/// The first C `assert` that fired, in a test's output.
fn c_assert(output: &[String], base: &Path) -> Option<Failure> {
    output.iter().find_map(|line| {
        let line = line.trim();
        let (message, file, number) = match ASSERT_CRT.captures(line) {
            Some(found) => (found[1].to_owned(), found[2].to_owned(), found[3].parse().unwrap_or(0)),
            None => {
                let found = ASSERT_GLIBC.captures(line)?;
                (found[3].to_owned(), found[1].to_owned(), found[2].parse().unwrap_or(0))
            }
        };
        Some(Failure { message, expected: None, actual: None, location: Some(Location::new(crate::resolve(base, file.trim()), number, 0)) })
    })
}

/// GoogleTest's values: `Expected equality of these values:` (the first is
/// taken as the actual value, as in `EXPECT_EQ(Divide(7, 2), 4)`), or
/// `Value of: x` / `  Actual: 2` / `Expected: 3`.
fn values(lines: &[&str]) -> (Option<String>, Option<String>) {
    if lines.first().is_some_and(|line| line.starts_with("Expected equality of these values:")) {
        // `  expr` lines, each optionally followed by `    Which is: value`.
        let mut operands: Vec<String> = Vec::new();
        for line in &lines[1..] {
            if let Some(value) = line.trim_start().strip_prefix("Which is: ") {
                if let Some(last) = operands.last_mut() {
                    *last = value.to_owned();
                }
            } else if line.starts_with("  ") && !line.starts_with("    ") {
                operands.push(line.trim().to_owned());
            } else {
                break;
            }
        }
        let mut operands = operands.into_iter();
        let actual = operands.next();
        return (operands.next(), actual);
    }
    let field = |label: &str| lines.iter().find_map(|line| line.trim_start().strip_prefix(label)).map(|value| value.trim().to_owned());
    match (field("Expected: "), field("Actual: ")) {
        (Some(expected), Some(actual)) => (Some(expected), Some(actual)),
        _ => (None, None),
    }
}

#[cfg(test)]
mod tests {
    //! The fixtures are real CTest 4.4 output (Windows, Ninja, clang) of a
    //! scratch project with passing, failing, crashing, skipped, timed-out
    //! and disabled tests, one added from an included file. GoogleTest
    //! isn't available offline here, so the `Calc.*` tests are added the way
    //! `gtest_discover_tests` adds them (a generated `TEST_INCLUDE_FILES`
    //! script) and run a stand-in that prints GoogleTest's output verbatim,
    //! in its MSVC (`file(42): error:`) and gcc/clang (`file:42: Failure`)
    //! forms.

    use super::*;

    const SOURCE: &str = "C:/Users/dev/AppData/Local/Temp/dt-native/ctest/calc";
    const BUILD: &str = "C:/Users/dev/AppData/Local/Temp/dt-native/ctest/calc/build";

    fn project() -> Project {
        Project {
            kind: Kind::CTest,
            root: PathBuf::from(SOURCE),
            name: "calc".into(),
            label: "ctest",
            program: "ctest".into(),
            base_args: vec!["--test-dir".into(), BUILD.into()],
            custom: None,
        }
    }

    fn run(text: &str, planned: Option<u32>) -> Vec<TestEvent> {
        let mut parser = CTestParser::new(Path::new(SOURCE), PathBuf::from(BUILD), 0, planned);
        let mut out = Vec::new();
        parser.step(0, &mut out);
        for line in text.lines() {
            parser.line(line, &mut out);
        }
        parser.finish(&mut out);
        out
    }

    fn result<'a>(events: &'a [TestEvent], id: &str) -> &'a TestResult {
        events
            .iter()
            .find_map(|event| match event {
                TestEvent::Finished(result) if result.id == id => Some(result),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no result for {id:?}"))
    }

    #[test]
    fn list_gives_commands_and_definitions() {
        let tests = parse_list(include_str!("../../fixtures/ctest/list.json")).expect("list parses");
        assert_eq!(tests.len(), 10);
        let cases: Vec<TestCase> = tests.iter().map(|test| case(&project(), test)).collect();
        let modules: Vec<(&str, &str)> = cases.iter().map(|c| (c.name.as_str(), c.module.as_str())).collect();
        assert_eq!(
            modules,
            [
                ("Calc.Adds", "Calc"),
                ("Calc.Divides", "Calc"),
                ("Calc.Rounds", "Calc"),
                ("adds", "CMakeLists.txt"),
                ("divides", "CMakeLists.txt"),
                ("crashes", "CMakeLists.txt"),
                ("skips", "CMakeLists.txt"),
                ("sleeps", "CMakeLists.txt"),
                ("disabled_one", "CMakeLists.txt"),
                ("math.pow works", "tests/more.cmake"),
            ]
        );
        assert!(cases.iter().all(|case| case.package == "calc" && case.id == case.name));
        assert_eq!(cases[0].location, None);
        assert_eq!(cases[4].location, Some(Location::new(format!("{SOURCE}/CMakeLists.txt"), 6, 0)));
        assert_eq!(cases[9].location.as_ref().map(|l| l.line), Some(1));
        assert_eq!(tests[4].command, [format!("{BUILD}/calc_tests.exe"), "divides".to_owned()]);
        assert_eq!(tests[9].working_dir, Some(PathBuf::from(format!("{SOURCE}/tests"))));
    }

    #[test]
    fn run_with_failures() {
        let events = run(include_str!("../../fixtures/ctest/run_all.txt"), None);
        assert!(matches!(events.iter().find(|e| matches!(e, TestEvent::Plan { .. })), Some(TestEvent::Plan { count: 10 })));
        let started = events.iter().filter(|e| matches!(e, TestEvent::Started { .. })).count();
        assert_eq!(started, 10);
        let adds = result(&events, "adds");
        assert_eq!((adds.outcome, adds.duration), (Outcome::Passed, Some(Duration::from_millis(50))));
        assert!(adds.output.is_empty());
        assert_eq!(result(&events, "math.pow works").outcome, Outcome::Passed);

        let divides = result(&events, "divides");
        let failure = divides.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "expected 3, got 4");
        let location = failure.location.as_ref().expect("location");
        assert_eq!((location.line, location.col), (17, 0));
        // The fixtures name files by absolute Windows paths, `C:/…` or `C:\…`.
        #[cfg(windows)]
        assert_eq!(location.path, PathBuf::from(format!("{SOURCE}/tests/calc_tests.c")));
        assert_eq!(divides.output.len(), 2);
        assert_eq!(divides.output[1], "dividing 7 by 2");

        let crashes = result(&events, "crashes");
        assert_eq!(crashes.failure.as_ref().map(|f| f.message.as_str()), Some("Exception: SegFault"));
        assert_eq!(result(&events, "sleeps").failure.as_ref().map(|f| f.message.as_str()), Some("Timeout"));
        assert_eq!(result(&events, "skips").outcome, Outcome::Skipped);
        assert_eq!(result(&events, "disabled_one").outcome, Outcome::Skipped);

        let gtest = result(&events, "Calc.Divides");
        let failure = gtest.failure.as_ref().expect("failure");
        assert!(failure.message.starts_with("Expected equality of these values:\n  Divide(7, 2)"), "{}", failure.message);
        assert_eq!((failure.actual.as_deref(), failure.expected.as_deref()), (Some("3"), Some("4")));
        #[cfg(windows)]
        assert_eq!(failure.location, Some(Location::new(r"C:\src\calc\tests\calc_test.cpp", 42, 0)));
        assert!(gtest.output.contains(&"[  FAILED  ] Calc.Divides (0 ms)".to_owned()));

        let rounds = result(&events, "Calc.Rounds");
        let failure = rounds.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Value of: Round(2.5)\n  Actual: 2\nExpected: 3\ndividing by zero is fine");
        assert_eq!((failure.actual.as_deref(), failure.expected.as_deref()), (Some("2"), Some("3")));
        assert_eq!(failure.location, Some(Location::new(format!("{BUILD}/tests/calc_test.cpp"), 57, 0)));

        let finished = events.iter().filter(|e| matches!(e, TestEvent::Finished(_))).count();
        assert_eq!(finished, 10);
        let lines = events.iter().filter(|e| matches!(e, TestEvent::Line(_))).count();
        assert_eq!(lines, include_str!("../../fixtures/ctest/run_all.txt").lines().count());
    }

    #[test]
    fn run_of_a_selection() {
        let events = run(include_str!("../../fixtures/ctest/run_selected.txt"), Some(2));
        let plans: Vec<u32> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Plan { count } => Some(*count),
                _ => None,
            })
            .collect();
        assert_eq!(plans, [2]);
        assert_eq!(result(&events, "math.pow works").outcome, Outcome::Passed);
        assert_eq!(result(&events, "adds").duration, Some(Duration::from_millis(20)));
    }

    #[test]
    fn plans_build_first() {
        let cmake = PathBuf::from("cmake");
        let all = run_plan(&project(), Selection::All, cmake.clone());
        assert_eq!((all.steps.len(), all.builds), (2, 1));
        let build = &all.steps[0];
        assert_eq!((build.program.as_path(), build.cwd.as_path()), (cmake.as_path(), Path::new(SOURCE)));
        assert_eq!((build.args[0].as_str(), build.args[2].as_str()), ("--build", "-j"));
        // The build folder, relative to the project: `C:/…` is only absolute on Windows.
        #[cfg(windows)]
        assert_eq!(build.args[1], "build");
        assert_eq!(build.args.len(), 4);
        assert_eq!(all.steps[1].args, ["--test-dir", BUILD, "--output-on-failure"]);
        let case =
            |name: &str| TestCase { id: name.into(), package: "calc".into(), module: String::new(), name: name.into(), location: None };
        let cases = [case("adds"), case("math.pow works"), case("Calc.Divides")];
        let plan = run_plan(&project(), Selection::Cases(&cases), cmake.clone());
        assert_eq!((plan.steps.len(), plan.steps[0].args[0].as_str()), (2, "--build"));
        assert_eq!(plan.steps[1].args, ["--test-dir", BUILD, "--output-on-failure", "-R", r"^(adds|math\.pow works|Calc\.Divides)$"]);
        // A multi-config folder builds the configuration CTest runs.
        let mut multi = project();
        multi.base_args.extend(["-C".into(), "Debug".into()]);
        let plan = run_plan(&multi, Selection::All, cmake);
        assert_eq!(plan.steps[0].args[4..], ["--config", "Debug"]);
    }

    #[test]
    fn build_errors_are_diagnostics_not_tests() {
        let mut parser = CTestParser::new(Path::new(SOURCE), PathBuf::from(BUILD), 1, None);
        let mut events = Vec::new();
        parser.step(0, &mut events);
        for line in [
            "[1/2] Building C object CMakeFiles/calc_tests.dir/tests/calc_tests.c.o",
            "tests/calc_tests.c:17:5: error: use of undeclared identifier 'x'",
            "ninja: build stopped: subcommand failed.",
        ] {
            parser.line(line, &mut events);
        }
        parser.finish(&mut events);
        let diagnostics: Vec<&dove_build::Diagnostic> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Diagnostic(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .collect();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!((diagnostics[0].line, diagnostics[0].message.as_str()), (17, "use of undeclared identifier 'x'"));
        assert_eq!(diagnostics[0].path, Some(Path::new(SOURCE).join("tests/calc_tests.c")));
        assert!(!events.iter().any(|event| matches!(event, TestEvent::Finished(_) | TestEvent::Started { .. })));
        assert_eq!(events.iter().filter(|event| matches!(event, TestEvent::Line(_))).count(), 3);
    }

    #[test]
    fn debug_target_is_the_test_command() {
        let tests = parse_list(include_str!("../../fixtures/ctest/list.json")).expect("list parses");
        let divides = tests.iter().find(|test| test.name == "divides").expect("divides").clone();
        assert_eq!(
            native_target(divides, Path::new(BUILD)).expect("target"),
            DebugTarget::Native {
                program: PathBuf::from(format!("{BUILD}/calc_tests.exe")),
                args: vec!["divides".into()],
                cwd: PathBuf::from(BUILD),
                env: vec![("CALC_MODE".into(), "fast".into()), ("CALC_SEED".into(), "7".into())],
            }
        );
        let pow = tests.iter().find(|test| test.name == "math.pow works").expect("pow").clone();
        let DebugTarget::Native { cwd, env, .. } = native_target(pow, Path::new(BUILD)).expect("target") else {
            panic!("a native target");
        };
        assert_eq!((cwd, env), (PathBuf::from(format!("{SOURCE}/tests")), Vec::new()));
        let mut bare = tests[0].clone();
        bare.command.clear();
        assert!(native_target(bare, Path::new(BUILD)).is_err());
    }

    #[test]
    fn cache_values() {
        let cache = "# comment\nCMAKE_PROJECT_NAME:STATIC=calc\nCMAKE_CONFIGURATION_TYPES:STRING=Debug;Release\n";
        assert_eq!(cache_value(cache, "CMAKE_PROJECT_NAME"), Some("calc"));
        assert_eq!(cache_value(cache, "CMAKE_CONFIGURATION_TYPES"), Some("Debug;Release"));
        assert_eq!(cache_value(cache, "CMAKE_BUILD_TYPE"), None);
        assert_eq!(gtest_suite("Calc.Adds"), Some("Calc"));
        assert_eq!(gtest_suite("Inst/Calc.Adds/0"), Some("Inst/Calc"));
        assert_eq!(gtest_suite("math.pow works"), None);
    }

    #[test]
    fn windows_crashes_and_c_asserts() {
        let text = "    Start 2: adds_wrong\n\
                    2/2 Test #2: adds_wrong .......................Exit code 0xc0000409***Exception:   5.17 sec\n\
                    checking\n\
                    Assertion failed: add(2, 2) == 5, file C:/src/test.c, line 8\n\
                    \n\
                    50% tests passed, 1 tests failed out of 2\n";
        let events = run(text, None);
        let failed = result(&events, "adds_wrong");
        assert_eq!(failed.outcome, Outcome::Failed);
        let failure = failed.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Assertion failed: add(2, 2) == 5\n(Exception: Exit code 0xc0000409)");
        let location = failure.location.as_ref().expect("location");
        assert_eq!((location.line, location.col), (8, 0));
        // The C runtime names the file as compiled: `C:/…` is only absolute on Windows.
        #[cfg(windows)]
        assert_eq!(location.path, PathBuf::from("C:/src/test.c"));
        let glibc =
            run("1/1 Test #1: t ....***Exception: SubprocessAborted  0.01 sec\nt: /src/t.c:7: main: Assertion `x == 5' failed.\n", None);
        let failure = result(&glibc, "t").failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Assertion `x == 5' failed.\n(Exception: SubprocessAborted)");
        assert_eq!(failure.location.as_ref().map(|at| at.line), Some(7));
    }
}
