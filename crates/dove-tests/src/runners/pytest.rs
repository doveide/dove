//! pytest: projects are folders with pytest configuration (`pytest.ini`,
//! `[tool.pytest…]` in `pyproject.toml`, `[tool:pytest]` in `setup.cfg`,
//! `[pytest]` in `tox.ini`), a `pyproject.toml` that depends on pytest, a
//! `conftest.py`, or a `tests` / `test` folder
//! of `test_*.py` / `*_test.py` files, run with the project's virtualenv
//! Python when it has one (else a real `python` / `python3` / `py` on
//! `PATH`, never the Microsoft Store alias).
//!
//! Discovery is `python -m pytest --collect-only -q`; a test's id is its
//! pytest node id (`tests/test_api.py::TestX::test_y[1-2]`), its package
//! the file's folder (`tests`; the project folder's name for files at the
//! root), its module the file name and its name the node id after the file
//! (`TestX::test_y[1-2]`). Runs are `pytest -rA -v` with a JUnit report
//! (xunit1, which carries file names) for durations, failure text and
//! captured output.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

use dove_build::{Diagnostic, Severity};
use regex::Regex;

use crate::{
    Command, DebugTarget, Discovery, Failure, Kind, Location, Outcome, OutputParser, Project, RunPlan, Selection, TestCase, TestEvent,
    TestResult, TestRunner,
    formats::junit::{self, JunitCase, assertion_values, relative_path, report_path},
    resolve,
};

pub struct PytestRunner;

/// Node ids beyond this many bytes of command line go through an `@file`
/// argument list (pytest ≥ 8.2) instead, below Windows' 32K limit.
const ARGS_LIMIT: usize = 24_000;

impl TestRunner for PytestRunner {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Pytest]
    }

    fn detect(&self, dirs: &[PathBuf]) -> Vec<Project> {
        dirs.iter()
            .filter(|dir| is_project(dir))
            .filter_map(|dir| {
                Some(Project {
                    kind: Kind::Pytest,
                    root: dir.clone(),
                    name: folder_name(dir),
                    label: Kind::Pytest.label(),
                    program: python(dir)?,
                    base_args: vec!["-m".into(), "pytest".into()],
                    custom: None,
                })
            })
            .collect()
    }

    fn discover(&self, project: &Project) -> Result<Discovery, String> {
        let output = crate::output(&pytest(project).args(["--collect-only", "-q", "-p", "no:cacheprovider"]))?;
        if output.stderr.contains("No module named pytest") || output.stdout.contains("No module named pytest") {
            return Err(format!("pytest is not installed in {}", project.program.display()));
        }
        let mut cases = parse_collect(&output.stdout, &folder_name(&project.root));
        locate(&mut cases, &project.root);
        let diagnostics = collect_errors(&output.stdout, &project.root);
        let nothing = output.stdout.contains("no tests collected") || output.stdout.contains("no tests ran");
        if cases.is_empty() && diagnostics.is_empty() && !output.success && !nothing {
            let text = if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr };
            return Err(format!("pytest could not list the tests:\n{}", tail(text, 20)));
        }
        Ok(Discovery { cases, diagnostics, ..Discovery::default() })
    }

    fn plan(&self, project: &Project, selection: Selection<'_>) -> Result<RunPlan, String> {
        let report = report_path("pytest", "xml");
        let mut parser = PytestParser::new(project, report.clone());
        let mut command = pytest(project)
            .args(["-rA", "-v", "-p", "no:cacheprovider", "-o", "junit_family=xunit1"])
            .arg(format!("--junitxml={}", report.display()));
        if let Selection::Cases(cases) = selection {
            if cases.is_empty() {
                return Ok(RunPlan { steps: Vec::new(), builds: 0, parser: Box::new(parser) });
            }
            for case in cases {
                parser.know(&case.id);
            }
            let length: usize = cases.iter().map(|case| case.id.len() + 3).sum();
            if length > ARGS_LIMIT {
                let path = report_path("pytest-args", "txt");
                let ids: Vec<&str> = cases.iter().map(|case| case.id.as_str()).collect();
                std::fs::write(&path, ids.join("\n")).map_err(|err| format!("could not write {}: {err}", path.display()))?;
                command = command.arg(format!("@{}", path.display()));
                parser.args_file = Some(path);
            } else {
                command = command.args(cases.iter().map(|case| case.id.as_str()));
            }
        }
        Ok(RunPlan { steps: vec![command], builds: 0, parser: Box::new(parser) })
    }

    fn debug(&self, project: &Project, case: &TestCase) -> Result<Command, String> {
        // `--trace` stops in pdb at the start of the test.
        Ok(Command::new(&project.program, &project.root)
            .args(&project.base_args)
            .env("PYTHONUTF8", "1")
            .args(["--trace", "-p", "no:cacheprovider"])
            .arg(case.id.as_str()))
    }

    fn debug_target(&self, project: &Project, case: &TestCase) -> Result<DebugTarget, String> {
        // Breakpoints come from the debugger, so no `--trace`.
        Ok(DebugTarget::PythonModule {
            python: project.program.clone(),
            module: "pytest".into(),
            args: vec!["-p".into(), "no:cacheprovider".into(), case.id.clone()],
            cwd: project.root.clone(),
        })
    }
}

/// `python -m pytest` in the project folder, printing UTF-8 without colour.
fn pytest(project: &Project) -> Command {
    Command::new(&project.program, &project.root)
        .args(&project.base_args)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PY_COLORS", "0")
}

fn folder_name(dir: &Path) -> String {
    dir.file_name().map_or_else(|| dir.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned())
}

/// Whether `dir` holds pytest configuration or tests.
fn is_project(dir: &Path) -> bool {
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).ok();
    let contains = |file: &str, section: &str| read(file).is_some_and(|text| text.contains(section));
    dir.join("pytest.ini").is_file()
        || dir.join("conftest.py").is_file()
        || read("pyproject.toml").is_some_and(|text| text.contains("[tool.pytest") || depends_on_pytest(&text))
        || contains("setup.cfg", "[tool:pytest]")
        || contains("tox.ini", "[pytest]")
        || ["tests", "test"].iter().any(|folder| has_test_files(&dir.join(folder), 1))
}

/// Whether a `pyproject.toml` lists pytest (or a pytest plugin) as a
/// dependency: a `"pytest…"` requirement (PEP 621, dependency groups) or a
/// `pytest = …` key (Poetry).
fn depends_on_pytest(pyproject: &str) -> bool {
    pyproject
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .any(|line| line.starts_with("pytest ") || line.starts_with("pytest=") || line.contains("\"pytest") || line.contains("'pytest"))
}

/// Whether `dir` (or a folder `depth` levels below it) has `test_*.py` or
/// `*_test.py` files.
fn has_test_files(dir: &Path, depth: u32) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            depth > 0 && !name.starts_with(['.', '_']) && has_test_files(&entry.path(), depth - 1)
        } else {
            name.strip_suffix(".py").is_some_and(|stem| stem.starts_with("test_") || stem.ends_with("_test"))
        }
    })
}

/// The Python to run pytest with: the project's virtualenv (in a linked git
/// worktree, such as a flow's or an agent's copy of the project, the main
/// working tree's: a gitignored `.venv` isn't copied), else a real `python`,
/// `python3` or `py` on `PATH` (not the Microsoft Store alias in
/// `WindowsApps`, which only offers to install Python).
fn python(dir: &Path) -> Option<PathBuf> {
    const VENV_PYTHONS: [&str; 3] = ["Scripts/python.exe", "bin/python", "bin/python3"];
    let venv_python = |dir: &Path| {
        [".venv", "venv", "env"]
            .iter()
            .flat_map(|venv| VENV_PYTHONS.iter().map(move |python| dir.join(venv).join(python)))
            .find(|path| path.is_file())
    };
    venv_python(dir)
        .or_else(|| main_tree_dir(dir).and_then(|main| venv_python(&main)))
        .or_else(|| ["python", "python3", "py"].into_iter().filter_map(dove_os::paths::find_program).find(|path| !is_store_alias(path)))
}

/// The folder of the main working tree that `dir` is a copy of, when `dir`
/// is in a linked git worktree (its `.git` file says `gitdir:
/// <repo>/.git/worktrees/<name>`, whose `commondir` leads to the main
/// `.git`).
fn main_tree_dir(dir: &Path) -> Option<PathBuf> {
    let top = dir.ancestors().find(|folder| folder.join(".git").exists())?;
    let text = std::fs::read_to_string(top.join(".git")).ok()?;
    let git_dir = top.join(text.lines().find_map(|line| line.trim().strip_prefix("gitdir:"))?.trim());
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    // `<repo>/.git/worktrees/<name>/../..`, folded without resolving links
    // (a canonical Windows path takes no `/` separators).
    let mut main = PathBuf::new();
    for part in git_dir.join(common.trim()).components() {
        match part {
            Component::ParentDir => {
                main.pop();
            }
            Component::CurDir => {}
            part => main.push(part),
        }
    }
    main.pop();
    Some(main.join(dir.strip_prefix(top).ok()?))
}

fn is_store_alias(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str().to_string_lossy().eq_ignore_ascii_case("WindowsApps"))
}

/// The last `count` non-empty lines of `text`.
fn tail(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// The node ids `pytest --collect-only -q` lists, up to the blank line
/// before its summary. `root_name` is the package of files at the root.
fn parse_collect(text: &str, root_name: &str) -> Vec<TestCase> {
    let mut cases = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        match node_id(line) {
            Some(id) => cases.push(case(id, root_name)),
            None if !cases.is_empty() => break,
            None => {}
        }
    }
    cases
}

/// `line` when it is a node id (`tests/test_api.py::test_get`).
fn node_id(line: &str) -> Option<&str> {
    let (file, rest) = line.split_once("::")?;
    let plausible = !file.is_empty() && !file.contains(char::is_whitespace) && file.contains('.') && !rest.is_empty();
    plausible.then_some(line)
}

/// The test with node id `id` (no location yet).
fn case(id: &str, root_name: &str) -> TestCase {
    let (file, name) = id.split_once("::").unwrap_or((id, ""));
    let (folder, module) = file.rsplit_once('/').unwrap_or(("", file));
    TestCase {
        id: id.to_owned(),
        package: if folder.is_empty() { root_name.to_owned() } else { folder.to_owned() },
        module: module.to_owned(),
        name: name.to_owned(),
        location: None,
    }
}

/// Fill in where each test is defined, reading each file once.
fn locate(cases: &mut [TestCase], root: &Path) {
    let mut sources: HashMap<String, Option<String>> = HashMap::new();
    for case in cases {
        let (file, rest) = case.id.split_once("::").unwrap_or((&case.id, ""));
        let path = root.join(file);
        let source = sources.entry(file.to_owned()).or_insert_with(|| std::fs::read_to_string(&path).ok());
        let Some(source) = source else { continue };
        let mut parts: Vec<&str> = rest.split("::").collect();
        let function = parts.pop().unwrap_or("");
        let function = function.split_once('[').map_or(function, |(name, _)| name);
        if let Some(line) = find_definition(source, &parts, function) {
            case.location = Some(Location::new(path, line, 1));
        }
    }
}

/// The 1-based line of `def function` in `source`, inside `classes` (outer
/// first) when given.
fn find_definition(source: &str, classes: &[&str], function: &str) -> Option<u32> {
    let mut from = 0;
    let mut min_indent = 0;
    for class in classes {
        let (at, indent) = source.lines().enumerate().skip(from).find_map(|(index, line)| {
            let indent = indentation(line);
            let declares = line[indent..]
                .strip_prefix("class ")
                .and_then(|rest| rest.strip_prefix(class))
                .is_some_and(|rest| rest.starts_with(['(', ':']));
            (indent >= min_indent && declares).then_some((index, indent))
        })?;
        from = at + 1;
        min_indent = indent + 1;
    }
    source.lines().enumerate().skip(from).find_map(|(index, line)| {
        let indent = indentation(line);
        let code = line[indent..].strip_prefix("async ").unwrap_or(&line[indent..]);
        let defines =
            code.strip_prefix("def ").and_then(|rest| rest.strip_prefix(function)).is_some_and(|rest| rest.trim_start().starts_with('('));
        (indent >= min_indent && defines).then(|| index as u32 + 1)
    })
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

/// The `ERROR collecting <file>` sections of pytest's output, as diagnostics.
fn collect_errors(text: &str, root: &Path) -> Vec<Diagnostic> {
    let mut errors = CollectErrors::default();
    let mut out = Vec::new();
    for line in text.lines() {
        errors.line(line, root, &mut out);
    }
    errors.flush(root, &mut out);
    out
}

/// Reads `ERROR collecting <file>` sections: the error is the last `E` line,
/// placed at a `File "…", line N` in them (syntax errors) or the last
/// traceback entry in the file.
#[derive(Default)]
struct CollectErrors {
    section: Option<CollectError>,
}

struct CollectError {
    /// The file being collected, as pytest names it (`tests/test_x.py`).
    file: String,
    message: Option<String>,
    /// From `File "…", line N`.
    place: Option<(String, u32)>,
    /// From the last `path:line: in …` entry in the file.
    entry: Option<(String, u32)>,
}

impl CollectErrors {
    fn line(&mut self, line: &str, root: &Path, out: &mut Vec<Diagnostic>) {
        static HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^_+ ERROR collecting (.+?) _+$").expect("valid regex"));
        static FILE_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^File "(.+)", line (\d+)"#).expect("valid regex"));
        static ENTRY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\S.*?\.py):(\d+): ").expect("valid regex"));
        let line = line.trim_end();
        if line.starts_with(['_', '=', '!']) {
            self.flush(root, out);
            if let Some(captures) = HEADER.captures(line) {
                self.section = Some(CollectError { file: captures[1].replace('\\', "/"), message: None, place: None, entry: None });
            }
            return;
        }
        let Some(section) = &mut self.section else { return };
        if let Some(rest) = line.strip_prefix('E').filter(|rest| rest.is_empty() || rest.starts_with(' ')) {
            let rest = rest.trim();
            if let Some(captures) = FILE_LINE.captures(rest) {
                section.place = Some((captures[1].to_owned(), captures[2].parse().unwrap_or(0)));
            } else if !rest.is_empty() {
                section.message = Some(rest.to_owned());
            }
        } else if let Some(captures) = ENTRY.captures(line)
            && captures[1].replace('\\', "/").ends_with(&section.file)
        {
            section.entry = Some((captures[1].to_owned(), captures[2].parse().unwrap_or(0)));
        }
    }

    fn flush(&mut self, root: &Path, out: &mut Vec<Diagnostic>) {
        let Some(section) = self.section.take() else { return };
        let message = section.message.unwrap_or_else(|| format!("could not collect {}", section.file));
        let (path, line) = section.place.or(section.entry).unwrap_or((section.file, 0));
        out.push(Diagnostic {
            path: Some(resolve(root, &path)),
            line,
            col: 0,
            end: None,
            severity: Severity::Error,
            code: None,
            message,
            source: "pytest",
            related: Vec::new(),
        });
    }
}

/// pytest's JUnit classname and name for a node id: the file's path dotted
/// without `.py`, then the classes; the function (with its parameters).
fn junit_key(id: &str) -> (String, String) {
    let (path, params) = id.find('[').map_or((id, ""), |at| id.split_at(at));
    let mut names: Vec<String> = path.split("::").map(str::to_owned).collect();
    if let Some(file) = names.first_mut() {
        *file = file.replace('/', ".");
        if let Some(stem) = file.strip_suffix(".py") {
            *file = stem.to_owned();
        }
    }
    let mut name = names.pop().unwrap_or_default();
    name.push_str(params);
    (names.join("."), name)
}

/// Reads `pytest -rA -v` output, then the JUnit report.
struct PytestParser {
    root: PathBuf,
    root_name: String,
    report: PathBuf,
    /// The `@file` argument list, deleted at the end.
    args_file: Option<PathBuf>,
    /// The node ids met so far, by their JUnit classname and name.
    ids: HashMap<(String, String), String>,
    /// Ids discovery listed or a [`TestEvent::Discovered`] announced.
    announced: HashSet<String>,
    /// In the short test summary.
    summary: bool,
    errors: CollectErrors,
    diagnostics: Vec<Diagnostic>,
}

impl PytestParser {
    fn new(project: &Project, report: PathBuf) -> Self {
        Self {
            root: project.root.clone(),
            root_name: folder_name(&project.root),
            report,
            args_file: None,
            ids: HashMap::new(),
            announced: HashSet::new(),
            summary: false,
            errors: CollectErrors::default(),
            diagnostics: Vec::new(),
        }
    }

    /// A selected test: discovery listed it.
    fn know(&mut self, id: &str) {
        self.ids.insert(junit_key(id), id.to_owned());
        self.announced.insert(id.to_owned());
    }

    fn finished(&mut self, result: TestResult, out: &mut Vec<TestEvent>) {
        if !self.announced.contains(&result.id) {
            self.announced.insert(result.id.clone());
            self.ids.insert(junit_key(&result.id), result.id.clone());
            out.push(TestEvent::Discovered(case(&result.id, &self.root_name)));
        }
        out.push(TestEvent::Finished(result));
    }

    /// The node id of a JUnit test case: one met in the run, else built from
    /// its file, else from the module path its classname names.
    fn id_of(&self, case: &JunitCase) -> String {
        if let Some(id) = self.ids.get(&(case.classname.clone(), case.name.clone())) {
            return id.clone();
        }
        let segments: Vec<&str> = case.classname.split('.').collect();
        let file = case
            .file
            .as_ref()
            .and_then(|file| relative_path(&self.root, &file.to_string_lossy()))
            .map(|file| {
                let modules = file.trim_end_matches(".py").split('/').count();
                (file, modules)
            })
            .or_else(|| {
                (1..=segments.len()).rev().find_map(|count| {
                    let file = format!("{}.py", segments[..count].join("/"));
                    self.root.join(&file).is_file().then_some((file, count))
                })
            });
        match file {
            Some((file, modules)) => {
                let mut id = file;
                for class in segments.iter().skip(modules) {
                    id.push_str("::");
                    id.push_str(class);
                }
                id.push_str("::");
                id.push_str(&case.name);
                id
            }
            None => format!("{}::{}", case.classname, case.name),
        }
    }
}

impl OutputParser for PytestParser {
    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        static VERBOSE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(\S.*?::.*?) (PASSED|FAILED|ERROR|SKIPPED|XFAIL|XPASS)(?:\s|$)").expect("valid regex"));
        static SUMMARY: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(PASSED|FAILED|ERROR|SKIPPED|XFAIL|XPASS) (\S.*?)(?: - (.*))?$").expect("valid regex"));
        static COLLECTED: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"collected (\d+) items?(?: / \d+ deselected)?(?: / (\d+) selected)?").expect("valid regex"));
        out.push(TestEvent::Line(line.to_owned()));
        let text = dove_build::ansi::strip(line);
        let text = text.trim_end();
        self.errors.line(text, &self.root, &mut self.diagnostics);
        out.extend(self.diagnostics.drain(..).map(TestEvent::Diagnostic));
        if text.starts_with('=') {
            self.summary = text.contains("short test summary info");
            return;
        }
        if let Some(captures) = COLLECTED.captures(text) {
            let count = captures.get(2).unwrap_or_else(|| captures.get(1).expect("group 1"));
            if let Ok(count) = count.as_str().parse() {
                out.push(TestEvent::Plan { count });
            }
            return;
        }
        if self.summary {
            if let Some(captures) = SUMMARY.captures(text)
                && captures[2].contains("::")
                && let Some(outcome) = Outcome::from_word(&captures[1])
            {
                let mut result = TestResult::new(&captures[2], outcome);
                if matches!(&captures[1], "FAILED" | "ERROR") {
                    let message = captures.get(3).map_or("", |message| message.as_str()).to_owned();
                    let (expected, actual) = assertion_values(&message).unzip();
                    result.failure = Some(Failure { message, expected, actual, location: None });
                }
                self.finished(result, out);
            }
            return;
        }
        if let Some(captures) = VERBOSE.captures(text)
            && let Some(outcome) = Outcome::from_word(&captures[2])
        {
            self.finished(TestResult::new(&captures[1], outcome), out);
        }
    }

    fn finish(&mut self, out: &mut Vec<TestEvent>) {
        self.errors.flush(&self.root, &mut self.diagnostics);
        out.extend(self.diagnostics.drain(..).map(TestEvent::Diagnostic));
        if let Some(args) = self.args_file.take() {
            let _ = std::fs::remove_file(args);
        }
        let Ok(xml) = std::fs::read_to_string(&self.report) else { return };
        let _ = std::fs::remove_file(&self.report);
        let cases = match junit::parse(&xml, &self.root) {
            Ok(cases) => cases,
            Err(err) => {
                out.push(TestEvent::Line(err));
                return;
            }
        };
        for case in cases {
            let mut result = TestResult::new(self.id_of(&case), case.outcome);
            result.duration = case.duration;
            result.failure = case.failure;
            result.output = case.output;
            self.finished(result, out);
        }
    }
}

#[cfg(test)]
mod tests {
    //! pytest isn't installed here: the fixtures (`fixtures/pytest`, and
    //! `fixtures/junit/pytest.xml`) are hand-written after pytest 8's
    //! documented `--collect-only -q`, `-rA -v` and xunit1 JUnit output.

    use super::*;

    fn project(root: &str) -> Project {
        Project {
            kind: Kind::Pytest,
            root: PathBuf::from(root),
            name: "shop".into(),
            label: "pytest",
            program: PathBuf::from("C:/work/shop/.venv/Scripts/python.exe"),
            base_args: vec!["-m".into(), "pytest".into()],
            custom: None,
        }
    }

    #[test]
    fn collected_node_ids() {
        let cases = parse_collect(include_str!("../../fixtures/pytest/collect.txt"), "shop");
        assert_eq!(cases.len(), 9);
        let percent = &cases[2];
        assert_eq!(percent.id, "tests/test_cart.py::TestDiscounts::test_percent[10-90]");
        assert_eq!(
            (percent.package.as_str(), percent.module.as_str(), percent.name.as_str()),
            ("tests", "test_cart.py", "TestDiscounts::test_percent[10-90]")
        );
        assert_eq!((cases[7].package.as_str(), cases[7].module.as_str()), ("tests/unit", "test_api.py"));
        assert_eq!((cases[8].package.as_str(), cases[8].name.as_str()), ("shop", "test_smoke"));
    }

    #[test]
    fn pyproject_dependencies_name_pytest() {
        assert!(depends_on_pytest("[project.optional-dependencies]\ntest = [\"pytest>=8\", \"httpx\"]\n"));
        assert!(depends_on_pytest("[dependency-groups]\ndev = [\n    'pytest-asyncio',\n]\n"));
        assert!(depends_on_pytest("[tool.poetry.group.dev.dependencies]\npytest = \"^8.2\"\n"));
        assert!(!depends_on_pytest("[project]\ndependencies = [\"fastapi\"]\n# pytest = later\n"));
        let dir = std::env::temp_dir().join(format!("dove-pytest-deps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"wiki\"\ndependencies = [\"pytest\"]\n").unwrap();
        let found = is_project(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(found, "a pyproject that depends on pytest is a pytest project");
    }

    #[test]
    fn a_worktree_runs_the_main_trees_virtualenv() {
        let base = std::env::temp_dir().join(format!("dove-pytest-worktree-{}", std::process::id()));
        let (main, copy) = (base.join("main"), base.join("copy"));
        std::fs::create_dir_all(main.join(".git/worktrees/copy")).unwrap();
        std::fs::create_dir_all(main.join("app/.venv/bin")).unwrap();
        std::fs::create_dir_all(copy.join("app")).unwrap();
        std::fs::write(main.join(".git/worktrees/copy/commondir"), "../..\n").unwrap();
        std::fs::write(main.join("app/.venv/bin/python"), "").unwrap();
        std::fs::write(copy.join(".git"), format!("gitdir: {}\n", main.join(".git/worktrees/copy").display())).unwrap();
        let found = python(&copy.join("app"));
        let expected = main.join("app/.venv/bin/python");
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(found, Some(expected));
    }

    #[test]
    fn definitions_are_class_aware() {
        let source = include_str!("../../fixtures/pytest/test_cart.py");
        assert_eq!(find_definition(source, &[], "test_total"), Some(10));
        assert_eq!(find_definition(source, &["TestDiscounts"], "test_percent"), Some(17));
        assert_eq!(find_definition(source, &["TestDiscounts"], "test_async"), Some(20));
        assert_eq!(find_definition(source, &["TestRefunds"], "test_percent"), Some(30));
        assert_eq!(find_definition(source, &[], "test_percent"), Some(17));
        assert_eq!(find_definition(source, &["TestMissing"], "test_percent"), None);
    }

    #[test]
    fn collection_errors_become_diagnostics() {
        let text = include_str!("../../fixtures/pytest/collect-errors.txt");
        assert_eq!(parse_collect(text, "shop").len(), 2);
        let diagnostics = collect_errors(text, Path::new("C:/work/shop"));
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(diagnostics[0].message, "SyntaxError: invalid syntax");
        // pytest prints Windows paths, `C:\…` and `tests\…`, here.
        #[cfg(windows)]
        assert_eq!(diagnostics[0].path, Some(PathBuf::from(r"C:\work\shop\tests\test_broken.py")));
        assert_eq!(diagnostics[0].line, 4);
        assert_eq!(diagnostics[1].message, "ModuleNotFoundError: No module named 'requests'");
        #[cfg(windows)]
        assert_eq!(diagnostics[1].path, Some(PathBuf::from("C:/work/shop/tests/test_deps.py")));
        assert_eq!(diagnostics[1].line, 2);
    }

    #[test]
    fn junit_keys() {
        assert_eq!(
            junit_key("tests/test_cart.py::TestDiscounts::test_percent[a::b]"),
            ("tests.test_cart.TestDiscounts".into(), "test_percent[a::b]".into())
        );
        assert_eq!(junit_key("test_root.py::test_smoke"), ("test_root".into(), "test_smoke".into()));
    }

    fn run(parser: &mut PytestParser, text: &str) -> Vec<TestEvent> {
        let mut events = Vec::new();
        for line in text.lines() {
            parser.line(line, &mut events);
        }
        parser.finish(&mut events);
        events
    }

    fn finished(events: &[TestEvent]) -> Vec<&TestResult> {
        events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Finished(result) => Some(result),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn run_output_and_junit_report() {
        let report = report_path("pytest-test", "xml");
        std::fs::write(&report, include_str!("../../fixtures/junit/pytest.xml")).expect("writes the report");
        let mut parser = PytestParser::new(&project("C:/work/shop"), report.clone());
        parser.know("tests/test_cart.py::test_total");
        let events = run(&mut parser, include_str!("../../fixtures/pytest/run.txt"));
        assert!(!report.exists(), "the report is deleted");
        let lines = events.iter().filter(|event| matches!(event, TestEvent::Line(_))).count();
        assert_eq!(lines, include_str!("../../fixtures/pytest/run.txt").lines().count());
        assert!(matches!(events.iter().find(|e| matches!(e, TestEvent::Plan { .. })), Some(TestEvent::Plan { count: 7 })));
        let discovered: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Discovered(case) => Some(case.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(discovered.len(), 6, "every id but the selected one, once: {discovered:?}");

        let results = finished(&events);
        // Live lines first (7), then the summary (6 with node ids), then the report (7).
        assert_eq!(results.len(), 20);
        let live: Vec<(&str, Outcome)> = results[..7].iter().map(|r| (r.id.as_str(), r.outcome)).collect();
        assert_eq!(live[0], ("tests/test_cart.py::test_adds", Outcome::Passed));
        assert_eq!(live[1], ("tests/test_cart.py::test_total", Outcome::Failed));
        assert_eq!(live[4], ("tests/test_cart.py::test_later", Outcome::Skipped));
        assert_eq!(live[5], ("tests/test_cart.py::test_known_bug", Outcome::Passed));
        assert_eq!(live[6], ("tests/test_cart.py::test_db", Outcome::Failed));

        let summary = results[12];
        assert_eq!(summary.id, "tests/test_cart.py::test_total");
        let failure = summary.failure.as_ref().expect("failure");
        assert_eq!((failure.expected.as_deref(), failure.actual.as_deref()), (Some("10000"), Some("9976")));

        let report: Vec<&TestResult> = results[13..].to_vec();
        let ids: Vec<&str> = report.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "tests/test_cart.py::test_adds",
                "tests/test_cart.py::test_total",
                "tests/test_cart.py::TestDiscounts::test_percent[10-90]",
                "tests/test_cart.py::TestDiscounts::test_percent[50-50]",
                "tests/test_cart.py::test_later",
                "tests/test_cart.py::test_known_bug",
                "tests/test_cart.py::test_db",
            ]
        );
        let total = report[1];
        assert_eq!(total.duration, Some(std::time::Duration::from_millis(2)));
        assert_eq!(total.output, ["computing total"]);
        let failure = total.failure.as_ref().expect("failure");
        assert_eq!((failure.expected.as_deref(), failure.actual.as_deref()), (Some("10000"), Some("9976")));
        assert_eq!(failure.location, Some(Location::new("C:/work/shop/tests/test_cart.py", 12, 0)));
        assert_eq!(report[5].outcome, Outcome::Passed);
        assert_eq!(report[6].outcome, Outcome::Failed);
    }

    #[test]
    fn summary_stands_in_for_a_missing_report() {
        let mut parser = PytestParser::new(&project("C:/work/shop"), report_path("pytest-missing", "xml"));
        let events = run(
            &mut parser,
            "=== short test summary info ===\nFAILED tests/a.py::test_b - AssertionError: assert 1 == 2\nSKIPPED [1] tests\\a.py:3: later\n",
        );
        let results = finished(&events);
        assert_eq!(results.len(), 1);
        let failure = results[0].failure.as_ref().expect("failure");
        assert_eq!(failure.message, "AssertionError: assert 1 == 2");
        assert_eq!((failure.expected.as_deref(), failure.actual.as_deref()), (Some("2"), Some("1")));
    }

    #[test]
    fn junit_ids_without_a_known_node_id() {
        let parser = PytestParser::new(&project("C:/work/shop"), PathBuf::new());
        let case = JunitCase {
            suite: "pytest".into(),
            classname: "tests.unit.test_api.TestGet".into(),
            name: "test_one[x]".into(),
            file: Some(PathBuf::from("C:/work/shop/tests/unit/test_api.py")),
            line: Some(3),
            outcome: Outcome::Passed,
            duration: None,
            failure: None,
            output: Vec::new(),
        };
        assert_eq!(parser.id_of(&case), "tests/unit/test_api.py::TestGet::test_one[x]");
    }

    #[test]
    fn plans() {
        let project = project("C:/work/shop");
        let all = PytestRunner.plan(&project, Selection::All).expect("plans");
        let args = &all.steps[0].args;
        assert_eq!(&args[..7], ["-m", "pytest", "-rA", "-v", "-p", "no:cacheprovider", "-o"]);
        assert!(args.last().is_some_and(|arg| arg.starts_with("--junitxml=")));

        let cases = parse_collect(include_str!("../../fixtures/pytest/collect.txt"), "shop");
        let some = PytestRunner.plan(&project, Selection::Cases(&cases[2..4])).expect("plans");
        let args = &some.steps[0].args;
        assert_eq!(
            &args[args.len() - 2..],
            ["tests/test_cart.py::TestDiscounts::test_percent[10-90]", "tests/test_cart.py::TestDiscounts::test_percent[50-50]"]
        );

        let debug = PytestRunner.debug(&project, &cases[1]).expect("debugs");
        assert_eq!(debug.display(), "python -m pytest --trace -p no:cacheprovider tests/test_cart.py::test_total");

        let target = PytestRunner.debug_target(&project, &cases[1]).expect("a target");
        assert_eq!(
            target,
            DebugTarget::PythonModule {
                python: PathBuf::from("C:/work/shop/.venv/Scripts/python.exe"),
                module: "pytest".into(),
                args: vec!["-p".into(), "no:cacheprovider".into(), "tests/test_cart.py::test_total".into()],
                cwd: PathBuf::from("C:/work/shop"),
            }
        );
    }
}
