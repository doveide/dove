//! The test explorer pane: totals and the session's time, Rerun failed, Run
//! all and Watch, a filter with a status chip, and the tree of tests with
//! their state and time, streamed in while they run.

use std::{collections::HashSet, ops::Range, rc::Rc};

use dove_tests::{
    Kind,
    tree::{self, GroupKey, ProjectView, Row, State, StatusFilter, Summary, View},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    form::CustomForm,
    format, kind_icon, status_icon,
    store::{self, Discovering, Request, Selected, TestStore, TestsEvent},
};
use crate::{
    panes::{HOVER_EASE, PaneDeps, SELECT_EASE, Tool, Tools, ease, ease_id, file_icon, mix, problems::tile},
    project::ProjectEvent,
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.tests";

/// A tree row and the 1px between rows.
const ROW_HEIGHT: f32 = 26.;
const ROW_PITCH: f32 = 27.;
/// Indent per tree level.
const INDENT: f32 = 16.;

/// A row of the pane: one of the tree's, or a project whose tests aren't
/// listed (still discovering, or discovery failed, or none found).
#[derive(Clone, Debug, PartialEq, Eq)]
enum PaneRow {
    Tree(Row),
    Unlisted { project: usize },
}

pub struct TestsPanel {
    deps: PaneDeps,
    store: Entity<TestStore>,
    focus_handle: FocusHandle,
    filter: Entity<InputState>,
    status: StatusFilter,
    hide_passed: bool,
    group_projects: bool,
    group_modules: bool,
    expanded: HashSet<GroupKey>,
    rows: Vec<PaneRow>,
    scroll: UniformListScrollHandle,
    hovered: Option<usize>,
    /// The "Add a test command" form, while open.
    form: Option<Entity<CustomForm>>,
    tools: Tools,
    _subscriptions: Vec<Subscription>,
}

impl TestsPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store::store(cx);
        let root = deps.project.read(cx).root().to_path_buf();
        store.update(cx, |store, cx| store.ensure_root(&root, cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tests…"));
        let subscriptions = vec![
            cx.observe(&store, |this, _, cx| this.rebuild(cx)),
            cx.subscribe(&store, |this, _, event: &TestsEvent, cx| match event {
                TestsEvent::Finished { failed } if *failed > 0 => this.open_failures(cx),
                TestsEvent::Finished { .. } => {}
            }),
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.rebuild(cx);
                }
            }),
            cx.subscribe(&deps.project, |this, project, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::RootChanged) {
                    let root = project.read(cx).root().to_path_buf();
                    this.expanded.clear();
                    this.store.update(cx, |store, cx| store.ensure_root(&root, cx));
                }
            }),
        ];
        let weak = cx.weak_entity();
        let tools: Tools = Rc::new([Tool {
            id: "tests-hide-passed",
            icon: IconName::Eye,
            label: "Show or hide passed tests",
            run: Box::new(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.hide_passed = !this.hide_passed;
                    this.rebuild(cx);
                });
            }),
        }]);
        let mut this = Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            filter,
            status: StatusFilter::All,
            hide_passed: false,
            group_projects: false,
            group_modules: false,
            expanded: HashSet::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            hovered: None,
            form: None,
            tools,
            _subscriptions: subscriptions,
        };
        this.open_failures(cx);
        this.rebuild(cx);
        this
    }

    /// The hide-passed eye, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    /// Open the packages (and projects and modules) holding failed tests.
    fn open_failures(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        for entry in &store.projects {
            for package in &entry.packages {
                for module in &package.modules {
                    if module.cases.iter().any(|&case| entry.states[case] == State::Failed) {
                        self.expanded.insert(GroupKey::Project(entry.key.clone()));
                        self.expanded
                            .insert(GroupKey::Package(entry.key.clone(), package.name.clone()));
                        self.expanded.insert(GroupKey::Module(
                            entry.key.clone(),
                            package.name.clone(),
                            module.name.clone(),
                        ));
                    }
                }
            }
        }
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value().to_string();
        let store = self.store.read(cx);
        let views: Vec<ProjectView<'_>> = store
            .projects
            .iter()
            .map(|entry| ProjectView {
                key: &entry.key,
                cases: &entry.cases,
                packages: &entry.packages,
            })
            .collect();
        let view = View {
            expanded: &self.expanded,
            query: &query,
            status: self.status,
            group_projects: self.group_projects,
            group_modules: self.group_modules,
            hide_passed: self.hide_passed,
        };
        let mut rows: Vec<PaneRow> = tree::rows(&views, &view, |project, case| store.projects[project].states[case])
            .into_iter()
            .map(PaneRow::Tree)
            .collect();
        if !view.filtering() {
            rows.extend(
                store
                    .projects
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| entry.cases.is_empty())
                    .map(|(project, _)| PaneRow::Unlisted { project }),
            );
        }
        self.rows = rows;
        if self.hovered.is_some_and(|ix| ix >= self.rows.len()) {
            self.hovered = None;
        }
        cx.notify();
    }

    fn toggle(&mut self, key: GroupKey, cx: &mut Context<Self>) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.rebuild(cx);
    }

    fn cycle_status(&mut self, cx: &mut Context<Self>) {
        let at = StatusFilter::ALL.iter().position(|&s| s == self.status).unwrap_or(0);
        self.status = StatusFilter::ALL[(at + 1) % StatusFilter::ALL.len()];
        self.rebuild(cx);
    }

    fn set_hovered(&mut self, ix: usize, hovered: bool, cx: &mut Context<Self>) {
        let next = if hovered {
            Some(ix)
        } else if self.hovered == Some(ix) {
            None
        } else {
            self.hovered
        };
        if next != self.hovered {
            self.hovered = next;
            cx.notify();
        }
    }

    /// Select a test and show its result in the detail pane.
    fn select_case(&mut self, project: usize, case: usize, window: &mut Window, cx: &mut Context<Self>) {
        let selected = {
            let store = self.store.read(cx);
            let Some(entry) = store.projects.get(project) else {
                return;
            };
            let Some(test) = entry.cases.get(case) else {
                return;
            };
            Selected::Case {
                project: entry.key.clone(),
                id: test.id.clone(),
            }
        };
        self.store.update(cx, |store, cx| store.select(Some(selected), cx));
        self.show_detail(window, cx);
    }

    /// Select a project's run log and show it in the detail pane.
    fn select_log(&mut self, project: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.store.read(cx).projects.get(project).map(|entry| entry.key.clone()) else {
            return;
        };
        self.store
            .update(cx, |store, cx| store.select(Some(Selected::Project { project: key }), cx));
        self.show_detail(window, cx);
    }

    fn show_detail(&self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.show_test_detail(window, cx));
        });
    }

    /// Open the file a test is defined in, at its line.
    fn go_to(&self, project: usize, case: usize, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(location) = store
            .projects
            .get(project)
            .and_then(|entry| entry.cases.get(case))
            .and_then(|case| case.location.clone())
        else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.open_file_at(location.path, location.line, location.col, window, cx)
            });
        });
    }

    /// Run the tests of a row: one test, or every test under a group.
    fn run_row(&mut self, row: &Row, cx: &mut Context<Self>) {
        let request = {
            let store = self.store.read(cx);
            let project = match row {
                Row::Project { project, .. }
                | Row::Package { project, .. }
                | Row::Module { project, .. }
                | Row::Case { project, .. } => *project,
            };
            let Some(entry) = store.projects.get(project) else {
                return;
            };
            let cases: Vec<usize> = match row {
                Row::Project { .. } => return self.run(Request::Project(entry.key.clone()), cx),
                Row::Package { package, .. } => tree::group_cases(&entry.packages, Some(*package), None),
                Row::Module { package, module, .. } => tree::group_cases(&entry.packages, Some(*package), Some(*module)),
                Row::Case { case, .. } => vec![*case],
            };
            Request::Cases(
                entry.key.clone(),
                cases.into_iter().map(|case| entry.cases[case].id.clone()).collect(),
            )
        };
        self.run(request, cx);
    }

    fn run(&mut self, request: Request, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.run(request, cx));
    }

    fn debug(&mut self, project: usize, case: usize, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(entry) = store.projects.get(project) else {
            return;
        };
        let Some(test) = entry.cases.get(case) else {
            return;
        };
        let (project, test) = (entry.project.clone(), test.clone());
        super::debug::start(project, test, self.deps.workspace.clone(), window, cx);
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.deps.project.read(cx).root().to_path_buf();
        let existing = store::custom_config(&root);
        let weak = cx.weak_entity();
        let form = cx.new(|cx| {
            CustomForm::new(
                existing,
                Rc::new(move |config, cx: &mut App| {
                    let _ = weak.update(cx, |this, cx| {
                        this.form = None;
                        if let Some(config) = config {
                            this.store.update(cx, |store, cx| store.set_custom(Some(config), cx));
                        }
                        cx.notify();
                    });
                }),
                window,
                cx,
            )
        });
        self.form = Some(form);
        cx.notify();
    }

    fn render_summary(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let counts = store.counts();
        let not_run = counts.total - counts.passed - counts.failed - counts.skipped;
        let count = |icon: IconName, color: Hsla, value: u32, tip: &'static str| {
            h_flex()
                .id(tip)
                .flex_none()
                .gap(px(5.))
                .child(Icon::new(icon).size(px(13.)).text_color(color))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(t.text)
                        .child(SharedString::from(value.to_string())),
                )
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        };
        let time = match (store.progress(), store.elapsed()) {
            (Some((done, planned)), elapsed) => {
                let elapsed = elapsed.map(format::duration).unwrap_or_default();
                if planned > 0 {
                    format!("{done}/{planned} · {elapsed}")
                } else {
                    format!("{done} · {elapsed}")
                }
            }
            (None, Some(elapsed)) => format::duration(elapsed),
            (None, None) => String::new(),
        };
        let running = store.is_running();
        h_flex()
            .flex_none()
            .w_full()
            .gap(px(12.))
            .pt(px(2.))
            .px(px(8.))
            .pb(px(8.))
            .child(count(IconName::CircleCheck, t.status_done, counts.passed, "Passed"))
            .child(count(IconName::CircleX, t.danger, counts.failed, "Failed"))
            .child(count(IconName::CircleDashed, t.text_muted, counts.skipped, "Skipped"))
            .when(not_run > 0, |this| {
                this.child(count(IconName::Circle, t.line_number, not_run, "Not run"))
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(if running { t.accent } else { t.text_muted })
                    .child(SharedString::from(time)),
            )
    }

    fn render_actions(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let failed = store.counts().failed;
        // A run waiting for discovery can be stopped too.
        let running = store.is_running() || store.is_pending();
        let has_tests = store.projects.iter().any(|entry| !entry.cases.is_empty() || entry.project.kind == Kind::Custom);
        let watch = store.watch;
        let on = ease(
            ease_id("tests-watch", cx.entity_id().as_u64()),
            if watch { 1. } else { 0. },
            SELECT_EASE,
            window,
            cx,
        );
        let primary = |id: &'static str, icon: IconName, label: &'static str| {
            h_flex()
                .id(id)
                .flex_none()
                .gap(px(6.))
                .px(px(11.))
                .py(px(5.))
                .rounded(px(8.))
                .bg(t.primary)
                .cursor_pointer()
                .hover(|style| style.opacity(0.9))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.on_primary)
                .child(Icon::new(icon).size(px(13.)).text_color(t.on_primary))
                .child(label)
        };
        let secondary = |id: &'static str, icon: IconName, label: &'static str, enabled: bool| {
            h_flex()
                .id(id)
                .flex_none()
                .gap(px(6.))
                .px(px(11.))
                .py(px(5.))
                .rounded(px(8.))
                .bg(t.raised_bg)
                .text_size(px(12.5))
                .text_color(t.text)
                .when(enabled, |this| {
                    this.cursor_pointer().hover(|style| style.bg(t.hover_bg))
                })
                .when(!enabled, |this| this.opacity(0.5))
                .child(Icon::new(icon).size(px(13.)).text_color(t.text_secondary))
                .child(label)
        };
        let lead = if running {
            primary("tests-stop", IconName::Square, "Stop")
                .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.stop(cx))))
                .into_any_element()
        } else if failed > 0 {
            primary("tests-rerun-failed", IconName::RotateCcw, "Rerun failed")
                .on_click(cx.listener(|this, _, _, cx| this.run(Request::Failed, cx)))
                .into_any_element()
        } else {
            primary("tests-run-all-primary", IconName::Play, "Run all")
                .when(!has_tests, |this| this.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.run(Request::All, cx)))
                .into_any_element()
        };
        let run_all = (running || failed > 0).then(|| {
            secondary("tests-run-all", IconName::Play, "Run all", has_tests && !running).on_click(cx.listener(
                move |this, _, _, cx| {
                    if !running {
                        this.run(Request::All, cx);
                    }
                },
            ))
        });
        let watch_toggle = h_flex()
            .id("tests-watch")
            .flex_none()
            .gap(px(6.))
            // With the 1px border, the design's 5px × 10px padding.
            .px(px(9.))
            .py(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(mix(t.border_strong, t.accent_border, on * 0.5))
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .child(
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(mix(t.text_muted, t.status_done, on)),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(mix(t.text_secondary, t.text, on))
                    .child("Watch"),
            )
            .tooltip(move |window, cx| {
                Tooltip::new(if watch {
                    "Saving a file reruns its project's tests · on"
                } else {
                    "Saving a file reruns its project's tests · off"
                })
                .build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.store.update(cx, |store, cx| {
                    let on = !store.watch;
                    store.set_watch(on, cx);
                })
            }));
        h_flex()
            .flex_none()
            .w_full()
            .items_start()
            .gap(px(6.))
            .px(px(6.))
            .pb(px(8.))
            .child(lead)
            .children(run_all)
            .child(div().flex_1())
            .child(watch_toggle)
    }

    fn render_filter(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let status = self.status;
        let on = ease(
            ease_id("tests-status-filter", cx.entity_id().as_u64()),
            if status == StatusFilter::All { 0. } else { 1. },
            SELECT_EASE,
            window,
            cx,
        );
        h_flex()
            .flex_none()
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.border)
            .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.text_muted))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.filter)
                        .small()
                        .appearance(false)
                        .cleanable(true)
                        .px_0()
                        .text_size(px(12.5)),
                ),
            )
            .child(
                div()
                    .id("tests-status")
                    .flex_none()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(mix(t.text_muted, t.accent, on))
                    .hover(|style| style.text_color(t.text))
                    .child(status.label())
                    .tooltip(|window, cx| Tooltip::new("Show tests by status: all, failed, passed, skipped, not run").build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_status(cx))),
            )
    }

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let selected = match &row {
            PaneRow::Tree(Row::Case { project, case, .. }) => {
                let store = self.store.read(cx);
                matches!(
                    (&store.selected, store.projects.get(*project)),
                    (Some(Selected::Case { project: key, id }), Some(entry))
                        if *key == entry.key && entry.cases.get(*case).is_some_and(|test| test.id == *id)
                )
            }
            _ => false,
        };
        let hovered = self.hovered == Some(ix);
        let hover = ease(
            ease_id("tests-row-hover", ix as u64),
            if hovered && !selected { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );
        let picked = ease(
            ease_id("tests-row-selected", ix as u64),
            if selected { 1. } else { 0. },
            SELECT_EASE,
            window,
            cx,
        );
        let body = match row {
            PaneRow::Tree(Row::Case { project, case, depth, state }) => {
                self.render_case(ix, project, case, depth, state, hovered, picked, &t, cx)
            }
            PaneRow::Tree(group) => self.render_group(ix, group, hovered, &t, cx),
            PaneRow::Unlisted { project } => self.render_unlisted(ix, project, &t, cx),
        };
        div()
            .w_full()
            .h(px(ROW_PITCH))
            .pb(px(1.))
            .child(
                body.when(hover > 0.01, |this| this.bg(t.hover_bg.opacity(hover)))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.set_hovered(ix, *hovered, cx))),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_case(
        &self,
        ix: usize,
        project: usize,
        case: usize,
        depth: u8,
        state: State,
        hovered: bool,
        picked: f32,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let store = self.store.read(cx);
        let entry = &store.projects[project];
        let test = &entry.cases[case];
        let duration = entry.results[case]
            .as_ref()
            .and_then(|result| result.duration)
            .map(|duration| SharedString::from(format::duration(duration)));
        let name = SharedString::from(test.name.clone());
        let can_debug = entry.project.kind != Kind::Custom;
        let has_location = test.location.is_some();
        let failed = state == State::Failed;
        let tint = if failed { t.danger.opacity(0.12) } else { t.accent_tint };
        let row = Row::Case { project, case, depth, state };
        let actions = hovered.then(|| {
            let run_row = row.clone();
            h_flex()
                .flex_none()
                .gap(px(2.))
                .child(row_button(("tests-run-case", ix), IconName::Play, "Run test", t).on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.run_row(&run_row, cx);
                    },
                )))
                .when(can_debug, |this| {
                    this.child(row_button(("tests-debug-case", ix), IconName::Bug, "Debug test", t).on_click(
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.debug(project, case, window, cx);
                        }),
                    ))
                })
                .when(has_location, |this| {
                    this.child(row_button(("tests-goto-case", ix), IconName::FileCode, "Go to test", t).on_click(
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.go_to(project, case, window, cx);
                        }),
                    ))
                })
        });
        h_flex()
            .id(("tests-case", ix))
            .h(px(ROW_HEIGHT))
            .pl(px(10. + INDENT * f32::from(depth)))
            .pr(px(10.))
            .gap(px(7.))
            .rounded(px(7.))
            .cursor_pointer()
            .when(picked > 0.01, |this| this.bg(tint.opacity(picked)))
            .child(div().flex_none().w(px(12.)))
            .child(status_icon(("tests-case-state", ix), state, 14., t, cx))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(if failed { t.text } else { t.text_secondary })
                    .child(name),
            )
            .child(div().flex_1())
            .map(|this| match actions {
                Some(actions) => this.child(actions),
                None => this.when_some(duration, |this, duration| {
                    this.child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.line_number)
                            .child(duration),
                    )
                }),
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 {
                    this.go_to(project, case, window, cx);
                } else {
                    this.select_case(project, case, window, cx);
                }
            }))
    }

    fn render_group(&self, ix: usize, row: Row, hovered: bool, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let store = self.store.read(cx);
        let (project, depth, expanded, summary) = match row {
            Row::Project {
                project,
                depth,
                expanded,
                summary,
            }
            | Row::Package {
                project,
                depth,
                expanded,
                summary,
                ..
            }
            | Row::Module {
                project,
                depth,
                expanded,
                summary,
                ..
            } => (project, depth, expanded, summary),
            Row::Case { .. } => unreachable!("cases are drawn by render_case"),
        };
        let entry = &store.projects[project];
        let (name, icon, key) = match row {
            Row::Project { .. } => (
                SharedString::from(entry.project.name.clone()),
                kind_icon(entry.project.kind, t),
                GroupKey::Project(entry.key.clone()),
            ),
            Row::Package { package, .. } => {
                let name = entry.packages[package].name.clone();
                (
                    SharedString::from(name.clone()),
                    kind_icon(entry.project.kind, t),
                    GroupKey::Package(entry.key.clone(), name),
                )
            }
            Row::Module { package, module, .. } => {
                let package = &entry.packages[package];
                let name = package.modules[module].name.clone();
                (
                    SharedString::from(name.clone()),
                    file_icon(std::path::Path::new(&name), t.text_muted, t),
                    GroupKey::Module(entry.key.clone(), package.name.clone(), name),
                )
            }
            Row::Case { .. } => unreachable!(),
        };
        // The runner's name where the group is the whole project (a CTest
        // build, a custom command), as in "ctest · 91 · 3 skipped".
        let label = (matches!(row, Row::Project { .. })
            || (matches!(row, Row::Package { .. }) && entry.packages.len() == 1 && !self.group_projects))
            .then_some(entry.project.label);
        let meta = SharedString::from(group_meta(label, &summary));
        let chevron_angle = if expanded { 0. } else { -std::f32::consts::FRAC_PI_2 };
        let run_row = row.clone();
        let action = hovered.then(|| {
            row_button(("tests-run-group", ix), IconName::Play, "Run these tests", t).on_click(cx.listener(
                move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.run_row(&run_row, cx);
                },
            ))
        });
        let log_project = project;
        h_flex()
            .id(("tests-group", ix))
            .h(px(ROW_HEIGHT))
            .pl(px(10. + INDENT * f32::from(depth)))
            .pr(px(10.))
            .gap(px(7.))
            .rounded(px(7.))
            .cursor_pointer()
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(12.))
                    .text_color(t.text_muted)
                    .rotate(radians(chevron_angle)),
            )
            .child(icon.size(px(14.)).flex_none())
            .child(status_icon(("tests-group-state", ix), summary.state, 14., t, cx))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(name),
            )
            .child(div().flex_1())
            .map(|this| match action {
                Some(action) => this.child(action),
                None => this.child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(if summary.running > 0 { t.accent } else { t.text_muted })
                        .child(meta),
                ),
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() >= 2 && matches!(row, Row::Project { .. } | Row::Package { .. }) {
                    this.select_log(log_project, window, cx);
                } else {
                    this.toggle(key.clone(), cx);
                }
            }))
    }

    fn render_unlisted(&self, ix: usize, project: usize, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let store = self.store.read(cx);
        let entry = &store.projects[project];
        let (meta, color, state, tip): (SharedString, Hsla, State, Option<SharedString>) = match &entry.discovery {
            Discovering::Running => ("discovering…".into(), t.text_muted, State::Running, None),
            Discovering::Failed(message) => (
                format!("{} · couldn't list tests", entry.project.label).into(),
                t.danger,
                State::Failed,
                Some(message.clone()),
            ),
            Discovering::Ready if entry.project.kind == Kind::Custom => {
                ("custom · run to see tests".into(), t.text_muted, State::NotRun, None)
            }
            Discovering::Ready => (format!("{} · no tests", entry.project.label).into(), t.text_muted, State::Skipped, None),
        };
        h_flex()
            .id(("tests-unlisted", ix))
            .h(px(ROW_HEIGHT))
            .px(px(10.))
            .gap(px(7.))
            .rounded(px(7.))
            .cursor_pointer()
            .child(div().flex_none().w(px(12.)))
            .child(kind_icon(entry.project.kind, t).size(px(14.)).flex_none())
            .child(status_icon(("tests-unlisted-state", ix), state, 14., t, cx))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(SharedString::from(entry.project.name.clone())),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(color).child(meta))
            .when_some(tip, |this, tip| {
                this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.select_log(project, window, cx)))
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let filtering = !self.filter.read(cx).value().is_empty() || self.status != StatusFilter::All || self.hide_passed;
        let (title, detail): (&'static str, &'static str) = if store.is_detecting() {
            ("Looking for tests…", "Checking the folder for test projects.")
        } else if filtering {
            ("No matching tests", "Change the filter or the status to see more.")
        } else {
            (
                "No tests found",
                "dove runs cargo, go test, CTest, pytest, vitest, jest, node --test and dotnet test projects.",
            )
        };
        let offer = !store.is_detecting() && !filtering;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(16.))
            .child(Icon::new(IconName::FlaskConical).size(px(22.)).text_color(t.text_muted))
            .child(div().text_size(t.row_size).text_color(t.text_secondary).child(title))
            .child(
                div()
                    .max_w(px(300.))
                    .text_center()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(detail),
            )
            .when(offer, |this| {
                this.child(
                    div()
                        .id("tests-add-command")
                        .mt(px(4.))
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.border_strong)
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .cursor_pointer()
                        .hover(|style| style.bg(t.hover_bg).text_color(t.text))
                        .child("Add a test command")
                        .on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx))),
                )
            })
    }
}

/// "30 · 1 failed", "12", "ctest · 91 · 3 skipped", "4/30" while running.
fn group_meta(label: Option<&str>, summary: &Summary) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some(label) = label {
        parts.push(label.to_owned());
    }
    if summary.running > 0 {
        parts.push(format!("{}/{}", summary.total - summary.running, summary.total));
    } else {
        parts.push(summary.total.to_string());
    }
    if summary.failed > 0 {
        parts.push(format!("{} failed", summary.failed));
    }
    if summary.skipped > 0 {
        parts.push(format!("{} skipped", summary.skipped));
    }
    parts.join(" · ")
}

/// A small icon button on a hovered row.
fn row_button(id: impl Into<ElementId>, icon: IconName, tip: &'static str, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|style| style.bg(t.raised_bg))
        .child(Icon::new(icon).size(px(12.)).text_color(t.text_secondary))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
}

impl EventEmitter<PanelEvent> for TestsPanel {}

impl Focusable for TestsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TestsPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for TestsPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Tests".into())
    }

    /// The flask on its tile and "Tests". Colour and weight come from the tab.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex().gap(px(8.)).child(tile(IconName::FlaskConical, t.accent)).child("Tests")
    }

    /// Runs, grouping, refreshing and the custom test command.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let store = self.store.read(cx);
        let running = store.is_running() || store.is_pending();
        let failed = store.counts().failed > 0;
        let has_projects = !store.projects.is_empty();
        let root = self.deps.project.read(cx).root().to_path_buf();
        let has_custom = store::custom_config(&root).is_some();
        let weak = cx.weak_entity();
        let item = |label: &'static str, icon: IconName, enabled: bool, action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .disabled(!enabled)
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| action(this, window, cx));
                })
        };
        let check = |label: &'static str, checked: bool, action: fn(&mut Self, &mut Context<Self>)| {
            let weak = weak.clone();
            PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| action(this, cx));
            })
        };
        let menu = menu
            .item(item("Run all", IconName::Play, has_projects && !running, |this, _, cx| {
                this.run(Request::All, cx)
            }))
        .item(item("Rerun failed", IconName::RotateCcw, failed && !running, |this, _, cx| {
            this.run(Request::Failed, cx)
        }))
        .item(item("Stop", IconName::Square, running, |this, _, cx| {
            this.store.update(cx, |store, cx| store.stop(cx))
        }))
        .separator()
        .item(check("Group by project", self.group_projects, |this, cx| {
            this.group_projects = !this.group_projects;
            this.rebuild(cx);
        }))
        .item(check("Group by file", self.group_modules, |this, cx| {
            this.group_modules = !this.group_modules;
            this.rebuild(cx);
        }))
        .separator()
        .item(item("Refresh tests", IconName::RefreshCw, !running, |this, _, cx| {
            this.store.update(cx, |store, cx| store.refresh(cx))
        }))
        .item(item(
            if has_custom { "Edit test command…" } else { "Add a test command…" },
            IconName::SquareTerminal,
            true,
            |this, window, cx| this.open_form(window, cx),
        ));
        if has_custom {
            menu.item(item("Remove test command", IconName::Trash, true, |this, _, cx| {
                this.store.update(cx, |store, cx| store.set_custom(None, cx))
            }))
        } else {
            menu
        }
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for TestsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.rows.len();
        let has_projects = !self.store.read(cx).projects.is_empty();
        v_flex()
            .id("dove-tests")
            .track_focus(&self.focus_handle)
            .size_full()
            .p(px(8.))
            .gap(px(1.))
            .when(has_projects || self.form.is_some(), |this| {
                this.child(self.render_summary(cx))
                    .child(self.render_actions(window, cx))
                    .child(self.render_filter(window, cx))
                    .child(div().flex_none().h(px(6.)))
            })
            .map(|this| {
                if let Some(form) = &self.form {
                    this.child(div().flex_1().min_h_0().child(form.clone()))
                } else if count == 0 {
                    this.child(div().flex_1().min_h_0().child(self.render_empty(cx)))
                } else {
                    this.child(
                        uniform_list(
                            "tests-rows",
                            count,
                            cx.processor(|this, range: Range<usize>, window, cx| {
                                range.map(|ix| this.render_row(ix, window, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .track_scroll(&self.scroll),
                    )
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test`; these are plain tests.
    use core::prelude::v1::test;

    #[test]
    fn group_meta_reads_like_the_design() {
        let mut summary = Summary::default();
        for state in [State::Passed; 29].into_iter().chain([State::Failed]) {
            summary.add(state);
        }
        assert_eq!(group_meta(None, &summary), "30 · 1 failed");
        let mut summary = Summary::default();
        for state in [State::Passed; 88].into_iter().chain([State::Skipped; 3]) {
            summary.add(state);
        }
        assert_eq!(group_meta(Some("ctest"), &summary), "ctest · 91 · 3 skipped");
        let mut summary = Summary::default();
        for state in [State::Passed, State::Running, State::Queued] {
            summary.add(state);
        }
        assert_eq!(group_meta(None, &summary), "1/3");
    }
}
