//! The test detail pane: the selected test's result (the assertion's message,
//! its expected and actual values side by side, where it failed as a link,
//! the captured output, and a hand-off to an agent), or a project's run log.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_tests::{Kind, Location, TestCase, TestResult, tree::State};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    format, status_icon,
    store::{self, Request, Selected, TestStore},
};
use crate::{
    panes::{PaneDeps, problems::tile},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.test_detail";

/// Captured output lines shown at most (the rest are in the run log).
const MAX_OUTPUT: usize = 400;
/// A run log row.
const LOG_ROW: f32 = 19.;

/// What the pane shows, read from the store each frame.
enum Showing {
    Case {
        project: String,
        project_name: String,
        root: PathBuf,
        kind: Kind,
        case: TestCase,
        state: State,
        result: Option<Arc<TestResult>>,
        command: Option<SharedString>,
    },
    Log {
        project: String,
        name: String,
        command: Option<SharedString>,
        lines: usize,
    },
    Nothing,
}

pub struct TestDetailPanel {
    deps: PaneDeps,
    store: Entity<TestStore>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    log_scroll: UniformListScrollHandle,
    /// The source line a failure points at, read once per location.
    source: Option<(PathBuf, u32, Option<SharedString>)>,
    _subscriptions: Vec<Subscription>,
}

impl TestDetailPanel {
    pub fn new(deps: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store::store(cx);
        let root = deps.project.read(cx).root().to_path_buf();
        store.update(cx, |store, cx| store.ensure_root(&root, cx));
        let subscriptions = vec![cx.observe(&store, |_, _, cx| cx.notify())];
        Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            log_scroll: UniformListScrollHandle::new(),
            source: None,
            _subscriptions: subscriptions,
        }
    }

    fn showing(&self, cx: &App) -> Showing {
        let store = self.store.read(cx);
        match &store.selected {
            Some(Selected::Case { .. }) => match store.selected_case() {
                Some((entry, case)) => Showing::Case {
                    project: entry.key.clone(),
                    project_name: entry.project.name.clone(),
                    root: entry.project.root.clone(),
                    kind: entry.project.kind,
                    case: entry.cases[case].clone(),
                    state: entry.states[case],
                    result: entry.results[case].clone(),
                    command: entry.command.clone(),
                },
                None => Showing::Nothing,
            },
            Some(Selected::Project { project }) => match store.entry(project) {
                Some(entry) => Showing::Log {
                    project: entry.key.clone(),
                    name: entry.project.name.clone(),
                    command: entry.command.clone(),
                    lines: entry.log.len(),
                },
                None => Showing::Nothing,
            },
            None => Showing::Nothing,
        }
    }

    fn open(&self, location: Location, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.open_file_at(location.path, location.line, location.col, window, cx)
            });
        });
    }

    fn rerun(&self, project: String, id: String, cx: &mut Context<Self>) {
        self.store
            .update(cx, |store, cx| store.run(Request::Cases(project, vec![id]), cx));
    }

    fn debug(&self, project: &str, case: &TestCase, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.store.read(cx).entry(project).map(|entry| entry.project.clone()) else {
            return;
        };
        super::debug::start(project, case.clone(), self.deps.workspace.clone(), window, cx);
    }

    fn fix_with_agent(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Showing::Case {
            project_name,
            root,
            case,
            result,
            command,
            ..
        } = self.showing(cx)
        else {
            return;
        };
        let prompt = agent_prompt(&project_name, &root, &case, result.as_deref(), command.as_deref());
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
    }

    /// The trimmed source line at `location`, read once per location.
    fn source_line(&mut self, location: &Location) -> Option<SharedString> {
        if let Some((path, line, text)) = &self.source
            && *path == location.path
            && *line == location.line
        {
            return text.clone();
        }
        let text = std::fs::read_to_string(&location.path).ok().and_then(|text| {
            text.lines()
                .nth(location.line.checked_sub(1)? as usize)
                .map(|line| SharedString::from(line.trim().to_owned()))
                .filter(|line| !line.is_empty())
        });
        self.source = Some((location.path.clone(), location.line, text.clone()));
        text
    }

    fn render_case(
        &mut self,
        project: String,
        root: &Path,
        kind: Kind,
        case: &TestCase,
        state: State,
        result: Option<&TestResult>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let failure = result.and_then(|result| result.failure.as_ref());
        let mut body = v_flex().w_full().gap(px(10.)).px(px(16.)).py(px(12.));
        match (state, failure) {
            (State::Failed, Some(failure)) => {
                let has_values = failure.expected.is_some() && failure.actual.is_some();
                let message = if has_values {
                    format::first_line(&failure.message).to_owned()
                } else {
                    failure.message.trim().to_owned()
                };
                if !message.is_empty() {
                    body = body.child(
                        div()
                            .w_full()
                            .font_family(t.mono_font.clone())
                            .text_size(px(13.))
                            .text_color(t.danger)
                            .child(SharedString::from(message)),
                    );
                }
                if let (Some(expected), Some(actual)) = (&failure.expected, &failure.actual) {
                    body = body.child(value_boxes(expected, actual, &t));
                }
                if let Some(location) = &failure.location {
                    body = body.child(self.location_row("tests-detail-fail-at", location, root, "panicked here", cx));
                }
            }
            (State::Failed, None) => {
                body = body.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(t.danger)
                        .child("Failed. The runner reported no message; the run log has its output."),
                );
            }
            _ => {
                let (text, color): (SharedString, Hsla) = match state {
                    State::Passed => (
                        match result.and_then(|result| result.duration) {
                            Some(duration) => format!("Passed in {}", format::duration(duration)).into(),
                            None => "Passed".into(),
                        },
                        t.status_done,
                    ),
                    State::Skipped => ("Skipped".into(), t.text_muted),
                    State::Running => ("Running…".into(), t.accent),
                    State::Queued => ("Waiting to run…".into(), t.accent),
                    State::NotRun | State::Failed => ("Not run yet".into(), t.text_muted),
                };
                body = body.child(div().text_size(px(12.5)).text_color(color).child(text));
            }
        }
        if let Some(location) = &case.location {
            body = body.child(self.location_row("tests-detail-defined-at", location, root, "defined here", cx));
        }
        let output: &[String] = result.map_or(&[], |result| &result.output);
        if !output.is_empty() {
            let shown = &output[output.len().saturating_sub(MAX_OUTPUT)..];
            body = body
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child("Captured output"),
                )
                .child(
                    v_flex()
                        .w_full()
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(t.well_bg)
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.5))
                        .children(shown.iter().map(|line| {
                            let color = if format::is_alarming(line) { t.warning } else { t.text_secondary };
                            div()
                                .w_full()
                                .min_h(px(20.))
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .text_color(color)
                                .child(SharedString::from(line.clone()))
                        })),
                );
        }
        if state == State::Failed {
            body = body.child(self.render_hand_off(failure.and_then(|failure| failure.location.clone()), kind, cx));
        } else if matches!(state, State::NotRun | State::Skipped) {
            let id = case.id.clone();
            body = body.child(
                h_flex().child(
                    h_flex()
                        .id("tests-detail-run")
                        .gap(px(6.))
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(px(8.))
                        .bg(t.raised_bg)
                        .text_size(px(12.))
                        .text_color(t.text)
                        .cursor_pointer()
                        .hover(|style| style.bg(t.hover_bg))
                        .child(Icon::new(IconName::Play).size(px(12.)).text_color(t.text_secondary))
                        .child("Run test")
                        .on_click(cx.listener(move |this, _, _, cx| this.rerun(project.clone(), id.clone(), cx))),
                ),
            );
        }
        div()
            .id("tests-detail-body")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(body)
            .into_any_element()
    }

    /// "⛓ crates/dove-terminal/src/grid.rs:214:9  panicked here", a link.
    fn location_row(
        &self,
        id: &'static str,
        location: &Location,
        root: &Path,
        note: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let workspace_root = self.deps.project.read(cx).root().to_path_buf();
        let shown = location
            .path
            .strip_prefix(&workspace_root)
            .or_else(|_| location.path.strip_prefix(root))
            .unwrap_or(&location.path)
            .to_string_lossy()
            .replace('\\', "/");
        let label = match (location.line, location.col) {
            (0, _) => shown,
            (line, 0) => format!("{shown}:{line}"),
            (line, col) => format!("{shown}:{line}:{col}"),
        };
        let target = location.clone();
        h_flex()
            .w_full()
            .gap(px(8.))
            .child(Icon::new(IconName::Link).size(px(13.)).text_color(t.text_muted))
            .child(
                div()
                    .id(id)
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.link)
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .child(SharedString::from(label))
                    .on_click(cx.listener(move |this, _, window, cx| this.open(target.clone(), window, cx))),
            )
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(note))
    }

    /// The failing line in a sentence, and Fix with agent.
    fn render_hand_off(&mut self, location: Option<Location>, kind: Kind, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let source = location.as_ref().and_then(|location| self.source_line(location));
        let file = location.as_ref().and_then(|location| {
            location
                .path
                .file_name()
                .map(|name| format!("{}:{}", name.to_string_lossy(), location.line))
        });
        let text: SharedString = match (source, file) {
            (Some(source), Some(file)) => format!("It fails at `{source}` ({file}). An agent can trace it and fix it.").into(),
            (None, Some(file)) => format!("It fails at {file}. An agent can trace it and fix it.").into(),
            _ => format!("Hand the failure and its output to an agent to fix it and rerun it with {}.", kind.label()).into(),
        };
        h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(10.))
            .bg(t.accent_tint)
            .child(Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(text),
            )
            .child(
                div()
                    .id("tests-fix-with-agent")
                    .flex_none()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .bg(t.primary)
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.on_primary)
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.9))
                    .child("Fix with agent")
                    .on_click(cx.listener(|this, _, window, cx| this.fix_with_agent(window, cx))),
            )
    }

    fn render_log(&self, project: String, lines: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        if lines == 0 {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child("No output yet: run the project's tests.")
                .into_any_element();
        }
        uniform_list(
            "tests-log",
            lines,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let t = tokens(cx);
                let store = this.store.read(cx);
                let Some(entry) = store.entry(&project) else {
                    return Vec::new();
                };
                range
                    .filter_map(|ix| entry.log.get(ix).cloned())
                    .map(|line| {
                        let plain = dove_build::ansi::strip(&line);
                        let color = if format::is_alarming(&plain) { t.warning } else { t.text_secondary };
                        div()
                            .h(px(LOG_ROW))
                            .px(px(16.))
                            .whitespace_nowrap()
                            .text_color(color)
                            .child(SharedString::from(plain.into_owned()))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .py(px(8.))
        .font_family(t.mono_font.clone())
        .text_size(px(12.))
        .track_scroll(&self.log_scroll)
        .into_any_element()
    }

    fn header_button(id: &'static str, icon: IconName, label: &'static str, t: &Tokens) -> Stateful<Div> {
        h_flex()
            .id(id)
            .flex_none()
            .gap(px(6.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .font_weight(FontWeight::NORMAL)
            .text_size(px(12.))
            .text_color(t.text)
            .child(Icon::new(icon).size(px(12.)).text_color(t.text_secondary))
            .child(label)
    }
}

/// The two assertion values side by side: what was expected (right) in
/// green, what came (left) in red with the difference when both are numbers.
fn value_boxes(expected: &str, actual: &str, t: &Tokens) -> impl IntoElement {
    let delta = format::delta(actual, expected);
    let value = |text: &str| {
        div()
            .font_family(t.mono_font.clone())
            .text_size(px(if text.contains('\n') || text.len() > 60 { 12.5 } else { 18. }))
            .text_color(t.text)
            .child(SharedString::from(text.to_owned()))
    };
    let card = |color: Hsla| {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(10.))
            .bg(color.opacity(0.08))
            .border_1()
            .border_color(color.opacity(0.267))
    };
    h_flex()
        .w_full()
        .items_start()
        .gap(px(10.))
        .child(
            card(t.status_done)
                .child(div().text_size(px(11.5)).text_color(t.status_done).child("expected (right)"))
                .child(value(expected)),
        )
        .child(
            card(t.danger)
                .child(div().text_size(px(11.5)).text_color(t.danger).child("actual (left)"))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.))
                        .child(value(actual))
                        .when_some(delta, |this, delta| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(t.danger)
                                    .child(SharedString::from(delta)),
                            )
                        }),
                ),
        )
}

/// What "Fix with agent" asks: the failing test, how it failed, its output,
/// and how to run it again.
pub fn agent_prompt(
    project: &str,
    root: &Path,
    case: &TestCase,
    result: Option<&TestResult>,
    command: Option<&str>,
) -> String {
    let mut prompt = format!(
        "The test `{}` in {} ({}) fails. Find the cause and fix it (fix the code, or the test if the test is wrong), then run the test again to confirm it passes.\n",
        case.name,
        case.package,
        if project.is_empty() { root.display().to_string() } else { project.to_owned() },
    );
    if let Some(location) = &case.location {
        prompt.push_str(&format!("Defined at {}:{}.\n", location.path.display(), location.line));
    }
    if let Some(failure) = result.and_then(|result| result.failure.as_ref()) {
        if !failure.message.trim().is_empty() {
            prompt.push_str(&format!("\nFailure:\n```\n{}\n```\n", failure.message.trim()));
        }
        if let (Some(expected), Some(actual)) = (&failure.expected, &failure.actual) {
            prompt.push_str(&format!("Expected: {expected}\nActual: {actual}\n"));
        }
        if let Some(location) = &failure.location {
            prompt.push_str(&format!(
                "It failed at {}:{}:{}.\n",
                location.path.display(),
                location.line,
                location.col
            ));
        }
    }
    if let Some(result) = result.filter(|result| !result.output.is_empty()) {
        let tail = &result.output[result.output.len().saturating_sub(60)..];
        prompt.push_str(&format!("\nCaptured output:\n```\n{}\n```\n", tail.join("\n")));
    }
    if let Some(command) = command {
        prompt.push_str(&format!("\nThe explorer ran: `{command}`\n"));
    }
    prompt
}

impl EventEmitter<PanelEvent> for TestDetailPanel {}

impl Focusable for TestDetailPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TestDetailPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for TestDetailPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Test result".into())
    }

    /// The test's state and name, its package and time; or "Output" and
    /// the project for a run log.
    fn title(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let meta = |text: String| {
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(12.))
                .font_weight(FontWeight::NORMAL)
                .text_color(t.text_muted)
                .child(SharedString::from(text))
        };
        match self.showing(cx) {
            Showing::Case { case, state, result, .. } => {
                let mut parts = vec![case.package.clone()];
                if let Some(duration) = result.as_ref().and_then(|result| result.duration) {
                    parts.push(format::duration(duration));
                }
                h_flex()
                    .gap(px(8.))
                    .min_w_0()
                    .child(status_icon("tests-detail-state", state, 15., &t, cx))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(SharedString::from(case.name)),
                    )
                    .child(meta(parts.join(" · ")))
                    .into_any_element()
            }
            Showing::Log { name, command, .. } => h_flex()
                .gap(px(8.))
                .min_w_0()
                .child(tile(IconName::ScrollText, t.accent))
                .child(div().flex_none().child("Output"))
                .child(meta(command.map_or(name, |command| command.to_string())))
                .into_any_element(),
            Showing::Nothing => {
                let _ = window;
                h_flex()
                    .gap(px(8.))
                    .child(tile(IconName::FlaskConical, t.accent))
                    .child("Test result")
                    .into_any_element()
            }
        }
    }

    /// Rerun and Debug test.
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let Showing::Case { project, case, kind, .. } = self.showing(cx) else {
            return None;
        };
        let (rerun_project, rerun_id) = (project.clone(), case.id.clone());
        let debug_case = case.clone();
        Some(
            h_flex()
                .gap(px(6.))
                .child(
                    Self::header_button("tests-detail-rerun", IconName::RotateCcw, "Rerun", &t).on_click(cx.listener(
                        move |this, _, _, cx| this.rerun(rerun_project.clone(), rerun_id.clone(), cx),
                    )),
                )
                .when(kind != Kind::Custom, |this| {
                    this.child(
                        Self::header_button("tests-detail-debug", IconName::Bug, "Debug test", &t)
                            .tooltip(|window, cx| Tooltip::new("Run this test under a debugger, in a terminal").build(window, cx))
                            .on_click(cx.listener(move |this, _, window, cx| this.debug(&project, &debug_case, window, cx))),
                    )
                }),
        )
    }

    /// Go to the test, copy it, fix it with an agent, or see the run log.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let weak = cx.weak_entity();
        match self.showing(cx) {
            Showing::Case {
                project,
                case,
                state,
                result,
                ..
            } => {
                let location = case.location.clone();
                let open = weak.clone();
                let fix = weak.clone();
                let log = self.store.clone();
                let name = case.name.clone();
                let failure_text = result
                    .as_ref()
                    .and_then(|result| result.failure.as_ref())
                    .map(|failure| failure.message.clone());
                menu.item(
                    PopupMenuItem::new("Go to test")
                        .icon(IconName::FileCode)
                        .disabled(location.is_none())
                        .on_click(move |_, window, cx| {
                            if let Some(location) = location.clone() {
                                let _ = open.update(cx, |this, cx| this.open(location, window, cx));
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new("Copy test name")
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))),
                )
                .item(
                    PopupMenuItem::new("Copy failure")
                        .icon(IconName::ClipboardCopy)
                        .disabled(failure_text.is_none())
                        .on_click(move |_, _, cx| {
                            if let Some(text) = failure_text.clone() {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new("Fix with agent")
                        .icon(IconName::Sparkles)
                        .disabled(state != State::Failed)
                        .on_click(move |_, window, cx| {
                            let _ = fix.update(cx, |this, cx| this.fix_with_agent(window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Show run output")
                        .icon(IconName::ScrollText)
                        .on_click(move |_, _, cx| {
                            let project = project.clone();
                            log.update(cx, |store, cx| store.select(Some(Selected::Project { project }), cx));
                        }),
                )
            }
            Showing::Log { project, .. } => {
                let store = self.store.clone();
                menu.item(PopupMenuItem::new("Run project tests").icon(IconName::Play).on_click(move |_, _, cx| {
                    let project = project.clone();
                    store.update(cx, |store, cx| store.run(Request::Project(project), cx));
                }))
            }
            Showing::Nothing => menu.label("Select a test in the explorer"),
        }
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for TestDetailPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let content = match self.showing(cx) {
            Showing::Case {
                project,
                root,
                kind,
                case,
                state,
                result,
                ..
            } => self.render_case(project, &root, kind, &case, state, result.as_deref(), cx),
            Showing::Log { project, lines, .. } => self.render_log(project, lines, cx),
            Showing::Nothing => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(Icon::new(IconName::FlaskConical).size(px(22.)).text_color(t.text_muted))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child("Select a test in the explorer to see its result."),
                )
                .into_any_element(),
        };
        div()
            .id("dove-test-detail")
            .track_focus(&self.focus_handle)
            .size_full()
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use dove_tests::{Failure, Outcome};

    use super::*;
    // `gpui_kit::*` brings gpui's `test`; these are plain tests.
    use core::prelude::v1::test;

    #[test]
    fn agent_prompt_carries_the_failure() {
        let case = TestCase {
            id: "x".into(),
            package: "dove-terminal".into(),
            module: "grid".into(),
            name: "grid::resize_keeps_scrollback".into(),
            location: Some(Location::new("/p/src/grid.rs", 207, 0)),
        };
        let mut result = TestResult::new("x", Outcome::Failed);
        result.failure = Some(Failure {
            message: "assertion `left == right` failed".into(),
            expected: Some("10_000".into()),
            actual: Some("9_976".into()),
            location: Some(Location::new("/p/src/grid.rs", 214, 9)),
        });
        result.output = vec!["resize 120x40 -> 80x40".into()];
        let prompt = agent_prompt("dove", Path::new("/p"), &case, Some(&result), Some("cargo test -p dove-terminal"));
        assert!(prompt.starts_with("The test `grid::resize_keeps_scrollback` in dove-terminal (dove) fails."));
        assert!(prompt.contains("Expected: 10_000\nActual: 9_976"));
        assert!(prompt.contains("grid.rs:214:9"));
        assert!(prompt.contains("resize 120x40 -> 80x40"));
        assert!(prompt.contains("`cargo test -p dove-terminal`"));
    }
}
