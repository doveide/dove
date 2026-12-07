//! What the explorer knows about tests: the projects they belong to, the
//! cases discovery lists, and what runs report about them.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// Which runner a project's tests go through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    /// `cargo test` (libtest).
    Cargo,
    /// `go test`.
    Go,
    /// CTest, in a configured CMake build folder.
    CTest,
    /// pytest.
    Pytest,
    /// vitest.
    Vitest,
    /// jest.
    Jest,
    /// Node's built-in runner, `node --test`.
    NodeTest,
    /// `dotnet test` (xUnit, NUnit, MSTest).
    Dotnet,
    /// A command the user configured for the project, with a chosen output
    /// format ([`CustomConfig`]).
    Custom,
}

impl Kind {
    /// The command as a user knows it, for the explorer's runner label.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Cargo => "cargo test",
            Kind::Go => "go test",
            Kind::CTest => "ctest",
            Kind::Pytest => "pytest",
            Kind::Vitest => "vitest",
            Kind::Jest => "jest",
            Kind::NodeTest => "node --test",
            Kind::Dotnet => "dotnet test",
            Kind::Custom => "custom",
        }
    }
}

/// A place in a source file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    /// Absolute when it could be resolved.
    pub path: PathBuf,
    /// 1-based; 0 when unknown.
    pub line: u32,
    /// 1-based; 0 when unknown.
    pub col: u32,
}

impl Location {
    pub fn new(path: impl Into<PathBuf>, line: u32, col: u32) -> Self {
        Self {
            path: path.into(),
            line,
            col,
        }
    }
}

/// A folder whose tests one runner discovers and runs: a cargo workspace,
/// a Go module, a CMake build folder, a Python project, a Node package, a
/// .NET solution or project, or a folder with a custom test command.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub kind: Kind,
    /// The folder the project lives in (where commands run).
    pub root: PathBuf,
    /// A short human name: the workspace, module, package or folder name.
    pub name: String,
    /// The runner as a user knows it, for the explorer's runner label:
    /// usually [`Kind::label`], or a variant (`cargo nextest`).
    pub label: &'static str,
    /// The tool that runs it (`cargo`, `go`, `ctest`, `python`, `npx`,
    /// `dotnet`, …), found when the project was detected.
    pub program: PathBuf,
    /// Arguments every command for it starts with (`-m pytest`, `vitest`,
    /// `--test-dir build`), runner-specific.
    pub base_args: Vec<String>,
    /// The custom command and format, for [`Kind::Custom`].
    pub custom: Option<CustomConfig>,
}

impl Project {
    /// A key that tells projects apart: their kind and folder.
    pub fn key(&self) -> String {
        format!("{:?}:{}", self.kind, self.root.display())
    }
}

/// One test, as discovery lists it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TestCase {
    /// Unique within its project, and what the runner selects it by. The
    /// encoding is the runner's own (cargo: package, target and test path).
    pub id: String,
    /// The crate, Go package, CTest project, Python package, Node package or
    /// .NET assembly it belongs to: the tree's second level.
    pub package: String,
    /// The file or module it is in (`grid`, `orders_test.go`,
    /// `tests/test_api.py`), or empty: the tree's third level.
    pub module: String,
    /// What the explorer shows: the test's path within its package
    /// (`grid::resize_keeps_scrollback`, `TestGetOrder/missing_id`,
    /// `test_api.py::test_get`).
    pub name: String,
    /// Where it is defined, when known.
    pub location: Option<Location>,
}

/// How a test ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Outcome {
    Passed,
    Failed,
    /// Skipped or ignored.
    Skipped,
}

impl Outcome {
    /// The outcome a word like `ok`, `PASSED`, `fail`, `ignored` or `skip`
    /// names, for formats that print one.
    pub fn from_word(word: &str) -> Option<Outcome> {
        match word.trim().to_ascii_lowercase().as_str() {
            "ok" | "pass" | "passed" | "success" | "succeeded" | "xfail" | "xfailed" => Some(Outcome::Passed),
            "fail" | "failed" | "failure" | "error" | "errored" | "not ok" | "xpass" | "xpassed" | "timeout" => {
                Some(Outcome::Failed)
            }
            "skip" | "skipped" | "ignored" | "pending" | "todo" | "notexecuted" | "not executed" | "disabled" => {
                Some(Outcome::Skipped)
            }
            _ => None,
        }
    }
}

/// Why a test failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    /// The assertion or panic message (`assertion `left == right` failed:
    /// scrollback lost lines on shrink`).
    pub message: String,
    /// The value the assertion wanted (libtest's `right`).
    pub expected: Option<String>,
    /// The value it got (libtest's `left`).
    pub actual: Option<String>,
    /// Where it failed (the panic location, the failing assertion).
    pub location: Option<Location>,
}

/// What a run reports about one test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestResult {
    /// The [`TestCase::id`] it is about.
    pub id: String,
    pub outcome: Outcome,
    pub duration: Option<Duration>,
    pub failure: Option<Failure>,
    /// The test's captured output (stdout and stderr), a line per entry,
    /// without the failure message itself where the format separates them.
    pub output: Vec<String>,
}

impl TestResult {
    pub fn new(id: impl Into<String>, outcome: Outcome) -> Self {
        Self {
            id: id.into(),
            outcome,
            duration: None,
            failure: None,
            output: Vec::new(),
        }
    }
}

/// What a running test command reports, in order.
#[derive(Clone, Debug)]
pub enum TestEvent {
    /// How many tests are about to run (libtest's `running 30 tests`); may
    /// come more than once (a run of several binaries) and adds up.
    Plan { count: u32 },
    /// A test began.
    Started { id: String },
    /// A test ended.
    Finished(TestResult),
    /// The run found a test discovery didn't list (a parametrised case, a
    /// test added since).
    Discovered(TestCase),
    /// One line of the command's raw output, for the log.
    Line(String),
    /// A compile error or warning from building the tests.
    Diagnostic(dove_build::Diagnostic),
    /// Every step ran (or one failed to start, or the run was stopped).
    /// Sent by [`crate::spawn`], never by parsers.
    Done { success: bool, duration: Duration },
}

/// What [`crate::TestRunner::discover`] found.
#[derive(Clone, Debug, Default)]
pub struct Discovery {
    pub cases: Vec<TestCase>,
    /// Compile errors that kept some tests from being listed.
    pub diagnostics: Vec<dove_build::Diagnostic>,
    /// The packages it looked in that have no tests, by name (a cargo
    /// workspace's members without any), for the explorer to list them.
    pub untested: Vec<String>,
}

/// How a custom test command reports its results.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CustomFormat {
    /// A regular expression matched against each output line, with named
    /// groups `name` and `status` (and optionally `duration` in
    /// milliseconds, `file`, `line` and `message`).
    Regex { pattern: String },
    /// TAP (Test Anything Protocol) on stdout.
    Tap,
    /// A JUnit XML report the command writes to `report` (relative to the
    /// project folder).
    Junit { report: String },
}

/// A test command the user set up for a project dove has no runner for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomConfig {
    /// The command line that runs every test, as typed in a shell.
    pub command: String,
    pub format: CustomFormat,
}

/// `path` joined to `base` when relative.
pub fn resolve(base: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() { path.to_path_buf() } else { base.join(path) }
}
