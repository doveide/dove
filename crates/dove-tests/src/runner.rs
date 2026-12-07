//! The runner layer: one [`TestRunner`] per test tool, each detecting its
//! projects, discovering their tests, planning runs and parsing what the
//! runs print. The explorer talks to runners only through this trait.

use std::path::{Path, PathBuf};

use crate::{
    model::{Discovery, Kind, Project, TestCase, TestEvent},
    runners,
};

/// What discovery tells while it builds the tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress<'a> {
    /// This many build units are done.
    Built(u32),
    /// The build tool's own count (cargo's progress bar): units done and
    /// in all, the only total a first discovery can know.
    Bar { done: u32, total: u32 },
    /// A line of the build's log: the command first (`$ cargo test
    /// --no-run`), then what the build tool says (`   Compiling dove-git
    /// v0.1.0`).
    Line(&'a str),
}

/// One command to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Variables set on top of dove's environment.
    pub env: Vec<(String, String)>,
}

impl Command {
    pub fn new(program: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: Vec::new(),
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<S: Into<String>>(mut self, args: impl IntoIterator<Item = S>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The command as a user would type it (program by file stem, arguments
    /// quoted when they hold spaces).
    pub fn display(&self) -> String {
        let program = self
            .program
            .file_stem()
            .map_or_else(|| self.program.to_string_lossy(), |stem| stem.to_string_lossy());
        let mut text = program.into_owned();
        for arg in &self.args {
            text.push(' ');
            if arg.is_empty() || arg.contains([' ', '\t', '"']) {
                text.push('"');
                text.push_str(&arg.replace('"', "\\\""));
                text.push('"');
            } else {
                text.push_str(arg);
            }
        }
        text
    }
}

/// Turns a run's output into [`TestEvent`]s, a line at a time.
pub trait OutputParser: Send {
    /// The run moved on to step `index` of its [`RunPlan`] (called before
    /// the step's first line, from 0).
    fn step(&mut self, _index: usize, _out: &mut Vec<TestEvent>) {}

    /// One line of output (stdout and stderr interleaved as they arrive),
    /// without its line ending, possibly with ANSI colour sequences. Parsers
    /// pass lines on as [`TestEvent::Line`] for the log.
    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>);

    /// The output ended: report what is still being collected (and read the
    /// report file the run wrote, for formats that write one).
    fn finish(&mut self, out: &mut Vec<TestEvent>);
}

/// Which tests to run.
#[derive(Clone, Copy, Debug)]
pub enum Selection<'a> {
    /// Every test of the project.
    All,
    /// These tests (from the same project), and no others.
    Cases(&'a [TestCase]),
}

/// How to run a selection of a project's tests.
pub struct RunPlan {
    /// Run in order; the run stops at a step that fails to start (a step
    /// whose tests fail still lets the next one run).
    pub steps: Vec<Command>,
    pub parser: Box<dyn OutputParser>,
}

/// A test tool dove can drive.
pub trait TestRunner: Sync {
    /// The kinds of project it serves.
    fn kinds(&self) -> &'static [Kind];

    /// The projects it serves among `dirs` (the workspace folder and the
    /// folders below it worth looking at, see [`candidate_dirs`]): only
    /// where the project's markers are there and its tool is installed.
    fn detect(&self, dirs: &[PathBuf]) -> Vec<Project>;

    /// List the project's tests (runs the tool; blocks).
    fn discover(&self, project: &Project) -> Result<Discovery, String>;

    /// [`Self::discover`], telling `progress` how it goes while it builds,
    /// for runners that compile the tests first (cargo). The others list
    /// without building and never call it.
    fn discover_reporting(&self, project: &Project, progress: &(dyn Fn(Progress<'_>) + Sync)) -> Result<Discovery, String> {
        let _ = progress;
        self.discover(project)
    }

    /// How to run `selection`.
    fn plan(&self, project: &Project, selection: Selection<'_>) -> Result<RunPlan, String>;

    /// How to run every test of one package of the project (`cargo test
    /// -p dove-git`), whether or not discovery listed them: for runners
    /// whose projects hold packages.
    fn plan_package(&self, project: &Project, package: &str) -> Result<RunPlan, String> {
        let _ = package;
        Err(format!("{} runs a whole project's tests, not one package's", project.label))
    }

    /// The package of the project `file` belongs to, for
    /// [`Self::plan_package`]; `None` when the runner has no packages.
    fn package_of(&self, project: &Project, file: &Path) -> Option<String> {
        let _ = (project, file);
        None
    }

    /// A command that runs one test under a command-line debugger,
    /// interactively (for a terminal), stopped before it starts: the
    /// fallback when no debug adapter can take [`TestRunner::debug_target`].
    fn debug(&self, project: &Project, case: &TestCase) -> Result<Command, String>;

    /// What a debug adapter launches to run one test (for dove's DAP
    /// debugger). Blocking: it may build the test binary to find it.
    fn debug_target(&self, _project: &Project, _case: &TestCase) -> Result<DebugTarget, String> {
        Err("This runner has no debug adapter target".into())
    }
}

/// What to launch under a debug adapter to run one test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugTarget {
    /// A native test executable (lldb-dap): a cargo test binary with the
    /// test's filter, a CTest test's command.
    Native {
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        env: Vec<(String, String)>,
    },
    /// `go test` of a package folder under Delve (`mode: test`), with
    /// `-test.run` arguments.
    GoTest { package_dir: PathBuf, args: Vec<String> },
    /// A Python module (`pytest`) run by `python` under debugpy.
    PythonModule {
        python: PathBuf,
        module: String,
        args: Vec<String>,
        cwd: PathBuf,
    },
    /// A Node script (the test runner's entry, or a `node --test` file)
    /// under js-debug; `runtime_args` go to node itself, before the script
    /// (`--test-name-pattern=…`).
    Node {
        program: PathBuf,
        runtime_args: Vec<String>,
        args: Vec<String>,
        cwd: PathBuf,
    },
    /// `dotnet test` started with `VSTEST_HOST_DEBUG=1` (in `command`): its
    /// test host prints `Process Id: N` and waits for netcoredbg to attach.
    DotnetHost { command: Command },
}

/// Every runner dove has.
pub fn all() -> [&'static dyn TestRunner; 7] {
    [
        &runners::cargo::CargoRunner,
        &runners::go::GoRunner,
        &runners::ctest::CTestRunner,
        &runners::pytest::PytestRunner,
        &runners::node::NodeRunner,
        &runners::dotnet::DotnetRunner,
        &runners::custom::CustomRunner,
    ]
}

/// The runner for projects of `kind`.
pub fn runner(kind: Kind) -> &'static dyn TestRunner {
    all()
        .into_iter()
        .find(|runner| runner.kinds().contains(&kind))
        .expect("every kind has a runner")
}

/// Folders that are never projects of their own.
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    "dist",
    "build",
    "out",
    "bin",
    "obj",
    "__pycache__",
    "venv",
    "env",
];

/// The folders runners look for projects in: `root`, and the folders up to
/// two levels below it, skipping hidden, dependency and output folders.
pub fn candidate_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    let mut level = vec![root.to_path_buf()];
    for _ in 0..2 {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = std::fs::read_dir(dir) else { continue };
            let mut children: Vec<PathBuf> = entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref())
                })
                .map(|entry| entry.path())
                .collect();
            children.sort();
            next.extend(children);
        }
        dirs.extend(next.iter().cloned());
        level = next;
    }
    dirs
}

/// Every project under `root` some runner serves (none when `custom` is
/// given for `root`: then only the custom project), ordered by folder.
/// Projects nested in another project of the same kind are left out (a
/// cargo workspace's member crates).
pub fn detect(root: &Path, custom: Option<&crate::CustomConfig>) -> Vec<Project> {
    if let Some(config) = custom {
        return vec![runners::custom::project(root, config)];
    }
    let dirs = candidate_dirs(root);
    let mut projects: Vec<Project> = all().into_iter().flat_map(|runner| runner.detect(&dirs)).collect();
    projects.sort_by(|a, b| a.root.cmp(&b.root).then(a.kind.cmp(&b.kind)));
    let mut kept: Vec<Project> = Vec::with_capacity(projects.len());
    for project in projects {
        let nested = kept
            .iter()
            .any(|outer| outer.kind == project.kind && project.root.starts_with(&outer.root));
        if !nested {
            kept.push(project);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_quotes_spaced_arguments() {
        let command = Command::new("C:/tools/cargo.exe", ".").args(["test", "--", "a b", ""]);
        assert_eq!(command.display(), r#"cargo test -- "a b" """#);
    }

    #[test]
    fn every_kind_has_a_runner() {
        for kind in [
            Kind::Cargo,
            Kind::Go,
            Kind::CTest,
            Kind::Pytest,
            Kind::Vitest,
            Kind::Jest,
            Kind::NodeTest,
            Kind::Dotnet,
            Kind::Custom,
        ] {
            assert!(runner(kind).kinds().contains(&kind));
        }
    }
}
