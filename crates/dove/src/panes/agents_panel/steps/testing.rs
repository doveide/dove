//! Tests and builds (`build test parser`, Build cards). A test run is a
//! card of its own (cell "Tests"): counted, not dumped. "Tests  dove-git"
//! with "1 failed · 11 passed", the failing tests first, each with its
//! file and line and what it got (a click opens it there), then how many
//! passed; Rerun failed runs them again in the test explorer, "Open in
//! Tests →" shows it. A build or check is a step: "Built --release" (E3),
//! what it was asked beyond its tool's own words.

use dove_agents::{BuildCard, BuildJob, BuildState, TestFailure, ToolCall, ToolCard};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Body, Kind, Object, Step, Tone, card, log::pill};
use crate::{kit::Control as _, panes::agents_panel::task_view::TaskView, theme::Tokens};

/// The failing tests a card lists; the rest are counted.
const LISTED: usize = 5;
/// What a failure's line keeps of its message.
const SAID: usize = 90;

pub(super) struct Testing;

impl Kind for Testing {
    fn id(&self) -> &'static str {
        "tests"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Build(_))) || call.title.starts_with("build ")
    }

    fn is_card(&self, call: &ToolCall) -> bool {
        matches!(&call.card, Some(ToolCard::Build(card)) if card.job == BuildJob::Test)
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let Some(ToolCard::Build(run)) = &call.card else { return step };
        let check = match run.job {
            BuildJob::Test => return step,
            BuildJob::Check => true,
            BuildJob::Build => false,
        };
        step.verb = match (run.state, check) {
            (BuildState::Running, false) => "Building",
            (BuildState::Running, true) => "Checking",
            (BuildState::Passed, false) => "Built",
            (BuildState::Passed, true) => "Checked",
            // Its end says how it stopped.
            (_, false) => "Build",
            (_, true) => "Check",
        }
        .into();
        // `cargo build --release`: its flags; none, nothing more.
        let flags: Vec<&str> = run.command.split_whitespace().skip_while(|word| !word.starts_with('-')).collect();
        step.object = if flags.is_empty() { Object::Nothing } else { Object::Code(flags.join(" ").into()) };
        step
    }

    fn card(&self, call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let Some(ToolCard::Build(run)) = &call.card else { return None };
        let t = body.t;
        let (label, tone) = counts(run);
        let head = card::header(IconName::FlaskConical, "Tests", Some(project(run).into()), Some(pill(label.into(), tone, t)), t);
        let mut rows = card::body();
        for (n, failure) in run.failures.iter().take(LISTED).enumerate() {
            rows = rows.child(failure_row(failure, body, n, cx));
        }
        let unlisted = (run.failed as usize).saturating_sub(run.failures.len().min(LISTED));
        if unlisted > 0 {
            rows = rows.child(div().pl(px(23.)).text_size(px(11.)).text_color(t.text_muted).child(format!("{unlisted} more failed")));
        }
        let passed = match run.state {
            BuildState::Running if run.passed == 0 => Some("Running…".to_string()),
            BuildState::Running => Some(format!("{} so far", super::count(run.passed as usize, "passed", "passed"))),
            _ if run.passed > 0 => Some(format!("{} passed", run.passed)),
            _ => None,
        };
        if let Some(passed) = passed {
            let done = run.state != BuildState::Running;
            rows = rows.child(
                h_flex()
                    .gap(px(7.))
                    .when(done, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green)))
                    .when(!done, |this| this.child(crate::kit::spinner(13., t.blue)))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(passed)),
            );
        }
        let mut left = Vec::new();
        if let (Some(project), false, false) = (run.tests.clone(), run.failures.is_empty(), run.state == BuildState::Running) {
            let ids: Vec<String> = run.failures.iter().map(|failure| failure.id.clone()).collect();
            left.push(
                card::link(body.at.id("tests-rerun"), "Rerun failed", t)
                    .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                        let request = crate::panes::tests::store::Request::Cases(project.clone(), ids.clone());
                        with_workspace(window, cx, move |workspace, window, cx| workspace.run_tests(request, window, cx));
                    }))
                    .into_any_element(),
            );
        }
        let open = quiet_link(body.at.id("tests-open"), "Open in Tests \u{2192}", t)
            .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                with_workspace(window, cx, |workspace, window, cx| workspace.show_tests(false, window, cx))
            }))
            .into_any_element();
        Some(card::shell(t).child(head).child(rows).child(foot(left, vec![open], t)).into_any_element())
    }
}

/// ✗ `gutter::zero_means_off` over "gutter.rs:141 · left: 150ms, right:
/// 0ns"; with a place, a click opens it there.
fn failure_row(failure: &TestFailure, body: &Body, n: usize, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let place = failure.location.as_ref().map(|place| {
        let name = super::file_name(&place.path);
        if place.line > 0 { format!("{name}:{}", place.line) } else { name }
    });
    let detail = [place, said(failure)].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ");
    let row = v_flex()
        .id(body.at.id(&format!("test-failure-{n}")))
        .w_full()
        .gap(px(6.))
        .rounded(px(4.))
        .child(
            h_flex().w_full().gap(px(7.)).child(Icon::new(IconName::X).size(px(16.)).text_color(t.red)).child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text)
                    .child(SharedString::from(failure.name.clone())),
            ),
        )
        .when(!detail.is_empty(), |this| {
            this.child(
                div()
                    .pl(px(23.))
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(detail.clone())),
            )
        });
    match failure.location.clone() {
        Some(place) => {
            let hover = t.veil(0x0d);
            row.control(accesskit::Role::Button, format!("{} failed: open {}", failure.name, detail), t)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(
                    cx.listener(move |view, _: &ClickEvent, window, cx| view.open_file_at(place.path.clone(), place.line, window, cx)),
                )
                .into_any_element()
        }
        None => row.into_any_element(),
    }
}

/// What a failure got, in a line: an assertion's values ("left: 150ms,
/// right: 0ns", as libtest names them: left is what it got), else the
/// expected and actual values, else its message's first line.
fn said(failure: &TestFailure) -> Option<String> {
    let lines: Vec<&str> = failure.message.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let values: Vec<&str> = lines.iter().copied().filter(|line| line.starts_with("left:") || line.starts_with("right:")).collect();
    let text = if !values.is_empty() {
        values.join(", ")
    } else if let (Some(expected), Some(actual)) = (&failure.expected, &failure.actual) {
        if failure.message.contains("left == right") || failure.message.contains("left != right") {
            format!("left: {}, right: {}", actual.trim(), expected.trim())
        } else {
            format!("expected {}, got {}", expected.trim(), actual.trim())
        }
    } else {
        lines.first()?.to_string()
    };
    let mut cut: String = text.chars().take(SAID).collect();
    if cut.len() < text.len() {
        cut.push('…');
    }
    Some(cut)
}

/// The pill: "1 failed · 11 passed" in red, "12 passed" in green, how far
/// a run is while it runs.
fn counts(run: &BuildCard) -> (String, Tone) {
    let mut counts = Vec::new();
    if run.failed > 0 {
        counts.push(format!("{} failed", run.failed));
    }
    if run.passed > 0 {
        counts.push(format!("{} passed", run.passed));
    }
    let counted = counts.join(" \u{b7} ");
    match run.state {
        BuildState::Running if counted.is_empty() => ("running".into(), Tone::Quiet),
        BuildState::Running => (counted, Tone::Quiet),
        BuildState::Passed if counted.is_empty() => ("passed".into(), Tone::Good),
        BuildState::Passed if run.failed == 0 => (counted, Tone::Good),
        BuildState::Passed | BuildState::Failed if !counted.is_empty() => (counted, Tone::Bad),
        BuildState::Passed | BuildState::Failed => ("failed".into(), Tone::Bad),
        BuildState::TimedOut => ("timed out".into(), Tone::Needs),
        BuildState::Stopped => ("stopped".into(), Tone::Quiet),
    }
}

/// What was tested: the package a command names (`cargo test -p
/// dove-git`), else the project's folder, else the command.
fn project(run: &BuildCard) -> String {
    let mut words = run.command.split_whitespace();
    while let Some(word) = words.next() {
        if (word == "-p" || word == "--package")
            && let Some(name) = words.next()
        {
            return name.to_string();
        }
        if let Some(name) = word.strip_prefix("--package=") {
            return name.to_string();
        }
    }
    // The test project's key: `Kind:root`.
    run.tests
        .as_deref()
        .and_then(|key| key.split_once(':'))
        .and_then(|(_, root)| std::path::Path::new(root).file_name())
        .map_or_else(|| run.command.clone(), |name| name.to_string_lossy().into_owned())
}

/// A card's link in the secondary ink ("Open in Tests →", "Logs", "Stop").
pub(super) fn quiet_link(id: SharedString, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    card::link(id, label, t).text_color(t.text_secondary)
}

/// A card's foot with links at the left and at the right.
pub(super) fn foot(left: Vec<AnyElement>, right: Vec<AnyElement>, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(12.))
        .px(px(9.))
        .py(px(6.))
        .bg(t.shade(0x24))
        .border_t_1()
        .border_color(t.veil(0x0f))
        .children(left)
        .child(div().flex_1())
        .children(right)
}

/// Run `act` on the workspace once this event is done.
pub(super) fn with_workspace(
    window: &mut Window,
    cx: &mut Context<TaskView>,
    act: impl FnOnce(&mut crate::workspace::Workspace, &mut Window, &mut Context<crate::workspace::Workspace>) + 'static,
) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| act(workspace, window, cx));
    });
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn run(command: &str, state: BuildState, passed: u32, failed: u32) -> BuildCard {
        BuildCard {
            job: BuildJob::Test,
            command: command.into(),
            state,
            passed,
            failed,
            skipped: 0,
            failures: Vec::new(),
            diagnostics: Vec::new(),
            errors: 0,
            warnings: 0,
            duration: None,
            watched: false,
            // Forward slashes split a path on every platform.
            tests: Some("Cargo:/code/dove/crates/dove-git".into()),
        }
    }

    /// E3's "Built --release": a build or check by its verb and its flags;
    /// a test run stays a card.
    #[test]
    fn a_build_reads_as_built_and_its_flags() {
        let line = |command: &str, job: BuildJob, state: BuildState| {
            let call = ToolCall {
                id: "b".into(),
                kind: dove_agents::ToolKind::Other,
                title: format!("build {command}"),
                status: dove_agents::ToolStatus::Done,
                output: String::new(),
                locations: Vec::new(),
                diff: None,
                duration: None,
                card: Some(ToolCard::Build(BuildCard { job, ..run(command, state, 0, 0) })),
                input: None,
                exit: None,
            };
            let blank = Step {
                item: 0,
                kind: "tests",
                icon: IconName::Hammer,
                verb: "Used".into(),
                object: Object::Note("build".into()),
                detail: None,
                counts: None,
                badge: None,
                end: super::super::End::Running,
                opens: false,
                shows_body: false,
                opened: None,
                time: None,
            };
            let step = Testing.step(&call, blank);
            (step.verb.to_string(), step.object)
        };
        assert_eq!(line("cargo build --release", BuildJob::Build, BuildState::Passed), ("Built".into(), Object::Code("--release".into())));
        assert_eq!(line("cargo check", BuildJob::Check, BuildState::Running), ("Checking".into(), Object::Nothing));
        assert_eq!(line("cargo build", BuildJob::Build, BuildState::Failed).0, "Build", "its end says it failed");
        assert_eq!(line("cargo test", BuildJob::Test, BuildState::Passed).0, "Used", "a test run is a card");
    }

    #[test]
    fn the_pill_counts_failures_first() {
        assert_eq!(counts(&run("cargo test", BuildState::Failed, 11, 1)), ("1 failed \u{b7} 11 passed".to_string(), Tone::Bad));
        assert_eq!(counts(&run("cargo test", BuildState::Passed, 12, 0)), ("12 passed".to_string(), Tone::Good));
        assert_eq!(counts(&run("cargo test", BuildState::Failed, 0, 0)), ("failed".to_string(), Tone::Bad));
        assert_eq!(counts(&run("cargo test", BuildState::Running, 0, 0)), ("running".to_string(), Tone::Quiet));
        assert_eq!(counts(&run("cargo test", BuildState::TimedOut, 3, 0)), ("timed out".to_string(), Tone::Needs));
    }

    #[test]
    fn the_project_is_the_package_else_the_folder() {
        assert_eq!(project(&run("cargo test -p dove-git --no-fail-fast", BuildState::Passed, 1, 0)), "dove-git");
        assert_eq!(project(&run("cargo test --package=dove-lsp", BuildState::Passed, 1, 0)), "dove-lsp");
        assert_eq!(project(&run("cargo test", BuildState::Passed, 1, 0)), "dove-git");
        let mut bare = run("pytest -q", BuildState::Passed, 1, 0);
        bare.tests = None;
        assert_eq!(project(&bare), "pytest -q");
    }

    #[test]
    fn a_failure_says_its_values_in_a_line() {
        let failure = |message: &str, expected: Option<&str>, actual: Option<&str>| TestFailure {
            name: "gutter::zero_means_off".into(),
            id: "gutter::zero_means_off".into(),
            message: message.into(),
            expected: expected.map(Into::into),
            actual: actual.map(Into::into),
            location: None,
        };
        let assertion = failure("assertion `left == right` failed\n  left: 150ms\n right: 0ns", None, None);
        assert_eq!(said(&assertion).as_deref(), Some("left: 150ms, right: 0ns"));
        let parsed = failure("assertion `left == right` failed", Some("0ns"), Some("150ms"));
        assert_eq!(said(&parsed).as_deref(), Some("left: 150ms, right: 0ns"));
        assert_eq!(said(&failure("values differ", Some("3"), Some("4"))).as_deref(), Some("expected 3, got 4"));
        assert_eq!(said(&failure("boom\nmore", None, None)).as_deref(), Some("boom"));
        assert_eq!(said(&failure("", None, None)), None);
    }
}
