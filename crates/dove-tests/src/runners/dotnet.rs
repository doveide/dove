//! `dotnet test`: xUnit, NUnit and MSTest projects through VSTest.
//!
//! A project is a `.csproj`, `.fsproj` or `.vbproj` that references
//! `Microsoft.NET.Test.Sdk` (or uses `MSTest.Sdk`, or says
//! `<IsTestProject>true`), found in the scanned folders or listed by a
//! solution there. Discovery reads `dotnet test --list-tests`; runs stream
//! the console logger at normal verbosity (`  Passed Ns.Class.Method
//! [3 ms]` and the failure blocks after it) and finish with the TRX report
//! they write, which carries the full results. Tests are identified by
//! their VSTest display name, which is what both the list and the results
//! print: `Ns.Class.Method(args)` for xUnit, the bare method name for
//! MSTest and NUnit (whose class is then looked up in the sources).

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use dove_build::{BuildEvent, Diagnostic, Severity, Tool};
use regex::Regex;

use crate::{
    Command, DebugTarget, Discovery, Failure, Kind, Location, Outcome, OutputParser, Project, RunPlan, Selection,
    TestCase, TestEvent, TestResult, TestRunner, resolve,
};

pub struct DotnetRunner;

/// What `--list-tests` prints before the test names.
const LIST_HEADER: &str = "The following Tests are available:";

impl TestRunner for DotnetRunner {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Dotnet]
    }

    fn detect(&self, dirs: &[PathBuf]) -> Vec<Project> {
        let Some(dotnet) = dove_os::paths::find_program("dotnet") else {
            return Vec::new();
        };
        let mut files = Vec::new();
        for dir in dirs {
            let Ok(entries) = fs::read_dir(dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                match extension(&path).as_str() {
                    "csproj" | "fsproj" | "vbproj" => files.push(path),
                    "sln" | "slnx" => files.extend(solution_projects(&path)),
                    _ => {}
                }
            }
        }
        files.sort();
        files.dedup();
        files
            .into_iter()
            .filter(|file| is_test_project(file))
            .map(|file| project(&dotnet, &file))
            .collect()
    }

    fn discover(&self, project: &Project) -> Result<Discovery, String> {
        let command = Command::new(&project.program, &project.root)
            .arg("test")
            .args(&project.base_args)
            .args(["--list-tests", "--nologo"]);
        let output = crate::output(&command)?;
        let text = format!("{}\n{}", output.stdout, output.stderr);
        let (names, listed) = parse_list(&text);
        let diagnostics = build_diagnostics(&text, &project.root);
        // A failure with compile errors shows them; any other (no SDK, a
        // broken project) shows what dotnet said.
        let compile_errors = diagnostics.iter().any(|diagnostic| diagnostic.path.is_some());
        if !listed && !compile_errors && !output.success {
            return Err(format!("`{}` failed:\n{}", command.display(), text.trim()));
        }
        let index = SourceIndex::scan(&project.root);
        let cases = names
            .iter()
            .map(|name| test_case(name, &project.name, &index))
            .collect();
        Ok(Discovery { cases, diagnostics, ..Discovery::default() })
    }

    fn plan(&self, project: &Project, selection: Selection<'_>) -> Result<RunPlan, String> {
        let trx = report_path();
        let mut command = Command::new(&project.program, &project.root)
            .arg("test")
            .args(&project.base_args)
            .arg("--logger")
            .arg(format!("trx;LogFileName={}", trx.display()))
            .args(["--logger", "console;verbosity=normal"]);
        let mut steps = Vec::new();
        match selection {
            Selection::All => steps.push(command),
            Selection::Cases(cases) => {
                // Nothing selected runs nothing (an empty filter runs all).
                if !cases.is_empty() {
                    command = command.arg("--filter").arg(filter(cases));
                    steps.push(command);
                }
            }
        }
        Ok(RunPlan {
            steps,
            parser: Box::new(DotnetParser::new(&project.root, &project.name, trx)),
        })
    }

    fn debug(&self, project: &Project, case: &TestCase) -> Result<Command, String> {
        if !project.program.is_file() {
            return Err(format!("{} is not installed", project.program.display()));
        }
        // The test host waits for a debugger to attach and prints its
        // process id.
        Ok(Command::new(&project.program, &project.root)
            .arg("test")
            .args(&project.base_args)
            .arg("--filter")
            .arg(filter(std::slice::from_ref(case)))
            .env("VSTEST_HOST_DEBUG", "1"))
    }

    /// The same waiting `dotnet test` as [`DotnetRunner::debug`], for dove
    /// to read the host's `Process Id: N` and attach netcoredbg.
    fn debug_target(&self, project: &Project, case: &TestCase) -> Result<DebugTarget, String> {
        self.debug(project, case)
            .map(|command| DebugTarget::DotnetHost { command })
    }
}

/// The project for test project file `file`: run from its folder, with the
/// file as `dotnet test`'s argument.
fn project(dotnet: &Path, file: &Path) -> Project {
    let root = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
    Project {
        kind: Kind::Dotnet,
        name: file
            .file_stem()
            .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned()),
        root,
        label: Kind::Dotnet.label(),
        program: dotnet.to_path_buf(),
        base_args: vec![file.to_string_lossy().into_owned()],
        custom: None,
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Whether the project file at `path` is a test project.
fn is_test_project(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| is_test_project_text(&text))
}

fn is_test_project_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("microsoft.net.test.sdk")
        || text.contains("mstest.sdk")
        || text.contains("<istestproject>true</istestproject>")
}

/// The project files a `.sln` or `.slnx` lists that exist.
fn solution_projects(solution: &Path) -> Vec<PathBuf> {
    let (Ok(text), Some(dir)) = (fs::read_to_string(solution), solution.parent()) else {
        return Vec::new();
    };
    solution_entries(&text)
        .into_iter()
        .map(|entry| normalize(&dir.join(entry.replace(['\\', '/'], std::path::MAIN_SEPARATOR_STR))))
        .filter(|path| path.is_file())
        .collect()
}

/// The project paths in a solution's text: `Project("{…}") = "Name",
/// "Name\Name.csproj", "{…}"` lines of a `.sln`, `<Project Path="…" />`
/// elements of a `.slnx`.
fn solution_entries(text: &str) -> Vec<&str> {
    static SLN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^Project\("[^"]*"\)\s*=\s*"[^"]*",\s*"([^"]+\.(?i:cs|fs|vb)proj)""#).expect("valid"));
    static SLNX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"<Project\s[^>]*Path="([^"]+\.(?i:cs|fs|vb)proj)""#).expect("valid"));
    SLN.captures_iter(text)
        .chain(SLNX.captures_iter(text))
        .filter_map(|captures| captures.get(1))
        .map(|path| path.as_str())
        .collect()
}

/// `path` without `.` components and with `..` folded, so a project found
/// through a solution compares equal to the same file found in its folder.
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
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

/// The display names `dotnet test --list-tests` printed (each once, in
/// order; a project with several target frameworks lists its tests once
/// per framework), and whether it printed a list at all.
fn parse_list(text: &str) -> (Vec<String>, bool) {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut listed = false;
    let mut in_list = false;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim_start() == LIST_HEADER {
            listed = true;
            in_list = true;
            continue;
        }
        if !in_list {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            in_list = false;
            continue;
        }
        let name = line.trim_start();
        if !name.is_empty() && seen.insert(name) {
            names.push(name.to_owned());
        }
    }
    (names, listed)
}

/// A display name split into its class (`Ns.Class`, empty when the name is
/// bare) and the rest (`Method(args)`).
fn split(display: &str) -> (&str, &str) {
    let base = display.find('(').map_or(display, |open| &display[..open]);
    match base.rfind('.') {
        Some(dot) => (&display[..dot], &display[dot + 1..]),
        None => ("", display),
    }
}

/// The case for display name `id`, located in the project's sources.
fn test_case(id: &str, package: &str, index: &SourceIndex) -> TestCase {
    let (module, name) = split(id);
    let method = name.split('(').next().unwrap_or(name).trim();
    let found = index.find(module, method);
    let module = match (module, found) {
        ("", Some(definition)) => definition.qualified_class(),
        _ => module.to_owned(),
    };
    TestCase {
        id: id.to_owned(),
        package: package.to_owned(),
        module,
        name: name.to_owned(),
        location: found.map(|definition| definition.location.clone()),
    }
}

/// A vstest `--filter` that selects `cases`. Qualified names match on
/// `FullyQualifiedName`; a parametrised one also by its method's name, as
/// xUnit and MSTest leave the arguments out of it (so those run every row
/// of the theory; NUnit, whose names keep them, runs just the row). Bare
/// names (MSTest and NUnit display names) match on `Name`.
fn filter(cases: &[TestCase]) -> String {
    let mut clauses: Vec<String> = Vec::with_capacity(cases.len());
    let mut push = |property: &str, value: &str| {
        let clause = format!("{property}={}", escape_filter(value));
        if !clauses.contains(&clause) {
            clauses.push(clause);
        }
    };
    for case in cases {
        let id = case.id.as_str();
        let base = id.find('(').map_or(id, |open| id[..open].trim_end());
        if base.contains('.') {
            push("FullyQualifiedName", id);
            if base.len() < id.len() {
                push("FullyQualifiedName", base);
            }
        } else {
            push("Name", id);
        }
    }
    clauses.join("|")
}

/// `value` escaped for a vstest filter (`\(`, `\)`, `\|`, …), and for the
/// MSBuild property `dotnet test` passes it in (`%2C` for a comma, which
/// would otherwise split the property).
fn escape_filter(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for c in value.chars() {
        match c {
            '\\' | '(' | ')' | '&' | '|' | '=' | '!' | '~' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%25"),
            ',' => out.push_str("%2C"),
            ';' => out.push_str("%3B"),
            _ => out.push(c),
        }
    }
    out
}

/// A fresh path for a run's TRX report.
fn report_path() -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("dove-trx-{}-{n}.trx", std::process::id()))
}

/// Whether `line` starts the test run proper (the build is over).
fn starts_tests(line: &str) -> bool {
    line.starts_with("Test run for ") || line.starts_with("Starting test execution")
}

/// The diagnostic for `dotnet`'s "no SDK" error, which keeps any build or
/// test from running.
fn sdk_missing(line: &str) -> Option<Diagnostic> {
    let message = line.trim();
    let missing =
        message.starts_with("No .NET SDKs were found") || message.starts_with("A compatible .NET SDK was not found");
    missing.then(|| Diagnostic {
        path: None,
        line: 0,
        col: 0,
        end: None,
        severity: Severity::Error,
        code: None,
        message: format!("{message} Install a .NET SDK to build and run these tests."),
        source: "dotnet",
        related: Vec::new(),
    })
}

/// Collects the compile errors MSBuild prints (`file(line,col): error
/// CS1002: ; expected [proj]`), each once (MSBuild repeats them in its
/// summary).
struct BuildErrors {
    parser: dove_build::Parser,
    events: Vec<BuildEvent>,
    seen: Vec<Diagnostic>,
}

impl BuildErrors {
    fn new(root: &Path) -> Self {
        Self {
            parser: dove_build::Parser::new(Tool::CFamily, root),
            events: Vec::new(),
            seen: Vec::new(),
        }
    }

    fn line(&mut self, line: &str, out: &mut Vec<Diagnostic>) {
        if let Some(diagnostic) = sdk_missing(line) {
            self.keep(diagnostic, out);
        }
        self.parser.line(line, &mut self.events);
        self.drain(out);
    }

    fn finish(&mut self, out: &mut Vec<Diagnostic>) {
        self.parser.finish(&mut self.events);
        self.drain(out);
    }

    fn drain(&mut self, out: &mut Vec<Diagnostic>) {
        let events = std::mem::take(&mut self.events);
        for event in events {
            if let BuildEvent::Diagnostic(diagnostic) = event {
                self.keep(diagnostic, out);
            }
        }
    }

    fn keep(&mut self, diagnostic: Diagnostic, out: &mut Vec<Diagnostic>) {
        if !self.seen.contains(&diagnostic) {
            self.seen.push(diagnostic.clone());
            out.push(diagnostic);
        }
    }
}

/// The build diagnostics in `dotnet test` output, up to where the tests
/// start.
fn build_diagnostics(text: &str, root: &Path) -> Vec<Diagnostic> {
    let mut errors = BuildErrors::new(root);
    let mut out = Vec::new();
    for line in text.lines() {
        if starts_tests(line) || line.trim_start() == LIST_HEADER {
            break;
        }
        errors.line(line, &mut out);
    }
    errors.finish(&mut out);
    out
}

/// A console logger result line: `  Passed Ns.C.M [3 ms]`, `  Failed …`,
/// `  Skipped …`, with the name and the duration when given.
fn result_line(line: &str) -> Option<(Outcome, &str, Option<Duration>)> {
    let rest = line.strip_prefix("  ")?;
    let (word, rest) = rest.split_once(' ')?;
    let outcome = match word {
        "Passed" => Outcome::Passed,
        "Failed" => Outcome::Failed,
        "Skipped" => Outcome::Skipped,
        _ => return None,
    };
    let rest = rest.trim_end();
    if let Some(inner) = rest.strip_suffix(']')
        && let Some(open) = inner.rfind(" [")
        && let Some(duration) = console_duration(&inner[open + 2..])
    {
        let name = &inner[..open];
        return (!name.is_empty()).then_some((outcome, name, Some(duration)));
    }
    (!rest.is_empty()).then_some((outcome, rest, None))
}

/// The console logger's durations: `< 1 ms`, `12 ms`, `1 s`, `2 m 3 s`,
/// `1 h 2 m`.
fn console_duration(text: &str) -> Option<Duration> {
    if text == "< 1 ms" {
        return Some(Duration::ZERO);
    }
    let mut words = text.split_whitespace();
    let mut total = Duration::ZERO;
    let mut any = false;
    while let Some(number) = words.next() {
        let number: u64 = number.parse().ok()?;
        total += match words.next()? {
            "h" => Duration::from_secs(number * 3600),
            "m" => Duration::from_secs(number * 60),
            "s" => Duration::from_secs(number),
            "ms" => Duration::from_millis(number),
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

/// A TRX duration: `00:00:00.0120000` (a .NET `TimeSpan`, maybe with a
/// `d.` day count in front).
fn trx_duration(text: &str) -> Option<Duration> {
    let mut parts = text.trim().split(':');
    let (hours, minutes, seconds) = (parts.next()?, parts.next()?, parts.next()?);
    let hours = match hours.split_once('.') {
        Some((days, hours)) => days.parse::<f64>().ok()? * 24.0 + hours.parse::<f64>().ok()?,
        None => hours.parse::<f64>().ok()?,
    };
    let secs = hours * 3600.0 + minutes.parse::<f64>().ok()? * 60.0 + seconds.parse::<f64>().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_nanos((secs * 1e9).round() as u64))
}

/// What a TRX `outcome` attribute says.
fn trx_outcome(word: &str) -> Outcome {
    match word {
        "Passed" | "Completed" | "Warning" | "PassedButRunAborted" => Outcome::Passed,
        "NotExecuted" | "Inconclusive" | "Pending" | "NotRunnable" | "Disconnected" => Outcome::Skipped,
        _ => Outcome::Failed,
    }
}

/// The expected and actual values an assertion message shows: xUnit's
/// `Expected: 10000` / `Actual:   9976` lines, NUnit's `Expected: 10000` /
/// `But was:  9976`, MSTest's `Expected:<10000>. Actual:<9976>.`.
fn expected_actual(message: &str) -> (Option<String>, Option<String>) {
    static MSTEST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)Expected:<(.*)>\. Actual:<(.*)>\.").expect("valid"));
    if let Some(captures) = MSTEST.captures(message) {
        return (Some(captures[1].to_owned()), Some(captures[2].to_owned()));
    }
    let mut expected = None;
    let mut actual = None;
    for line in message.lines() {
        let line = line.trim();
        let Some((label, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match label.to_ascii_lowercase().as_str() {
            "expected" if expected.is_none() => expected = Some(value.to_owned()),
            "actual" | "but was" if actual.is_none() => actual = Some(value.to_owned()),
            _ => {}
        }
    }
    (expected, actual)
}

/// Where a .NET stack trace says the failure is: the first frame with a
/// file (`   at Ns.C.M() in C:\src\C.cs:line 42`), preferring one in the
/// project.
fn stack_location(stack: &str, root: &Path) -> Option<Location> {
    let mut first = None;
    for frame in stack.lines() {
        let Some(at) = frame.rfind(" in ") else { continue };
        let Some((file, line)) = frame[at + 4..].trim_end().rsplit_once(":line ") else {
            continue;
        };
        let Ok(line) = line.trim().parse::<u32>() else { continue };
        let location = Location::new(resolve(root, file), line, 0);
        if location.path.starts_with(root) {
            return Some(location);
        }
        first.get_or_insert(location);
    }
    first
}

/// A failure out of an error message and stack trace.
fn failure(message: &str, stack: &str, root: &Path) -> Failure {
    let message = message.trim().replace("\r\n", "\n");
    let (expected, actual) = expected_actual(&message);
    Failure {
        message,
        expected,
        actual,
        location: stack_location(stack, root),
    }
}

/// Lines of `text` (CRLF or LF) as owned strings, without trailing empty
/// lines.
fn text_lines(text: &str, out: &mut Vec<String>) {
    let start = out.len();
    out.extend(text.lines().map(|line| line.trim_end_matches('\r').to_owned()));
    while out.len() > start && out.last().is_some_and(|line| line.trim().is_empty()) {
        out.pop();
    }
}

/// The results in a TRX report, in order. Data-driven MSTest results give
/// their rows (`InnerResults`), not the summary result around them.
fn parse_trx(xml: &str, root: &Path) -> Result<Vec<TestResult>, String> {
    let document = roxmltree::Document::parse(xml).map_err(|err| format!("could not read the TRX report: {err}"))?;
    fn child<'a, 'input>(node: roxmltree::Node<'a, 'input>, name: &str) -> Option<roxmltree::Node<'a, 'input>> {
        node.children()
            .find(|child| child.is_element() && child.tag_name().name() == name)
    }
    fn text<'a>(node: Option<roxmltree::Node<'a, '_>>) -> &'a str {
        node.and_then(|node| node.text()).unwrap_or("")
    }
    let mut results = Vec::new();
    for node in document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "UnitTestResult")
    {
        if child(node, "InnerResults").is_some() {
            continue;
        }
        let Some(name) = node.attribute("testName") else { continue };
        let mut result = TestResult::new(name, trx_outcome(node.attribute("outcome").unwrap_or("")));
        result.duration = node.attribute("duration").and_then(trx_duration);
        if let Some(output) = child(node, "Output") {
            text_lines(text(child(output, "StdOut")), &mut result.output);
            text_lines(text(child(output, "StdErr")), &mut result.output);
            let error = child(output, "ErrorInfo");
            let message = text(error.and_then(|error| child(error, "Message")));
            let stack = text(error.and_then(|error| child(error, "StackTrace")));
            match result.outcome {
                Outcome::Failed => {
                    result.failure = Some(failure(message, stack, root));
                    push_stack(stack, &mut result.output);
                }
                _ if !message.trim().is_empty() => result.output.push(message.trim().to_owned()),
                _ => {}
            }
        } else if result.outcome == Outcome::Failed {
            result.failure = Some(Failure::default());
        }
        results.push(result);
    }
    Ok(results)
}

/// A failure's stack trace, appended to its output under a heading.
fn push_stack(stack: &str, output: &mut Vec<String>) {
    if stack.trim().is_empty() {
        return;
    }
    output.push("Stack trace:".to_owned());
    text_lines(stack, output);
}

/// A method definition found in the project's sources.
struct Definition {
    namespace: String,
    class: String,
    location: Location,
}

impl Definition {
    fn qualified_class(&self) -> String {
        match (self.namespace.is_empty(), self.class.is_empty()) {
            (_, true) => String::new(),
            (true, false) => self.class.clone(),
            (false, false) => format!("{}.{}", self.namespace, self.class),
        }
    }
}

/// The methods defined in a project's C#, F# and VB sources, by name: a
/// best-effort line scan, for test locations.
#[derive(Default)]
struct SourceIndex {
    methods: HashMap<String, Vec<Definition>>,
}

/// How one language declares namespaces, classes and methods.
struct Grammar {
    namespace: Regex,
    class: Regex,
    method: Regex,
}

static CSHARP: LazyLock<Grammar> = LazyLock::new(|| Grammar {
    namespace: Regex::new(r"^\s*namespace\s+([\w.]+)").expect("valid"),
    class: Regex::new(r"\b(?:class|record|struct)\s+(\w+)").expect("valid"),
    method: Regex::new(
        r"^\s*(?:\[[^\]]*\]\s*)*(?:(?:public|internal|protected|private|static|async|virtual|override|sealed|unsafe|new)\s+)+[\w<>\[\],.?]+\s+(\w+)\s*(?:<[^>()]*>)?\s*\(",
    )
    .expect("valid"),
});

static FSHARP: LazyLock<Grammar> = LazyLock::new(|| Grammar {
    namespace: Regex::new(r"^\s*namespace\s+(?:rec\s+)?([\w.]+)").expect("valid"),
    class: Regex::new(r"^\s*(?:module|type)\s+(?:rec\s+)?([\w.]+)").expect("valid"),
    method: Regex::new(r"^\s*(?:let|member\s+\w+\.)\s*(?:rec\s+)?(``[^`]+``|\w+)").expect("valid"),
});

static VISUAL_BASIC: LazyLock<Grammar> = LazyLock::new(|| Grammar {
    namespace: Regex::new(r"(?i)^\s*namespace\s+([\w.]+)").expect("valid"),
    class: Regex::new(r"(?i)^\s*(?:(?:public|friend|partial|notinheritable)\s+)*(?:class|module)\s+(\w+)").expect("valid"),
    method: Regex::new(
        r"(?i)^\s*(?:<[^>]*>\s*)*(?:(?:public|private|friend|protected|shared|async|overridable|overrides)\s+)*(?:sub|function)\s+(\w+)",
    )
    .expect("valid"),
});

/// Folders never holding a project's own sources.
const SKIPPED_SOURCE_DIRS: &[&str] = &["bin", "obj", "node_modules", "TestResults", "packages"];

/// The most source files a scan reads.
const MAX_SOURCES: usize = 10_000;

impl SourceIndex {
    fn scan(root: &Path) -> Self {
        let mut files = Vec::new();
        collect_sources(root, &mut files);
        files.sort();
        let mut index = Self::default();
        for path in files {
            if let Ok(text) = fs::read_to_string(&path) {
                index.add(&path, &text);
            }
        }
        index
    }

    fn add(&mut self, path: &Path, text: &str) {
        let grammar: &Grammar = match extension(path).as_str() {
            "cs" => &CSHARP,
            "fs" => &FSHARP,
            "vb" => &VISUAL_BASIC,
            _ => return,
        };
        let mut namespace = String::new();
        let mut class = String::new();
        for (number, line) in text.lines().enumerate() {
            if let Some(name) = grammar.namespace.captures(line).and_then(|captures| captures.get(1)) {
                namespace = name.as_str().to_owned();
                continue;
            }
            if let Some(name) = grammar.class.captures(line).and_then(|captures| captures.get(1)) {
                // F#'s `module Ns.Tests` names its namespace too.
                match name.as_str().rsplit_once('.') {
                    Some((outer, inner)) => {
                        namespace = outer.to_owned();
                        class = inner.to_owned();
                    }
                    None => class = name.as_str().to_owned(),
                }
                continue;
            }
            let Some(name) = grammar.method.captures(line).and_then(|captures| captures.get(1)) else {
                continue;
            };
            let column = line[..name.start()].chars().count() as u32 + 1;
            self.methods
                .entry(name.as_str().trim_matches('`').to_owned())
                .or_default()
                .push(Definition {
                    namespace: namespace.clone(),
                    class: class.clone(),
                    location: Location::new(path, number as u32 + 1, column),
                });
        }
    }

    /// The definition of `method` in class `module` (`Ns.Class`,
    /// `Ns.Outer+Inner`, or empty when unknown).
    fn find(&self, module: &str, method: &str) -> Option<&Definition> {
        let definitions = self.methods.get(method)?;
        if module.is_empty() {
            return definitions.first();
        }
        let class = module.rsplit(['.', '+']).next().unwrap_or(module);
        definitions
            .iter()
            .find(|definition| definition.class == class && module.starts_with(definition.namespace.as_str()))
            .or_else(|| definitions.iter().find(|definition| definition.class == class))
            .or_else(|| (definitions.len() == 1).then(|| &definitions[0]))
    }
}

fn collect_sources(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if files.len() >= MAX_SOURCES {
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') && !SKIPPED_SOURCE_DIRS.contains(&name.as_ref()) {
                collect_sources(&path, files);
            }
        } else if matches!(extension(&path).as_str(), "cs" | "fs" | "vb") {
            files.push(path);
        }
    }
}

/// Which block of a failed result the console logger is printing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    None,
    Message,
    Stack,
    Output,
}

/// A result whose blocks are still being read.
struct Pending {
    result: TestResult,
    message: Vec<String>,
    stack: Vec<String>,
}

/// Reads `dotnet test` with the console logger at normal verbosity, then
/// the run's TRX report.
struct DotnetParser {
    root: PathBuf,
    package: String,
    trx: PathBuf,
    build: BuildErrors,
    diagnostics: Vec<Diagnostic>,
    /// The build is over and tests are running.
    testing: bool,
    pending: Option<Pending>,
    section: Section,
    seen: HashSet<String>,
    index: Option<SourceIndex>,
}

impl DotnetParser {
    fn new(root: &Path, package: &str, trx: PathBuf) -> Self {
        Self {
            root: root.to_path_buf(),
            package: package.to_owned(),
            trx,
            build: BuildErrors::new(root),
            diagnostics: Vec::new(),
            testing: false,
            pending: None,
            section: Section::None,
            seen: HashSet::new(),
            index: None,
        }
    }

    fn forward_diagnostics(&mut self, out: &mut Vec<TestEvent>) {
        out.extend(self.diagnostics.drain(..).map(TestEvent::Diagnostic));
    }

    /// Report `result`, announcing its case the first time.
    fn report(&mut self, result: TestResult, out: &mut Vec<TestEvent>) {
        if !self.seen.contains(&result.id) {
            let root = &self.root;
            let index = self.index.get_or_insert_with(|| SourceIndex::scan(root));
            out.push(TestEvent::Discovered(test_case(&result.id, &self.package, index)));
            self.seen.insert(result.id.clone());
        }
        out.push(TestEvent::Finished(result));
    }

    fn flush(&mut self, out: &mut Vec<TestEvent>) {
        self.section = Section::None;
        let Some(Pending {
            mut result,
            message,
            stack,
        }) = self.pending.take()
        else {
            return;
        };
        let stack = stack.join("\n");
        while result.output.last().is_some_and(|line| line.trim().is_empty()) {
            result.output.pop();
        }
        if result.outcome == Outcome::Failed {
            result.failure = Some(failure(&message.join("\n"), &stack, &self.root));
            push_stack(&stack, &mut result.output);
        }
        self.report(result, out);
    }
}

impl OutputParser for DotnetParser {
    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        out.push(TestEvent::Line(line.to_owned()));
        let plain = dove_build::ansi::strip(line);
        let line = plain.trim_end_matches('\r');
        if !self.testing {
            if !starts_tests(line) {
                self.build.line(line, &mut self.diagnostics);
                self.forward_diagnostics(out);
                return;
            }
            self.testing = true;
            self.build.finish(&mut self.diagnostics);
            self.forward_diagnostics(out);
        }
        if let Some((outcome, name, duration)) = result_line(line) {
            self.flush(out);
            let mut result = TestResult::new(name, outcome);
            result.duration = duration;
            self.pending = Some(Pending {
                result,
                message: Vec::new(),
                stack: Vec::new(),
            });
            return;
        }
        let Some(pending) = &mut self.pending else { return };
        let trimmed = line.trim();
        match trimmed {
            "Error Message:" => self.section = Section::Message,
            "Stack Trace:" => self.section = Section::Stack,
            "Standard Output Messages:"
            | "Standard Error Messages:"
            | "Debug Traces Messages:"
            | "Additional Information Messages:" => self.section = Section::Output,
            _ if trimmed.starts_with("Results File:")
                || trimmed.starts_with("Test Run ")
                || trimmed.starts_with("Total tests:")
                || trimmed.starts_with("Failed!  -")
                || trimmed.starts_with("Passed!  -")
                || starts_tests(trimmed) =>
            {
                self.flush(out);
            }
            _ => match self.section {
                Section::None => {}
                Section::Message if pending.message.is_empty() => pending.message.push(trimmed.to_owned()),
                Section::Message => pending.message.push(line.to_owned()),
                Section::Stack => pending.stack.push(line.trim_start_matches(' ').to_owned()),
                Section::Output => pending
                    .result
                    .output
                    .push(line.strip_prefix(' ').unwrap_or(line).to_owned()),
            },
        }
    }

    fn finish(&mut self, out: &mut Vec<TestEvent>) {
        self.flush(out);
        if !self.testing {
            self.build.finish(&mut self.diagnostics);
            self.forward_diagnostics(out);
        }
        let Ok(xml) = fs::read_to_string(&self.trx) else { return };
        let _ = fs::remove_file(&self.trx);
        match parse_trx(&xml, &self.root) {
            Ok(results) => {
                for result in results {
                    self.report(result, out);
                }
            }
            Err(err) => out.push(TestEvent::Line(err)),
        }
    }
}

#[cfg(test)]
mod tests {
    //! The fixtures are hand-written from the documented formats of `dotnet
    //! test` (VSTest's console logger at normal verbosity, `--list-tests`)
    //! and the TRX schema, as no .NET SDK was available to produce them;
    //! `no-sdk.txt` is real output of the `dotnet` host without an SDK.

    use super::*;

    const ROOT: &str = r"C:\src\calc\Calc.Tests";

    fn root() -> PathBuf {
        PathBuf::from(ROOT)
    }

    /// A test project at a path every OS reads as one (unlike the
    /// fixtures' `C:\…`).
    const PROJECT: &str = "/src/calc/Calc.Tests/Calc.Tests.csproj";
    const PROJECT_DIR: &str = "/src/calc/Calc.Tests";

    fn run(text: &str, trx: Option<&str>) -> Vec<TestEvent> {
        let report = report_path();
        if let Some(trx) = trx {
            fs::write(&report, trx).expect("writing the report");
        }
        let mut parser = DotnetParser::new(&root(), "Calc.Tests", report.clone());
        let mut events = Vec::new();
        for line in text.lines() {
            parser.line(line, &mut events);
        }
        parser.finish(&mut events);
        assert!(!report.exists(), "the report is deleted");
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

    fn case(id: &str) -> TestCase {
        TestCase {
            id: id.into(),
            package: "Calc.Tests".into(),
            module: String::new(),
            name: id.into(),
            location: None,
        }
    }

    #[test]
    fn lists_tests_after_the_build() {
        let (names, listed) = parse_list(include_str!("../../fixtures/dotnet/list.txt"));
        assert!(listed);
        assert_eq!(names.len(), 7);
        let index = SourceIndex::default();
        let cases: Vec<TestCase> = names.iter().map(|name| test_case(name, "Calc.Tests", &index)).collect();
        assert_eq!(cases[0].id, "Calc.Tests.CalculatorTests.Add_ReturnsSum");
        assert_eq!(cases[0].package, "Calc.Tests");
        assert_eq!(cases[0].module, "Calc.Tests.CalculatorTests");
        assert_eq!(cases[0].name, "Add_ReturnsSum");
        assert_eq!(cases[2].id, "Calc.Tests.CalculatorTests.Divide(a: 10, b: 2, expected: 5)");
        assert_eq!(cases[2].module, "Calc.Tests.CalculatorTests");
        assert_eq!(cases[2].name, "Divide(a: 10, b: 2, expected: 5)");
        assert_eq!(cases[6].module, "Calc.Tests.Parsing.TokenizerTests+Numbers");
        assert_eq!(cases[6].name, "ReadsDecimals");
    }

    #[test]
    fn lists_each_test_once_across_frameworks() {
        let text = "The following Tests are available:\n    A.B.C\nTest run for x.dll (.NETFramework,Version=v4.8)\nThe following Tests are available:\n    A.B.C\n    A.B.D\n";
        assert_eq!(parse_list(text).0, ["A.B.C", "A.B.D"]);
        assert!(!parse_list(include_str!("../../fixtures/dotnet/no-sdk.txt")).1);
    }

    #[test]
    fn locates_tests_in_sources() {
        let mut index = SourceIndex::default();
        let source = "namespace Shapes.Tests;\n\n[TestClass]\npublic class AreaTests\n{\n    private readonly Shape _shape = new Shape();\n\n    [TestMethod]\n    public void AreaIsComputed()\n    {\n        Assert.AreEqual(10000, Area());\n    }\n\n    [DataTestMethod]\n    public async Task Scales(int a, int b) { }\n}\n";
        index.add(Path::new(r"C:\src\shapes\AreaTests.cs"), source);
        let fsharp = "module Calc.Tests.Sums\n\nopen Xunit\n\n[<Fact>]\nlet ``adds two numbers`` () =\n    Assert.Equal(4, 2 + 2)\n";
        index.add(Path::new(r"C:\src\calc\Sums.fs"), fsharp);

        // MSTest's bare display names get their class from the source.
        let bare = test_case("AreaIsComputed", "Shapes.Tests", &index);
        assert_eq!(bare.module, "Shapes.Tests.AreaTests");
        assert_eq!(bare.name, "AreaIsComputed");
        assert_eq!(bare.location, Some(Location::new(r"C:\src\shapes\AreaTests.cs", 9, 17)));
        let row = test_case("Scales (2,4)", "Shapes.Tests", &index);
        assert_eq!(row.location.map(|location| location.line), Some(15));
        assert!(index.find("", "Area").is_none(), "calls are not definitions");

        let fs = test_case("Calc.Tests.Sums.adds two numbers", "Calc.Tests", &index);
        assert_eq!(fs.module, "Calc.Tests.Sums");
        assert_eq!(fs.location, Some(Location::new(r"C:\src\calc\Sums.fs", 6, 5)));
        assert!(test_case("Other.Tests.Elsewhere.Missing", "Calc.Tests", &index).location.is_none());
    }

    #[test]
    fn reads_live_results_then_the_report() {
        let events = run(
            include_str!("../../fixtures/dotnet/console.txt"),
            Some(include_str!("../../fixtures/dotnet/xunit.trx")),
        );
        let lines = events.iter().filter(|event| matches!(event, TestEvent::Line(_))).count();
        assert_eq!(lines, include_str!("../../fixtures/dotnet/console.txt").lines().count());
        assert!(!events.iter().any(|event| matches!(event, TestEvent::Diagnostic(_))));
        let discovered = events.iter().filter(|event| matches!(event, TestEvent::Discovered(_))).count();
        assert_eq!(discovered, 6, "each case is announced once");

        let results = finished(&events);
        assert_eq!(results.len(), 12, "six live results, six from the report");
        let (live, report) = results.split_at(6);

        assert_eq!(live[0].id, "Calc.Tests.CalculatorTests.Add_ReturnsSum");
        assert_eq!(live[0].outcome, Outcome::Passed);
        assert_eq!(live[0].duration, Some(Duration::from_millis(3)));
        let failed = live[1];
        assert_eq!(failed.outcome, Outcome::Failed);
        assert_eq!(failed.duration, Some(Duration::from_millis(12)));
        let failure = failed.failure.as_ref().expect("a failure");
        assert_eq!(failure.message, "Assert.Equal() Failure: Values differ\nExpected: 10000\nActual:   9976");
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        let location = failure.location.as_ref().expect("a location");
        assert_eq!((location.line, location.col), (42, 0));
        // The stack names the file by its absolute path, `C:\…` here.
        #[cfg(windows)]
        assert_eq!(location.path, Path::new(r"C:\src\calc\Calc.Tests\CalculatorTests.cs"));
        assert_eq!(failed.output[..2], ["multiplying 100 by 100", "done"]);
        assert_eq!(failed.output[2], "Stack trace:");
        assert!(failed.output[3].starts_with("at Calc.Tests.CalculatorTests.Multiply_Large()"));
        assert_eq!(live[2].id, "Calc.Tests.CalculatorTests.Divide(a: 10, b: 2, expected: 5)");
        assert_eq!(live[2].duration, Some(Duration::ZERO));
        assert_eq!(live[4].outcome, Outcome::Skipped);
        assert_eq!(live[5].duration, Some(Duration::from_secs(1)));

        let failed = report[1];
        assert_eq!(failed.id, "Calc.Tests.CalculatorTests.Multiply_Large");
        assert_eq!(failed.duration, Some(Duration::from_millis(12)));
        assert_eq!(failed.output[..2], ["multiplying 100 by 100", "done"]);
        let failure = failed.failure.as_ref().expect("a failure");
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        assert_eq!(failure.location.as_ref().map(|location| location.line), Some(42));
        assert_eq!(report[4].outcome, Outcome::Skipped);
        assert_eq!(report[4].output, ["Negative numbers are not supported yet"]);
        assert_eq!(report[5].duration, Some(Duration::from_millis(1004)));
    }

    #[test]
    fn reads_data_rows_and_mstest_messages() {
        let results = parse_trx(include_str!("../../fixtures/dotnet/mstest.trx"), Path::new(r"C:\src\shapes")).expect("a report");
        let ids: Vec<&str> = results.iter().map(|result| result.id.as_str()).collect();
        assert_eq!(ids, ["AreaIsComputed", "Scales (2,4)", "Scales (3,9)"]);
        let failure = results[0].failure.as_ref().expect("a failure");
        assert_eq!(failure.expected.as_deref(), Some("10000"));
        assert_eq!(failure.actual.as_deref(), Some("9976"));
        let location = failure.location.as_ref().expect("a location");
        assert_eq!((location.line, location.col), (18, 0));
        #[cfg(windows)]
        assert_eq!(location.path, Path::new(r"C:\src\shapes\Shapes.Tests\AreaTests.cs"));
        assert_eq!(results[2].output, ["scaling 3"]);
        assert!(parse_trx("<TestRun", Path::new(ROOT)).is_err());
    }

    #[test]
    fn extracts_expected_and_actual() {
        let nunit = "  Expected: 10000\n  But was:  9976\n";
        assert_eq!(expected_actual(nunit), (Some("10000".into()), Some("9976".into())));
        let old_xunit = "Assert.Equal() Failure\nExpected: \"abc\"\nActual:   \"abd\"";
        assert_eq!(expected_actual(old_xunit), (Some("\"abc\"".into()), Some("\"abd\"".into())));
        let mstest = "Assert.AreEqual failed. Expected:<1 (System.Int32)>. Actual:<1 (System.Int64)>. ";
        assert_eq!(
            expected_actual(mstest),
            (Some("1 (System.Int32)".into()), Some("1 (System.Int64)".into()))
        );
        assert_eq!(expected_actual("Assert.True() Failure"), (None, None));
    }

    #[test]
    fn reports_build_errors_once() {
        let events = run(include_str!("../../fixtures/dotnet/build-error.txt"), None);
        let diagnostics: Vec<&Diagnostic> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Diagnostic(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .collect();
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        let error = diagnostics[1];
        assert_eq!(error.severity, Severity::Error);
        assert_eq!(error.code.as_deref(), Some("CS1002"));
        assert_eq!(error.message, "; expected");
        assert_eq!((error.line, error.col), (23, 35));
        // MSBuild names the file by its absolute path, `C:\…` here.
        #[cfg(windows)]
        assert!(error.path.as_deref().is_some_and(|path| path.ends_with("CalculatorTests.cs")));
        assert!(finished(&events).is_empty());

        let discovered = build_diagnostics(include_str!("../../fixtures/dotnet/build-error.txt"), &root());
        assert_eq!(discovered.len(), 2);
    }

    #[test]
    fn reports_a_missing_sdk() {
        let events = run(include_str!("../../fixtures/dotnet/no-sdk.txt"), None);
        let messages: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Diagnostic(diagnostic) => Some(diagnostic.message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].starts_with("No .NET SDKs were found."));
    }

    #[test]
    fn parses_durations() {
        assert_eq!(console_duration("2 m 3 s"), Some(Duration::from_secs(123)));
        assert_eq!(console_duration("1 h"), Some(Duration::from_secs(3600)));
        assert_eq!(console_duration("soon"), None);
        assert_eq!(trx_duration("00:00:00.0120000"), Some(Duration::from_millis(12)));
        assert_eq!(trx_duration("1.00:00:01"), Some(Duration::from_secs(86_401)));
        assert_eq!(trx_duration("later"), None);
        assert_eq!(result_line("     Passed: 4"), None);
        assert_eq!(result_line("  Skipped Calc.T.M"), Some((Outcome::Skipped, "Calc.T.M", None)));
    }

    #[test]
    fn plans_all_or_a_filter() {
        let project = project(Path::new(r"C:\dotnet\dotnet.exe"), Path::new(PROJECT));
        assert_eq!(project.name, "Calc.Tests");
        assert_eq!(project.root, Path::new(PROJECT_DIR));

        let plan = DotnetRunner.plan(&project, Selection::All).expect("a plan");
        let args = &plan.steps[0].args;
        assert_eq!(args[..2], ["test", PROJECT]);
        assert_eq!(args[2], "--logger");
        assert!(args[3].starts_with("trx;LogFileName=") && args[3].ends_with(".trx"));
        assert_eq!(args[4..], ["--logger", "console;verbosity=normal"]);

        let cases = [
            case("Calc.Tests.CalculatorTests.Add_ReturnsSum"),
            case("Calc.Tests.CalculatorTests.Divide(a: 10, b: 2, expected: 5)"),
            case("Calc.Tests.CalculatorTests.Divide(a: 9, b: 3, expected: 3)"),
            case("AreaIsComputed"),
        ];
        let plan = DotnetRunner.plan(&project, Selection::Cases(&cases)).expect("a plan");
        let args = &plan.steps[0].args;
        assert_eq!(args[args.len() - 2], "--filter");
        assert_eq!(
            args[args.len() - 1],
            r"FullyQualifiedName=Calc.Tests.CalculatorTests.Add_ReturnsSum|FullyQualifiedName=Calc.Tests.CalculatorTests.Divide\(a: 10%2C b: 2%2C expected: 5\)|FullyQualifiedName=Calc.Tests.CalculatorTests.Divide|FullyQualifiedName=Calc.Tests.CalculatorTests.Divide\(a: 9%2C b: 3%2C expected: 3\)|Name=AreaIsComputed"
        );
        assert!(DotnetRunner.plan(&project, Selection::Cases(&[])).expect("a plan").steps.is_empty());
    }

    #[test]
    fn debugs_one_test_in_a_waiting_host() {
        let dotnet = std::env::current_exe().expect("the test binary");
        let project = project(&dotnet, Path::new(r"C:\src\calc\Calc.Tests\Calc.Tests.csproj"));
        let command = DotnetRunner.debug(&project, &case("Calc.T.M")).expect("a command");
        assert_eq!(command.args[2..], ["--filter", "FullyQualifiedName=Calc.T.M"]);
        assert_eq!(command.env, [("VSTEST_HOST_DEBUG".to_owned(), "1".to_owned())]);
        let missing = super::project(Path::new(r"C:\nowhere\dotnet.exe"), Path::new("a.csproj"));
        assert!(DotnetRunner.debug(&missing, &case("A.B.C")).is_err());
    }

    #[test]
    fn debug_target_is_the_waiting_host_command() {
        let dotnet = std::env::current_exe().expect("the test binary");
        let project = project(&dotnet, Path::new(PROJECT));
        let case = case("Calc.Tests.CalculatorTests.Divide(a: 10, b: 2, expected: 5)");
        let target = DotnetRunner.debug_target(&project, &case).expect("a target");
        let DebugTarget::DotnetHost { command } = target else {
            panic!("a dotnet host target: {target:?}");
        };
        assert_eq!(command.program, dotnet);
        assert_eq!(command.cwd, Path::new(PROJECT_DIR));
        assert_eq!(
            command.args,
            [
                "test",
                PROJECT,
                "--filter",
                r"FullyQualifiedName=Calc.Tests.CalculatorTests.Divide\(a: 10%2C b: 2%2C expected: 5\)|FullyQualifiedName=Calc.Tests.CalculatorTests.Divide",
            ]
        );
        assert_eq!(command.env, [("VSTEST_HOST_DEBUG".to_owned(), "1".to_owned())]);
        assert_eq!(command, DotnetRunner.debug(&project, &case).expect("a command"));
        let missing = super::project(Path::new(r"C:\nowhere\dotnet.exe"), Path::new("a.csproj"));
        assert!(DotnetRunner.debug_target(&missing, &case).is_err());
    }

    #[test]
    fn detects_test_projects_and_solutions() {
        assert!(is_test_project_text(r#"<PackageReference Include="Microsoft.NET.Test.Sdk" Version="17.11.1" />"#));
        assert!(is_test_project_text(r#"<Project Sdk="MSTest.Sdk/3.6.1">"#));
        assert!(is_test_project_text("<IsTestProject>true</IsTestProject>"));
        assert!(!is_test_project_text(r#"<Project Sdk="Microsoft.NET.Sdk"><OutputType>Exe</OutputType></Project>"#));
        let sln = "Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"Calc\", \"src\\Calc\\Calc.csproj\", \"{1}\"\nEndProject\nProject(\"{2150E333-8FDC-42A3-9474-1A3956D46DE8}\") = \"tests\", \"tests\", \"{2}\"\nEndProject\nProject(\"{F2A71F9B-5D33-465A-A702-920D77279786}\") = \"Calc.Tests\", \"tests\\Calc.Tests\\Calc.Tests.fsproj\", \"{3}\"\nEndProject\n";
        assert_eq!(solution_entries(sln), [r"src\Calc\Calc.csproj", r"tests\Calc.Tests\Calc.Tests.fsproj"]);
        let slnx = r#"<Solution><Folder Name="/tests/"><Project Path="tests/Calc.Tests/Calc.Tests.csproj" /></Folder></Solution>"#;
        assert_eq!(solution_entries(slnx), ["tests/Calc.Tests/Calc.Tests.csproj"]);
    }

    #[test]
    fn finds_projects_through_folders_and_solutions() {
        if dove_os::paths::find_program("dotnet").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("dove-dotnet-detect-{}", std::process::id()));
        let tests = dir.join("tests").join("deep").join("Calc.Tests");
        fs::create_dir_all(&tests).expect("creating folders");
        fs::write(tests.join("Calc.Tests.csproj"), r#"<PackageReference Include="Microsoft.NET.Test.Sdk" />"#).expect("writing");
        fs::write(dir.join("Calc.csproj"), r#"<Project Sdk="Microsoft.NET.Sdk" />"#).expect("writing");
        fs::write(
            dir.join("Calc.sln"),
            "Project(\"{X}\") = \"Calc.Tests\", \"tests\\deep\\Calc.Tests\\Calc.Tests.csproj\", \"{Y}\"\nEndProject\n",
        )
        .expect("writing");
        let projects = DotnetRunner.detect(&[dir.clone(), tests.clone()]);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(projects.len(), 1, "{projects:?}");
        assert_eq!(projects[0].name, "Calc.Tests");
        assert_eq!(projects[0].root, tests);
        assert_eq!(projects[0].label, "dotnet test");
    }
}
