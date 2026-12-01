//! Custom test commands: a command line the user set up for a project dove
//! has no runner for, and how it reports results ([`CustomFormat`]): a
//! regular expression matched against each output line, TAP on stdout, or
//! a JUnit XML report file.
//!
//! The command runs through the platform shell exactly as typed. Its tests
//! are unknown until it runs: discovery lists none, and each result
//! announces its case ([`TestEvent::Discovered`]). There is no portable
//! way to pass a selection to an arbitrary command, so every run runs all
//! of it (the explorer only offers Run all for custom projects).

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use regex::Regex;

use crate::{
    Command, CustomConfig, CustomFormat, Discovery, Failure, Kind, Location, Outcome, OutputParser, Project, RunPlan,
    Selection, TestCase, TestEvent, TestResult, TestRunner,
    formats::{
        junit::{self, JunitCase},
        tap::{TapParser, TapResult},
    },
    resolve,
};

pub struct CustomRunner;

/// The variable the command reaches `cmd` in on Windows: `cmd /S /C
/// %DOVE_TEST_COMMAND%` expands it before parsing, so its quotes, `&&` and
/// pipes work as typed (an argument would come through with its quotes
/// backslash-escaped, which `cmd` doesn't understand).
const COMMAND_VARIABLE: &str = "DOVE_TEST_COMMAND";

/// How much older than the run's start a JUnit report may look and still
/// count as written by it (for file systems with a coarse clock).
const REPORT_CLOCK_SLACK: Duration = Duration::from_secs(2);

impl TestRunner for CustomRunner {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Custom]
    }

    /// None: custom projects are configured by the user.
    fn detect(&self, _dirs: &[PathBuf]) -> Vec<Project> {
        Vec::new()
    }

    /// Nothing to list: tests appear as they run.
    fn discover(&self, _project: &Project) -> Result<Discovery, String> {
        Ok(Discovery::default())
    }

    /// The command, whatever `selection` says (see the module docs).
    fn plan(&self, project: &Project, _selection: Selection<'_>) -> Result<RunPlan, String> {
        let config = project
            .custom
            .as_ref()
            .ok_or_else(|| format!("{} has no custom test command", project.name))?;
        validate(config)?;
        let command = Command::new(&project.program, &project.root).args(&project.base_args);
        let command = if cfg!(windows) {
            command.env(COMMAND_VARIABLE, &config.command)
        } else {
            command.arg(&config.command)
        };
        let format = match &config.format {
            CustomFormat::Regex { pattern } => Format::Regex(Regex::new(pattern).map_err(|err| err.to_string())?),
            CustomFormat::Tap => Format::Tap(Box::new(TapParser::new(&project.root))),
            CustomFormat::Junit { report } => Format::Junit {
                report: resolve(&project.root, report.trim()),
                since: SystemTime::now(),
            },
        };
        Ok(RunPlan {
            steps: vec![command],
            parser: Box::new(CustomParser {
                root: project.root.clone(),
                package: project.name.clone(),
                format,
                seen: HashSet::new(),
                tap: Vec::new(),
                planned: false,
            }),
        })
    }

    fn debug(&self, _project: &Project, _case: &TestCase) -> Result<Command, String> {
        Err("Custom test commands can't be debugged".into())
    }
}

/// The custom project for folder `root`, running `config` through the
/// platform shell.
pub fn project(root: &Path, config: &CustomConfig) -> Project {
    let (program, base_args) = shell();
    Project {
        kind: Kind::Custom,
        root: root.to_path_buf(),
        name: root
            .file_name()
            .map_or_else(|| root.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned()),
        label: Kind::Custom.label(),
        program,
        base_args,
        custom: Some(config.clone()),
    }
}

/// The shell and the arguments before the command: `cmd /D /S /C
/// %DOVE_TEST_COMMAND%` on Windows (the command comes in the variable),
/// `sh -c` elsewhere (the command follows).
fn shell() -> (PathBuf, Vec<String>) {
    if cfg!(windows) {
        let program = std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| dove_build::which("cmd"))
            .unwrap_or_else(|| PathBuf::from("cmd.exe"));
        let args = vec!["/D".into(), "/S".into(), "/C".into(), format!("%{COMMAND_VARIABLE}%")];
        (program, args)
    } else {
        let program = Some(PathBuf::from("/bin/sh"))
            .filter(|path| path.is_file())
            .or_else(|| dove_build::which("sh"))
            .unwrap_or_else(|| PathBuf::from("sh"));
        (program, vec!["-c".to_owned()])
    }
}

/// Whether `config` can run: a command, and for the regex format a pattern
/// that compiles and has `name` and `status` groups, for JUnit a report
/// path.
pub fn validate(config: &CustomConfig) -> Result<(), String> {
    if config.command.trim().is_empty() {
        return Err("Enter the command that runs the tests".into());
    }
    match &config.format {
        CustomFormat::Regex { pattern } => {
            let regex = Regex::new(pattern).map_err(|err| format!("The pattern is not a valid regular expression: {err}"))?;
            let groups: Vec<&str> = regex.capture_names().flatten().collect();
            for required in ["name", "status"] {
                if !groups.contains(&required) {
                    return Err(format!("The pattern needs a named group `(?P<{required}>…)`"));
                }
            }
            Ok(())
        }
        CustomFormat::Tap => Ok(()),
        CustomFormat::Junit { report } if report.trim().is_empty() => {
            Err("Enter the path of the JUnit report the command writes".into())
        }
        CustomFormat::Junit { .. } => Ok(()),
    }
}

/// How the running command reports, ready to read.
enum Format {
    Regex(Regex),
    Tap(Box<TapParser>),
    /// The report to read at the end, if written since `since`.
    Junit { report: PathBuf, since: SystemTime },
}

struct CustomParser {
    root: PathBuf,
    package: String,
    format: Format,
    /// The ids announced so far.
    seen: HashSet<String>,
    /// Results the TAP parser finished, reused between lines.
    tap: Vec<TapResult>,
    /// The TAP plan was reported.
    planned: bool,
}

impl CustomParser {
    /// Report `result`, announcing `case` the first time its id comes up.
    fn report(&mut self, case: TestCase, result: TestResult, out: &mut Vec<TestEvent>) {
        if !self.seen.contains(&case.id) {
            self.seen.insert(case.id.clone());
            out.push(TestEvent::Discovered(case));
        }
        out.push(TestEvent::Finished(result));
    }

    fn report_tap(&mut self, out: &mut Vec<TestEvent>) {
        let results = std::mem::take(&mut self.tap);
        for result in results {
            let (case, result) = tap_result(result, &self.root, &self.package);
            self.report(case, result, out);
        }
    }

    fn read_report(&mut self, report: &Path, since: SystemTime, out: &mut Vec<TestEvent>) {
        let written = fs::metadata(report).and_then(|metadata| metadata.modified());
        let Ok(written) = written else {
            out.push(TestEvent::Line(format!("No JUnit report at {}", report.display())));
            return;
        };
        if written + REPORT_CLOCK_SLACK < since {
            out.push(TestEvent::Line(format!(
                "Ignoring {}: the run didn't write it (it is older than the run)",
                report.display()
            )));
            return;
        }
        let parsed = fs::read_to_string(report)
            .map_err(|err| format!("could not read {}: {err}", report.display()))
            .and_then(|xml| junit::parse(&xml, &self.root));
        match parsed {
            Ok(cases) => {
                for case in cases {
                    let (case, result) = junit_result(case, &self.package);
                    self.report(case, result, out);
                }
            }
            Err(err) => out.push(TestEvent::Line(err)),
        }
    }
}

impl OutputParser for CustomParser {
    fn step(&mut self, index: usize, _out: &mut Vec<TestEvent>) {
        if index == 0
            && let Format::Junit { since, .. } = &mut self.format
        {
            *since = SystemTime::now();
        }
    }

    fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
        out.push(TestEvent::Line(line.to_owned()));
        match &mut self.format {
            Format::Regex(regex) => {
                let plain = dove_build::ansi::strip(line);
                if let Some((case, result)) = regex_result(regex, plain.trim_end_matches('\r'), &self.root, &self.package)
                {
                    self.report(case, result, out);
                }
            }
            Format::Tap(parser) => {
                parser.line(line, &mut self.tap);
                if !self.planned
                    && let Some(count) = parser.plan()
                {
                    self.planned = true;
                    out.push(TestEvent::Plan { count });
                }
                self.report_tap(out);
            }
            Format::Junit { .. } => {}
        }
    }

    fn finish(&mut self, out: &mut Vec<TestEvent>) {
        match &mut self.format {
            Format::Regex(_) => {}
            Format::Tap(parser) => {
                parser.finish(&mut self.tap);
                self.report_tap(out);
            }
            Format::Junit { report, since } => {
                let (report, since) = (report.clone(), *since);
                self.read_report(&report, since, out);
            }
        }
    }
}

/// The case and result a line matched by the user's pattern names: groups
/// `name` and `status` (a word [`Outcome::from_word`] knows), and maybe
/// `duration` (milliseconds), `file`, `line` and `message`.
fn regex_result(regex: &Regex, line: &str, root: &Path, package: &str) -> Option<(TestCase, TestResult)> {
    let captures = regex.captures(line)?;
    let name = captures.name("name")?.as_str().trim();
    let outcome = Outcome::from_word(captures.name("status")?.as_str())?;
    if name.is_empty() {
        return None;
    }
    let file = captures.name("file").map(|file| file.as_str().trim()).unwrap_or("");
    let location = (!file.is_empty()).then(|| {
        let line = captures
            .name("line")
            .and_then(|line| line.as_str().trim().parse().ok())
            .unwrap_or(0);
        Location::new(resolve(root, file), line, 0)
    });
    let mut result = TestResult::new(name, outcome);
    result.duration = captures
        .name("duration")
        .and_then(|duration| duration.as_str().trim().parse::<f64>().ok())
        .filter(|ms| ms.is_finite() && *ms >= 0.0)
        .map(|ms| Duration::from_nanos((ms * 1_000_000.0).round() as u64));
    let message = captures.name("message").map(|message| message.as_str().trim()).unwrap_or("");
    match outcome {
        Outcome::Failed => {
            result.failure = Some(Failure {
                message: message.to_owned(),
                location: location.clone(),
                ..Failure::default()
            });
        }
        _ if !message.is_empty() => result.output.push(message.to_owned()),
        _ => {}
    }
    let case = TestCase {
        id: name.to_owned(),
        package: package.to_owned(),
        module: file.to_owned(),
        name: name.to_owned(),
        location,
    };
    Some((case, result))
}

/// The case and result of a TAP test point; its module is the file it is
/// in (relative to the project, `/`-separated), when the TAP says.
fn tap_result(result: TapResult, root: &Path, package: &str) -> (TestCase, TestResult) {
    let module = result
        .location
        .as_ref()
        .map(|location| {
            let path = location.path.strip_prefix(root).unwrap_or(&location.path);
            path.to_string_lossy().replace('\\', "/")
        })
        .unwrap_or_default();
    let case = TestCase {
        id: result.name.clone(),
        package: package.to_owned(),
        module,
        name: result.name.clone(),
        location: result.location,
    };
    let test = TestResult {
        id: result.name,
        outcome: result.outcome,
        duration: result.duration,
        failure: result.failure,
        output: result.output,
    };
    (case, test)
}

/// The case and result of a JUnit test case: `classname.name`, in module
/// `classname`.
fn junit_result(case: JunitCase, package: &str) -> (TestCase, TestResult) {
    let id = if case.classname.is_empty() {
        case.name.clone()
    } else {
        format!("{}.{}", case.classname, case.name)
    };
    let location = case
        .file
        .map(|file| Location::new(file, case.line.unwrap_or(0), 0));
    let result = TestResult {
        id: id.clone(),
        outcome: case.outcome,
        duration: case.duration,
        failure: case.failure,
        output: case.output,
    };
    let test = TestCase {
        id,
        package: package.to_owned(),
        module: case.classname,
        name: case.name,
        location,
    };
    (test, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATTERN: &str = r"^\[(?P<status>\w+)\] (?P<name>\S+) \((?P<duration>[\d.]+) ms\)(?: at (?P<file>[^:]+):(?P<line>\d+): (?P<message>.*))?$";

    fn config(format: CustomFormat) -> CustomConfig {
        CustomConfig {
            command: "make check".into(),
            format,
        }
    }

    fn run(project: &Project, text: &str) -> Vec<TestEvent> {
        let mut plan = CustomRunner.plan(project, Selection::All).expect("a plan");
        let mut events = Vec::new();
        plan.parser.step(0, &mut events);
        for line in text.lines() {
            plan.parser.line(line, &mut events);
        }
        plan.parser.finish(&mut events);
        events
    }

    fn results(events: &[TestEvent]) -> (Vec<&TestCase>, Vec<&TestResult>) {
        let mut cases = Vec::new();
        let mut results = Vec::new();
        for event in events {
            match event {
                TestEvent::Discovered(case) => cases.push(case),
                TestEvent::Finished(result) => results.push(result),
                _ => {}
            }
        }
        (cases, results)
    }

    fn lines(events: &[TestEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                TestEvent::Line(line) => Some(line.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn validates_the_form() {
        let regex = |pattern: &str| config(CustomFormat::Regex { pattern: pattern.into() });
        assert!(validate(&regex(PATTERN)).is_ok());
        assert!(validate(&regex(r"(?P<name>\S+) (?P<outcome>\w+)")).unwrap_err().contains("status"));
        assert!(validate(&regex(r"(?P<name>\S+")).is_err());
        assert!(validate(&config(CustomFormat::Tap)).is_ok());
        assert!(validate(&config(CustomFormat::Junit { report: " ".into() })).is_err());
        assert!(validate(&config(CustomFormat::Junit { report: "out/junit.xml".into() })).is_ok());
        let empty = CustomConfig {
            command: "  ".into(),
            format: CustomFormat::Tap,
        };
        assert!(validate(&empty).is_err());
    }

    #[test]
    fn projects_run_through_the_shell() {
        let root = Path::new("/work/calc");
        let project = project(root, &config(CustomFormat::Tap));
        assert_eq!(project.name, "calc");
        assert_eq!(project.label, "custom");
        assert_eq!(project.kind, Kind::Custom);
        assert!(CustomRunner.detect(&[root.to_path_buf()]).is_empty());
        assert!(CustomRunner.discover(&project).expect("a discovery").cases.is_empty());
        assert!(CustomRunner.debug(&project, &TestCase {
            id: "a".into(),
            package: "calc".into(),
            module: String::new(),
            name: "a".into(),
            location: None,
        })
        .is_err());

        let case = TestCase {
            id: "x".into(),
            package: "calc".into(),
            module: String::new(),
            name: "x".into(),
            location: None,
        };
        for selection in [Selection::All, Selection::Cases(std::slice::from_ref(&case))] {
            let plan = CustomRunner.plan(&project, selection).expect("a plan");
            assert_eq!(plan.steps.len(), 1);
            let step = &plan.steps[0];
            if cfg!(windows) {
                assert_eq!(step.args, ["/D", "/S", "/C", "%DOVE_TEST_COMMAND%"]);
                assert_eq!(step.env, [("DOVE_TEST_COMMAND".to_owned(), "make check".to_owned())]);
            } else {
                assert_eq!(step.args, ["-c", "make check"]);
            }
        }
        let broken = super::project(root, &config(CustomFormat::Regex { pattern: "(".into() }));
        assert!(CustomRunner.plan(&broken, Selection::All).is_err());
    }

    #[test]
    fn the_shell_keeps_quotes_and_operators() {
        let dir = std::env::temp_dir();
        let config = CustomConfig {
            command: r#"echo "a  b" && echo second"#.into(),
            format: CustomFormat::Tap,
        };
        let project = project(&dir, &config);
        let plan = CustomRunner.plan(&project, Selection::All).expect("a plan");
        let output = crate::output(&plan.steps[0]).expect("the shell runs");
        assert!(output.success, "{output:?}");
        let printed: Vec<&str> = output.stdout.lines().map(str::trim_end).collect();
        let quoted = if cfg!(windows) { r#""a  b""# } else { "a  b" };
        assert_eq!(printed, [quoted, "second"]);
    }

    #[test]
    fn reads_results_by_pattern() {
        let root = PathBuf::from("/work/calc");
        let project = project(&root, &config(CustomFormat::Regex { pattern: PATTERN.into() }));
        let text = include_str!("../../fixtures/custom/regex.txt");
        let events = run(&project, text);
        assert_eq!(lines(&events), text.lines().collect::<Vec<_>>());
        let (cases, results) = results(&events);
        assert_eq!(cases.len(), 3, "a case is announced once");
        assert_eq!(results.len(), 4);

        assert_eq!(cases[0].id, "parser::reads_numbers");
        assert_eq!(cases[0].package, "calc");
        assert_eq!(cases[0].module, "");
        assert_eq!(results[0].outcome, Outcome::Passed);
        assert_eq!(results[0].duration, Some(Duration::from_micros(3500)));

        assert_eq!(cases[1].module, "tests/parser_test.c");
        assert_eq!(cases[1].location, Some(Location::new(root.join("tests/parser_test.c"), 42, 0)));
        let failure = results[1].failure.as_ref().expect("a failure");
        assert_eq!(failure.message, r#"expected "abc", got "abd""#);
        assert_eq!(failure.location.as_ref().map(|location| location.line), Some(42));
        assert_eq!(results[2].outcome, Outcome::Skipped);
        assert_eq!(results[2].duration, Some(Duration::ZERO));
        assert_eq!(results[3].id, "parser::reads_numbers");
    }

    #[test]
    fn reads_tap() {
        let project = project(Path::new("/work/calc"), &config(CustomFormat::Tap));
        let text = include_str!("../../fixtures/custom/tap.txt");
        let events = run(&project, text);
        assert_eq!(lines(&events).len(), text.lines().count());
        assert!(matches!(events[2], TestEvent::Plan { count: 3 }), "the plan follows `1..3`");
        let (cases, results) = results(&events);
        let ids: Vec<&str> = cases.iter().map(|case| case.id.as_str()).collect();
        assert_eq!(ids, ["adds numbers", "divides by zero", "fetches over the network"]);
        assert!(cases.iter().all(|case| case.package == "calc"));
        let outcomes: Vec<Outcome> = results.iter().map(|result| result.outcome).collect();
        assert_eq!(outcomes, [Outcome::Passed, Outcome::Failed, Outcome::Skipped]);
        assert!(results[1].failure.is_some());
    }

    #[test]
    fn reads_a_fresh_junit_report() {
        let dir = std::env::temp_dir().join(format!("dove-custom-junit-{}", std::process::id()));
        fs::create_dir_all(dir.join("out")).expect("creating the folder");
        let report = dir.join("out").join("junit.xml");
        let project = project(&dir, &config(CustomFormat::Junit { report: "out/junit.xml".into() }));

        // Missing: nothing to read.
        let events = run(&project, "");
        assert!(results(&events).1.is_empty());

        // Written before the run: someone else's.
        fs::write(&report, include_str!("../../fixtures/custom/junit.xml")).expect("writing the report");
        let stale = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&report)
            .and_then(|file| file.set_modified(stale))
            .expect("aging the report");
        let events = run(&project, "");
        assert!(results(&events).1.is_empty());
        assert!(lines(&events).iter().any(|line| line.starts_with("Ignoring")));

        // Written by the run.
        let mut plan = CustomRunner.plan(&project, Selection::All).expect("a plan");
        let mut events = Vec::new();
        plan.parser.step(0, &mut events);
        fs::write(&report, include_str!("../../fixtures/custom/junit.xml")).expect("writing the report");
        plan.parser.line("3 tests", &mut events);
        plan.parser.finish(&mut events);
        let _ = fs::remove_dir_all(&dir);

        let (cases, results) = results(&events);
        let ids: Vec<&str> = cases.iter().map(|case| case.id.as_str()).collect();
        assert_eq!(ids, ["calc.Sums.adds", "calc.Sums.divides", "calc.Net.fetches"]);
        assert_eq!(cases[1].module, "calc.Sums");
        assert_eq!(cases[1].name, "divides");
        assert_eq!(cases[1].package, project.name);
        let outcomes: Vec<Outcome> = results.iter().map(|result| result.outcome).collect();
        assert_eq!(outcomes, [Outcome::Passed, Outcome::Failed, Outcome::Skipped]);
        assert_eq!(results[1].duration, Some(Duration::from_millis(10)));
        assert!(results[1].failure.is_some());
    }
}
