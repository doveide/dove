//! go: `go test`. Discovery asks every package of the module for its tests
//! (`go test -list . -json ./...`) and finds the `_test.go` file each is
//! defined in; runs read `go test -json`'s test2json events, where subtests
//! (`TestGetOrder/missing_id`) show up as they run.
//!
//! Ids are the package's import path and the test's name, separated by
//! `\u{1f}`.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use dove_build::{BuildEvent, Severity, Tool};
use serde::Deserialize;

use crate::{
    Command, DebugTarget, Discovery, Failure, Kind, Location, OutputParser, Outcome, Project, RunPlan, Selection,
    TestCase, TestEvent, TestResult, TestRunner,
};

pub struct GoRunner;

/// Separates an id's package and test name.
const SEP: char = '\u{1f}';

impl TestRunner for GoRunner {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Go]
    }

    fn detect(&self, dirs: &[PathBuf]) -> Vec<Project> {
        let mut go: Option<Option<PathBuf>> = None;
        let mut projects = Vec::new();
        for dir in dirs {
            let Some(module) = Module::read(dir) else {
                continue;
            };
            let Some(program) = go.get_or_insert_with(|| dove_os::paths::find_program("go")).clone() else {
                return Vec::new();
            };
            projects.push(Project {
                kind: Kind::Go,
                root: dir.clone(),
                name: module.path,
                label: Kind::Go.label(),
                program,
                base_args: Vec::new(),
                custom: None,
            });
        }
        projects
    }

    fn discover(&self, project: &Project) -> Result<Discovery, String> {
        let root = &project.root;
        let list = Command::new(&project.program, root).args(["test", "-list", ".", "-json", "./..."]);
        let out = crate::output(&list)?;
        let listed = parse_list(&out.stdout);
        let diagnostics = build_errors(&out.stdout, root);
        if listed.is_empty() && diagnostics.is_empty() && !out.success {
            let text = if out.stderr.trim().is_empty() { &out.stdout } else { &out.stderr };
            return Err(tail(text));
        }
        let module = Module::of(root);
        let mut files = TestFiles::default();
        let cases = listed
            .into_iter()
            .map(|(package, test)| case(&module, &mut files, package, test))
            .collect();
        Ok(Discovery { cases, diagnostics, ..Discovery::default() })
    }

    fn plan(&self, project: &Project, selection: Selection<'_>) -> Result<RunPlan, String> {
        let root = &project.root;
        let test = || Command::new(&project.program, root).args(["test", "-json"]);
        let (steps, planned) = match selection {
            Selection::All => (vec![test().arg("./...")], None),
            Selection::Cases(cases) => {
                // Per package: the top-level tests in one step; a subtest
                // needs a pattern of its own (`-run` applies per level).
                let mut packages: Vec<(&str, Vec<&str>, Vec<&str>)> = Vec::new();
                for case in cases {
                    let (package, name) =
                        case.id.split_once(SEP).ok_or_else(|| format!("{} is not a go test id", case.id))?;
                    let at = match packages.iter().position(|(p, _, _)| *p == package) {
                        Some(at) => at,
                        None => {
                            packages.push((package, Vec::new(), Vec::new()));
                            packages.len() - 1
                        }
                    };
                    let (_, top, sub) = &mut packages[at];
                    if name.contains('/') { sub.push(name) } else { top.push(name) }
                }
                let mut steps = Vec::new();
                for (package, top, sub) in packages {
                    if !top.is_empty() {
                        let names: Vec<String> = top.iter().map(|name| regex::escape(name)).collect();
                        steps.push(test().args(["-run", &format!("^({})$", names.join("|")), package]));
                    }
                    for name in sub {
                        steps.push(test().args(["-run", &run_pattern(name), package]));
                    }
                }
                (steps, u32::try_from(cases.len()).ok())
            }
        };
        let module = Module::of(root);
        Ok(RunPlan {
            steps,
            parser: Box::new(GoParser::new(module, planned)),
        })
    }

    fn debug(&self, project: &Project, case: &TestCase) -> Result<Command, String> {
        let (package, name) = case.id.split_once(SEP).ok_or_else(|| format!("{} is not a go test id", case.id))?;
        let dlv = dove_os::paths::find_program("dlv").ok_or(
            "Delve (dlv) is not installed: go install github.com/go-delve/delve/cmd/dlv@latest",
        )?;
        let dir = Module::of(&project.root).package_dir(package);
        Ok(Command::new(dlv, &dir).args(["test", ".", "--", "-test.run", &run_pattern(name)]))
    }

    fn debug_target(&self, project: &Project, case: &TestCase) -> Result<DebugTarget, String> {
        test_target(&Module::of(&project.root), case)
    }
}

/// Delve's `mode: test` launch of the package `case` is in, running just it.
fn test_target(module: &Module, case: &TestCase) -> Result<DebugTarget, String> {
    let (package, name) = case.id.split_once(SEP).ok_or_else(|| format!("{} is not a go test id", case.id))?;
    Ok(DebugTarget::GoTest {
        package_dir: module.package_dir(package),
        args: vec!["-test.run".to_owned(), run_pattern(name)],
    })
}

/// `-run`'s pattern for exactly the test `name` (`^TestA$/^sub$`).
fn run_pattern(name: &str) -> String {
    name.split('/').map(|level| format!("^{}$", regex::escape(level))).collect::<Vec<_>>().join("/")
}

/// The last lines of a failed command's output, as its error.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(8)..].join("\n");
    if tail.is_empty() { "go test failed without saying why".into() } else { tail }
}

/// A Go module: its folder and path (`go.mod`'s `module`).
#[derive(Clone, Debug)]
struct Module {
    root: PathBuf,
    path: String,
}

impl Module {
    /// The module in `dir`, or (without a readable `go.mod`) the folder
    /// with no module path.
    fn of(dir: &Path) -> Module {
        Module::read(dir).unwrap_or_else(|| Module {
            root: dir.to_path_buf(),
            path: String::new(),
        })
    }

    fn read(dir: &Path) -> Option<Module> {
        let manifest = std::fs::read_to_string(dir.join("go.mod")).ok()?;
        let path = manifest
            .lines()
            .find_map(|line| line.trim().strip_prefix("module "))?
            .trim()
            .trim_matches('"')
            .to_owned();
        Some(Module {
            root: dir.to_path_buf(),
            path,
        })
    }

    /// The folder of the package with import path `package`.
    fn package_dir(&self, package: &str) -> PathBuf {
        match package.strip_prefix(self.path.as_str()) {
            Some(rest) if !self.path.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
                rest.split('/').filter(|part| !part.is_empty()).fold(self.root.clone(), |dir, part| dir.join(part))
            }
            _ => self.root.clone(),
        }
    }
}

/// One test2json event.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Event {
    action: String,
    package: Option<String>,
    import_path: Option<String>,
    test: Option<String>,
    output: Option<String>,
    elapsed: Option<f64>,
}

/// The tests `go test -list . -json` printed, as (package, name), in order;
/// benchmarks left out.
fn parse_list(text: &str) -> Vec<(String, String)> {
    let mut tests = Vec::new();
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<Event>(line) else {
            continue;
        };
        if event.action != "output" || event.test.is_some() {
            continue;
        }
        let (Some(package), Some(output)) = (event.package, event.output) else {
            continue;
        };
        let name = output.trim_end();
        let test = ["Test", "Example", "Fuzz"].iter().any(|prefix| name.starts_with(prefix));
        if test && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            tests.push((package, name.to_owned()));
        }
    }
    tests
}

/// The compile errors in `go test -json` output (`build-output` events and
/// stray compiler lines), relative to `root`.
fn build_errors(text: &str, root: &Path) -> Vec<dove_build::Diagnostic> {
    let mut parser = dove_build::Parser::new(Tool::GoTest, root);
    let mut events = Vec::new();
    for line in text.lines() {
        parser.line(line, &mut events);
    }
    parser.finish(&mut events);
    let mut diagnostics: Vec<dove_build::Diagnostic> = Vec::new();
    for event in events {
        if let BuildEvent::Diagnostic(diagnostic) = event
            && diagnostic.severity == Severity::Error
            && !diagnostics.contains(&diagnostic)
        {
            diagnostics.push(diagnostic);
        }
    }
    diagnostics
}

/// Where each package's top-level test functions are: file name and line,
/// by function name, read once per package folder.
#[derive(Default)]
struct TestFiles {
    dirs: HashMap<PathBuf, HashMap<String, (String, u32)>>,
}

impl TestFiles {
    fn find(&mut self, dir: &Path, function: &str) -> Option<&(String, u32)> {
        self.dirs.entry(dir.to_path_buf()).or_insert_with(|| scan(dir)).get(function)
    }
}

/// `func Name(` lines in a folder's `_test.go` files.
fn scan(dir: &Path) -> HashMap<String, (String, u32)> {
    let mut functions = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return functions;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with("_test.go"))
        .collect();
    files.sort();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        for (index, line) in text.lines().enumerate() {
            let Some(rest) = line.strip_prefix("func ") else {
                continue;
            };
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
            if end > 0 && rest[end..].starts_with(['(', '[']) {
                functions.entry(rest[..end].to_owned()).or_insert((file.clone(), index as u32 + 1));
            }
        }
    }
    functions
}

/// What the explorer lists for the test `name` (a subtest's module and
/// location are its top-level test's).
fn case(module: &Module, files: &mut TestFiles, package: String, name: String) -> TestCase {
    let dir = module.package_dir(&package);
    let function = name.split('/').next().unwrap_or(&name);
    let found = files.find(&dir, function);
    let (file, location) = match found {
        Some((file, line)) => (file.clone(), Some(Location::new(dir.join(file), *line, 6))),
        None => (String::new(), None),
    };
    TestCase {
        id: format!("{package}{SEP}{name}"),
        package,
        module: file,
        name,
        location,
    }
}

/// A test's output so far.
#[derive(Default)]
struct Running {
    output: Vec<String>,
    /// A subtest of it failed.
    failed_subtest: Option<String>,
}

/// Turns `go test -json` output into events.
struct GoParser {
    module: Module,
    planned: Option<u32>,
    diagnostics: dove_build::Parser,
    build: Vec<BuildEvent>,
    files: TestFiles,
    running: HashMap<String, Running>,
    /// Ids already reported as discovered this run.
    seen: HashSet<String>,
}

impl GoParser {
    fn new(module: Module, planned: Option<u32>) -> Self {
        Self {
            diagnostics: dove_build::Parser::new(Tool::GoTest, &module.root),
            module,
            planned,
            build: Vec::new(),
            files: TestFiles::default(),
            running: HashMap::new(),
            seen: HashSet::new(),
        }
    }

    /// Let the build-error parser see `line`, keeping only its diagnostics.
    fn diagnose(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        self.diagnostics.line(line, &mut self.build);
        for event in self.build.drain(..) {
            if let BuildEvent::Diagnostic(diagnostic) = event {
                out.push(TestEvent::Diagnostic(diagnostic));
            }
        }
    }

    fn discovered(&mut self, package: &str, test: &str, id: &str, out: &mut Vec<TestEvent>) {
        if self.seen.insert(id.to_owned()) {
            let case = case(&self.module, &mut self.files, package.to_owned(), test.to_owned());
            out.push(TestEvent::Discovered(case));
        }
    }

    fn event(&mut self, event: Event, line: &str, out: &mut Vec<TestEvent>) {
        let text = event.output.as_deref().map(|output| output.trim_end_matches(['\n', '\r']));
        if let Some(text) = text {
            out.push(TestEvent::Line(text.to_owned()));
        }
        let package = event.package.or(event.import_path).unwrap_or_default();
        let Some(test) = event.test else {
            // Package events: compile errors and the package's verdict.
            if event.action == "build-output" || event.action == "output" {
                self.diagnose(line, out);
            }
            return;
        };
        let id = format!("{package}{SEP}{test}");
        match event.action.as_str() {
            "run" => {
                self.discovered(&package, &test, &id, out);
                self.running.insert(id.clone(), Running::default());
                out.push(TestEvent::Started { id });
            }
            "output" => {
                let Some(text) = text else { return };
                let bookkeeping = ["=== RUN", "=== PAUSE", "=== CONT", "=== NAME", "--- PASS:", "--- FAIL:", "--- SKIP:"]
                    .iter()
                    .any(|prefix| text.trim_start().starts_with(prefix));
                if !bookkeeping {
                    self.running.entry(id).or_default().output.push(text.to_owned());
                }
            }
            "pass" | "fail" | "skip" => {
                self.discovered(&package, &test, &id, out);
                let outcome = match event.action.as_str() {
                    "pass" => Outcome::Passed,
                    "fail" => Outcome::Failed,
                    _ => Outcome::Skipped,
                };
                let running = self.running.remove(&id).unwrap_or_default();
                let mut result = TestResult::new(id, outcome);
                result.duration = event.elapsed.filter(|secs| secs.is_finite() && *secs >= 0.0).map(Duration::from_secs_f64);
                if outcome == Outcome::Failed {
                    let dir = self.module.package_dir(&package);
                    let mut failure = parse_failure(&running.output, &dir);
                    if failure.message.is_empty() {
                        failure.message = match &running.failed_subtest {
                            Some(subtest) => format!("subtest {subtest} failed"),
                            None => "test failed".into(),
                        };
                    }
                    result.failure = Some(failure);
                    if let Some((parent, _)) = test.rsplit_once('/') {
                        self.running.entry(format!("{package}{SEP}{parent}")).or_default().failed_subtest =
                            Some(test.clone());
                    }
                }
                result.output = running.output;
                out.push(TestEvent::Finished(result));
            }
            _ => {}
        }
    }
}

impl OutputParser for GoParser {
    fn step(&mut self, index: usize, out: &mut Vec<TestEvent>) {
        if index == 0
            && let Some(count) = self.planned
        {
            out.push(TestEvent::Plan { count });
        }
    }

    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        match line.starts_with('{').then(|| serde_json::from_str::<Event>(line).ok()).flatten() {
            Some(event) => self.event(event, line, out),
            None => {
                out.push(TestEvent::Line(line.to_owned()));
                self.diagnose(line, out);
            }
        }
    }

    fn finish(&mut self, out: &mut Vec<TestEvent>) {
        self.diagnostics.finish(&mut self.build);
        for event in self.build.drain(..) {
            if let BuildEvent::Diagnostic(diagnostic) = event {
                out.push(TestEvent::Diagnostic(diagnostic));
            }
        }
    }
}

/// `    orders_test.go:42: message`: the file, line and message.
fn log_line(line: &str) -> Option<(&str, u32, &str)> {
    let trimmed = line.trim_start();
    let at = trimmed.find(".go:")?;
    let file = &trimmed[..at + 3];
    if file.contains(char::is_whitespace) || !line.starts_with([' ', '\t']) {
        return None;
    }
    let (number, message) = trimmed[at + 4..].split_once(':')?;
    Some((file, number.parse().ok()?, message.strip_prefix(' ').unwrap_or(message)))
}

/// Why a Go test failed, out of its output: a panic, a testify assertion,
/// an example's got/want, or its last `file.go:line: message`.
fn parse_failure(output: &[String], dir: &Path) -> Failure {
    if let Some(at) = output.iter().position(|line| line.starts_with("panic: ")) {
        let message = output[at]["panic: ".len()..].trim_end_matches(" [recovered]").to_owned();
        // The first stack frame in the package's own files.
        let location = output[at..].iter().find_map(|line| {
            let frame = line.strip_prefix('\t')?;
            let (path, rest) = frame.rsplit_once(".go:")?;
            let path = PathBuf::from(format!("{path}.go"));
            let number = rest.split_whitespace().next()?.parse().ok()?;
            (path.starts_with(dir) || same_dir(&path, dir)).then(|| Location::new(path, number, 0))
        });
        return Failure {
            message: message.trim_end_matches(" [recovered, repanicked]").to_owned(),
            location,
            ..Failure::default()
        };
    }
    if let Some(at) = output.iter().position(|line| line == "got:") {
        let want = output.iter().position(|line| line == "want:").unwrap_or(output.len());
        let (got, wanted) = if want > at {
            (&output[at + 1..want], output.get(want + 1..).unwrap_or_default())
        } else {
            (&output[at + 1..], &[][..])
        };
        return Failure {
            message: "example output differs".into(),
            actual: Some(got.join("\n")),
            expected: Some(wanted.join("\n")),
            ..Failure::default()
        };
    }
    // The last logged message, with the lines that continue it.
    let Some(start) = output.iter().rposition(|line| log_line(line).is_some()) else {
        return Failure::default();
    };
    let Some((file, number, first)) = log_line(&output[start]) else {
        return Failure::default();
    };
    let mut failure = Failure {
        location: Some(Location::new(crate::resolve(dir, file), number, 0)),
        ..Failure::default()
    };
    let mut message: Vec<String> = Vec::new();
    if !first.trim().is_empty() {
        message.push(first.trim_end().to_owned());
    }
    let mut testify = false;
    for line in output[start + 1..].iter().take_while(|line| line.starts_with("        ")) {
        let text = line.trim_start_matches([' ', '\t']).trim_end();
        let field = |label: &str| {
            text.strip_prefix(label)
                .and_then(|rest| rest.trim_start().strip_prefix(':'))
                .map(|value| value.trim().to_owned())
        };
        if let Some(value) = field("Error Trace") {
            testify = true;
            if let Some((path, number)) = value.rsplit_once(':')
                && let Ok(number) = number.parse()
            {
                failure.location = Some(Location::new(crate::resolve(dir, path), number, 0));
            }
        } else if let Some(value) = field("Error") {
            testify = true;
            message.push(value.trim_end_matches(':').to_owned());
        } else if let Some(value) = field("expected") {
            failure.expected = Some(value);
        } else if let Some(value) = field("actual") {
            failure.actual = Some(value);
        } else if let Some(value) = field("Messages") {
            message.push(value);
        } else if testify {
            // `Test:`, diffs and the like: not the message.
        } else {
            message.push(text.to_owned());
        }
    }
    failure.message = message.join(if testify { ": " } else { "\n" });
    failure
}

/// Whether `path` (as a stack trace prints it, with `/`) is in `dir`.
fn same_dir(path: &Path, dir: &Path) -> bool {
    let normal = |path: &Path| path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    path.parent().is_some_and(|parent| normal(parent) == normal(dir))
}

#[cfg(test)]
mod tests {
    //! Fixtures are real `go test -json` output (go 1.26 on Windows) of a
    //! scratch module `example.com/shop` with packages `shop` (a passing,
    //! a skipped, an example and a fuzz test), `orders` (subtests, parallel
    //! subtests, a panic), `cart` (testify's assert.Equal and a failing
    //! example), `empty` and `util` (no tests), and `broken` (a compile
    //! error).

    use super::*;

    const ROOT: &str = "C:/Users/dev/AppData/Local/Temp/dt-native/go/shop";

    fn module() -> Module {
        Module {
            root: PathBuf::from(ROOT),
            path: "example.com/shop".into(),
        }
    }

    fn id(package: &str, test: &str) -> String {
        format!("example.com/shop{package}{SEP}{test}")
    }

    fn run(text: &str) -> Vec<TestEvent> {
        let mut parser = GoParser::new(module(), None);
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
    fn list_names_tests_by_package() {
        let tests = parse_list(include_str!("../../fixtures/go/list.jsonl"));
        let names: Vec<(&str, &str)> = tests.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
        assert_eq!(
            names,
            [
                ("example.com/shop/orders", "TestGetOrder"),
                ("example.com/shop/orders", "TestSlow"),
                ("example.com/shop/orders", "TestParallel"),
                ("example.com/shop/orders", "TestPanics"),
                ("example.com/shop", "TestTotal"),
                ("example.com/shop", "TestSkipped"),
                ("example.com/shop", "FuzzTotal"),
                ("example.com/shop", "ExampleTotal"),
            ]
        );
    }

    #[test]
    fn cases_point_at_their_test_files() {
        let dir = std::env::temp_dir().join(format!("dove-tests-go-{}", std::process::id()));
        let orders = dir.join("orders");
        std::fs::create_dir_all(&orders).expect("scratch folder");
        std::fs::write(
            orders.join("orders_test.go"),
            "package orders\n\nimport \"testing\"\n\nfunc TestGetOrder(t *testing.T) {\n}\n",
        )
        .expect("orders_test.go");
        std::fs::write(orders.join("parallel_test.go"), "package orders\n\nfunc TestParallel(t *testing.T) {}\n")
            .expect("parallel_test.go");
        let module = Module {
            root: dir.clone(),
            path: "example.com/shop".into(),
        };
        let mut files = TestFiles::default();
        let get = case(&module, &mut files, "example.com/shop/orders".into(), "TestGetOrder".into());
        assert_eq!(get.id, id("/orders", "TestGetOrder"));
        assert_eq!((get.package.as_str(), get.module.as_str(), get.name.as_str()), ("example.com/shop/orders", "orders_test.go", "TestGetOrder"));
        assert_eq!(get.location, Some(Location::new(orders.join("orders_test.go"), 5, 6)));
        let sub = case(&module, &mut files, "example.com/shop/orders".into(), "TestParallel/b".into());
        assert_eq!((sub.module.as_str(), sub.location.map(|l| l.line)), ("parallel_test.go", Some(3)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_folders() {
        let module = module();
        assert_eq!(module.package_dir("example.com/shop"), PathBuf::from(ROOT));
        assert_eq!(module.package_dir("example.com/shop/orders"), PathBuf::from(ROOT).join("orders"));
        assert_eq!(module.package_dir("example.com/shopping"), PathBuf::from(ROOT));
    }

    #[test]
    fn run_of_every_package() {
        let events = run(include_str!("../../fixtures/go/run_all.jsonl"));
        let found = result(&events, &id("/orders", "TestGetOrder/found"));
        assert_eq!(found.outcome, Outcome::Passed);
        let missing = result(&events, &id("/orders", "TestGetOrder/missing_id"));
        assert_eq!(missing.outcome, Outcome::Failed);
        assert_eq!(missing.duration, Some(Duration::ZERO));
        let failure = missing.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Get(\"\") error = missing id, want nil");
        let location = failure.location.as_ref().expect("location");
        assert_eq!(location.path, PathBuf::from(ROOT).join("orders").join("orders_test.go"));
        assert_eq!(location.line, 19);
        assert_eq!(missing.output, ["    orders_test.go:16: looking up an empty id", "    orders_test.go:19: Get(\"\") error = missing id, want nil"]);
        let parent = result(&events, &id("/orders", "TestGetOrder"));
        assert_eq!(parent.failure.as_ref().map(|f| f.message.as_str()), Some("subtest TestGetOrder/missing_id failed"));

        let slow = result(&events, &id("/orders", "TestSlow"));
        assert_eq!((slow.outcome, slow.duration), (Outcome::Passed, Some(Duration::from_millis(20))));
        let parallel = result(&events, &id("/orders", "TestParallel/b"));
        assert_eq!(parallel.failure.as_ref().map(|f| f.message.as_str()), Some("b broke"));
        let panics = result(&events, &id("/orders", "TestPanics"));
        let failure = panics.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "assignment to entry in nil map");
        assert_eq!(failure.location.as_ref().map(|l| l.line), Some(18));
        let skipped = result(&events, &id("", "TestSkipped"));
        assert_eq!(skipped.outcome, Outcome::Skipped);
        assert_eq!(skipped.output, ["    shop_test.go:15: needs a database"]);
        assert_eq!(result(&events, &id("", "FuzzTotal/seed#0")).outcome, Outcome::Passed);
        assert_eq!(result(&events, &id("", "ExampleTotal")).outcome, Outcome::Passed);

        // Each test is announced before it starts.
        let discovered: Vec<&TestCase> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Discovered(case) => Some(case),
                _ => None,
            })
            .collect();
        assert!(discovered.iter().any(|case| case.name == "TestGetOrder/missing_id" && case.package == "example.com/shop/orders"));
        let started = events.iter().filter(|e| matches!(e, TestEvent::Started { .. })).count();
        let finished = events.iter().filter(|e| matches!(e, TestEvent::Finished(_))).count();
        assert_eq!((started, finished, discovered.len()), (13, 13, 13));
        assert!(events.iter().any(|e| matches!(e, TestEvent::Line(line) if line == "FAIL\texample.com/shop/orders\t0.878s")));
        assert!(!events.iter().any(|e| matches!(e, TestEvent::Diagnostic(_))));
    }

    #[test]
    fn testify_and_example_failures() {
        let events = run(include_str!("../../fixtures/go/run_testify.jsonl"));
        let count = result(&events, &id("/cart", "TestCount"));
        assert_eq!(count.duration, Some(Duration::from_millis(20)));
        let failure = count.failure.as_ref().expect("failure");
        assert_eq!(failure.message, "Not equal: items counted");
        assert_eq!((failure.expected.as_deref(), failure.actual.as_deref()), (Some("3"), Some("2")));
        let location = failure.location.as_ref().expect("location");
        assert_eq!(location.line, 11);
        // testify names the file by its absolute path, `C:/…` here.
        #[cfg(windows)]
        assert_eq!(location.path, PathBuf::from(format!("{ROOT}/cart/cart_test.go")));
        let example = result(&events, &id("/cart", "ExampleCount"));
        let failure = example.failure.as_ref().expect("failure");
        assert_eq!((failure.actual.as_deref(), failure.expected.as_deref()), (Some("0"), Some("1")));
    }

    #[test]
    fn build_failures_are_diagnostics() {
        let events = run(include_str!("../../fixtures/go/run_build_fail.jsonl"));
        let diagnostics: Vec<&dove_build::Diagnostic> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Diagnostic(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .collect();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!((diagnostics[0].line, diagnostics[0].col), (4, 9));
        assert!(diagnostics[0].message.starts_with("cannot use \"42\""));
        assert!(!events.iter().any(|e| matches!(e, TestEvent::Finished(_))));
        assert_eq!(build_errors(include_str!("../../fixtures/go/run_build_fail.jsonl"), Path::new(ROOT)).len(), 1);
    }

    fn project() -> Project {
        Project {
            kind: Kind::Go,
            root: PathBuf::from(ROOT),
            name: "example.com/shop".into(),
            label: "go test",
            program: "go".into(),
            base_args: Vec::new(),
            custom: None,
        }
    }

    #[test]
    fn debug_target_runs_one_test_under_delve() {
        let case = |id: String| TestCase {
            id,
            package: String::new(),
            module: String::new(),
            name: String::new(),
            location: None,
        };
        let target = test_target(&module(), &case(id("/orders", "TestGetOrder/missing_id"))).expect("target");
        assert_eq!(
            target,
            DebugTarget::GoTest {
                package_dir: PathBuf::from(ROOT).join("orders"),
                args: vec!["-test.run".into(), "^TestGetOrder$/^missing_id$".into()],
            }
        );
        let target = test_target(&module(), &case(id("", "TestTotal"))).expect("target");
        assert!(matches!(target, DebugTarget::GoTest { package_dir, args } if package_dir == Path::new(ROOT) && args[1] == "^TestTotal$"));
    }

    #[test]
    fn plans() {
        let all = GoRunner.plan(&project(), Selection::All).expect("plan");
        assert_eq!(all.steps.len(), 1);
        assert_eq!(all.steps[0].args, ["test", "-json", "./..."]);
        let case = |id: String| TestCase {
            id,
            package: String::new(),
            module: String::new(),
            name: String::new(),
            location: None,
        };
        let cases = [
            case(id("/orders", "TestGetOrder")),
            case(id("/orders", "TestSlow")),
            case(id("/orders", "TestGetOrder/missing_id")),
            case(id("", "FuzzTotal/seed#0")),
        ];
        let plan = GoRunner.plan(&project(), Selection::Cases(&cases)).expect("plan");
        let args: Vec<Vec<String>> = plan.steps.iter().map(|step| step.args.clone()).collect();
        assert_eq!(
            args,
            [
                vec!["test", "-json", "-run", "^(TestGetOrder|TestSlow)$", "example.com/shop/orders"],
                vec!["test", "-json", "-run", "^TestGetOrder$/^missing_id$", "example.com/shop/orders"],
                vec!["test", "-json", "-run", r"^FuzzTotal$/^seed\#0$", "example.com/shop"],
            ]
        );
    }
}
