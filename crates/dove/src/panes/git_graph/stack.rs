//! The stack pane: the checked-out branch's stack, top first, each branch
//! with its pull request and review state; a warning when the trunk moved
//! since the stack was based, Restack (rebase every branch onto the trunk)
//! and Submit (push every branch and open a pull request per branch, each
//! into the one below).

use dove_git::stack::{PrState, Stack, StackBranch, submit_plan};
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

use super::{GitGraph, header_tile};
use crate::{
    panes::{HOVER_EASE, PaneDeps, ease, ease_id},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.git.stack";

/// Height of a branch row, and the rail's column.
const ROW_HEIGHT: f32 = 40.;
const RAIL_WIDTH: f32 = 28.;

pub struct StackPanel {
    deps: PaneDeps,
    graph: Entity<GitGraph>,
    focus_handle: FocusHandle,
    hovered: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl StackPanel {
    pub fn new(deps: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let graph = GitGraph::for_project(&deps.project, cx);
        let subscriptions = vec![cx.observe(&graph, |_, _, cx| cx.notify())];
        Self {
            deps,
            graph,
            focus_handle: cx.focus_handle(),
            hovered: None,
            _subscriptions: subscriptions,
        }
    }

    fn render_branch(
        &self,
        stack: &Stack,
        index: usize,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let branch = &stack.branches[index];
        let current = index == stack.current;
        let last = position + 1 == stack.branches.len();
        let graph = self.graph.read(cx);
        let pr = graph.pull_requests().get(&branch.name).cloned();
        let gh = graph.gh;
        let hover = ease(
            ease_id("git-stack-hovered", position as u64),
            if !current && self.hovered == Some(position) { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );
        let (label, color) = status(branch, pr.as_ref().map(|pr| pr.state), gh, &t);
        let tooltip: SharedString = branch_summary(branch).into();
        let name = branch.name.clone();
        let url = pr.as_ref().map(|pr| pr.url.clone()).filter(|url| !url.is_empty());

        h_flex()
            .id(("git-stack-branch", position))
            .h(px(ROW_HEIGHT))
            .w_full()
            .gap(px(10.))
            .pr(px(12.))
            .rounded(px(9.))
            .map(|this| {
                if current {
                    this.bg(t.accent.opacity(0.12))
                } else {
                    this.when(hover > 0.01, |this| this.bg(t.hover_bg.opacity(hover)))
                        .cursor_pointer()
                }
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(position)
                } else if this.hovered == Some(position) {
                    None
                } else {
                    this.hovered
                };
                if next != this.hovered {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .when(!current, |this| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                    let name = name.clone();
                    this.graph.update(cx, |graph, cx| graph.checkout(name, window, cx));
                }))
            })
            .child(
                // The rail: down through every branch, into the bottom one's dot.
                div()
                    .relative()
                    .flex_none()
                    .w(px(RAIL_WIDTH))
                    .h(px(ROW_HEIGHT))
                    .child(
                        div()
                            .absolute()
                            .left(px(13.))
                            .top_0()
                            .w(px(2.))
                            .h(px(if last { ROW_HEIGHT / 2. } else { ROW_HEIGHT }))
                            .bg(t.accent.opacity(0.533)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(8.))
                            .top(px(14.))
                            .size(px(12.))
                            .rounded(px(6.))
                            .border_2()
                            .border_color(t.accent)
                            .bg(if current { t.accent } else { t.panel_bg }),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .font_weight(if current { FontWeight::BOLD } else { FontWeight::NORMAL })
                    .text_color(t.text)
                    .child(branch.name.clone()),
            )
            .when_some(pr.as_ref(), |this, pr| {
                this.child(
                    h_flex()
                        .id(("git-stack-pr", position))
                        .flex_none()
                        .gap(px(4.))
                        .when_some(url, |this, url| {
                            this.cursor_pointer().on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cx.open_url(&url);
                            })
                        })
                        .child(Icon::new(IconName::GitPullRequest).size(px(12.)).text_color(t.text_secondary))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child(format!("#{}", pr.number)),
                        ),
                )
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(5.))
                    .px(px(8.))
                    .py(px(1.))
                    .rounded(px(20.))
                    .bg(color.opacity(0.133))
                    .child(div().size(px(6.)).rounded(px(3.)).bg(color))
                    .child(div().text_size(px(11.5)).text_color(color).child(label)),
            )
    }

    /// A notice row on the amber tint: the trunk moved, or a rebase stopped.
    fn render_warning(&self, text: SharedString, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(9.))
            .bg(t.warning.opacity(0.10))
            .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.warning))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text).child(text))
    }

    fn render_stack(&self, stack: &Stack, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let graph = self.graph.read(cx);
        let busy = graph.busy().cloned();
        let rebasing = graph.rebasing;
        let gh = graph.gh;
        let prs = graph.pull_requests().clone();
        let plan = submit_plan(stack, &prs);
        let new_prs = plan.iter().filter(|step| step.create).count();
        let pushes = plan.iter().filter(|step| step.push).count();
        let retargets = plan.iter().filter(|step| step.retarget.is_some()).count();
        let trunk = stack.trunk.clone();
        let behind = stack.trunk_ahead;

        let can_restack = busy.is_none() && !rebasing && behind > 0;
        let can_submit = busy.is_none() && !rebasing && gh == Some(true) && stack.remote.is_some() && (new_prs > 0 || pushes > 0 || retargets > 0);
        let submit_note: SharedString = match (new_prs, pushes, retargets) {
            (0, 0, 0) => "up to date".into(),
            (0, 0, n) => format!("{n} to retarget").into(),
            (0, n, _) => format!("{n} to push").into(),
            (1, ..) => "1 new PR".into(),
            (n, ..) => format!("{n} new PRs").into(),
        };
        let submit_tip: SharedString = match (gh, stack.remote.is_some()) {
            (_, false) => "This repository has no remote to push to".into(),
            (Some(false), _) => "Install the GitHub CLI (gh) and sign in with `gh auth login` to open pull requests".into(),
            (None, _) => "Checking the GitHub CLI…".into(),
            _ => "Push every branch and open a pull request for each, into the branch below it".into(),
        };
        let restack_tip: SharedString = if behind == 0 {
            format!("The stack is based on the tip of {}", stack.onto).into()
        } else {
            format!("Rebase every branch of the stack onto {}", stack.onto).into()
        };

        let rows: Vec<AnyElement> = (0..stack.branches.len())
            .rev()
            .enumerate()
            .map(|(position, index)| self.render_branch(stack, index, position, window, cx).into_any_element())
            .collect();
        let restack_graph = self.graph.clone();
        let submit_graph = self.graph.clone();

        v_flex()
            .size_full()
            .px(px(10.))
            .py(px(6.))
            .children(rows)
            .when(rebasing, |this| this.child(self.rebase_warning(busy.is_none(), cx)))
            .when(!rebasing && behind > 0, |this| {
                this.child(self.render_warning(
                    format!(
                        "{trunk} moved {behind} commit{} since the stack was based.",
                        if behind == 1 { "" } else { "s" }
                    )
                    .into(),
                    cx,
                ))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .pt(px(8.))
                    .child(
                        h_flex()
                            .id("git-stack-restack")
                            .gap(px(6.))
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(8.))
                            .bg(t.panel_bg)
                            .border_1()
                            .border_color(t.border_strong)
                            .when(!can_restack, |this| this.opacity(0.5))
                            .when(can_restack, |this| this.cursor_pointer().hover(|style| style.bg(t.hover_bg)))
                            .tooltip(move |window, cx| Tooltip::new(restack_tip.clone()).build(window, cx))
                            .child(Icon::new(IconName::RefreshCcw).size(px(13.)).text_color(t.text))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(t.text)
                                    .child(format!("Restack on {trunk}")),
                            )
                            .on_click(move |_, window, cx| {
                                if can_restack {
                                    restack_graph.update(cx, |graph, cx| graph.restack(window, cx));
                                }
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id("git-stack-submit")
                            .gap(px(6.))
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(8.))
                            .bg(t.primary)
                            .when(!can_submit, |this| this.opacity(0.5))
                            .when(can_submit, |this| {
                                this.cursor_pointer().hover(|style| style.bg(t.primary.opacity(0.88)))
                            })
                            .tooltip(move |window, cx| Tooltip::new(submit_tip.clone()).build(window, cx))
                            .child(Icon::new(IconName::GitPullRequestArrow).size(px(13.)).text_color(t.on_primary))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.on_primary)
                                    .child(if busy.as_deref() == Some("Submit stack") { "Submitting…" } else { "Submit stack" }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(t.on_primary.opacity(0.733))
                                    .child(submit_note),
                            )
                            .on_click(move |_, window, cx| {
                                if can_submit {
                                    submit_graph.update(cx, |graph, cx| graph.submit(window, cx));
                                }
                            }),
                    ),
            )
            .into_any_element()
    }

    /// A rebase stopped on a conflict, with Continue and Abort. It shows
    /// with or without a stack: while git rebases, HEAD is detached.
    fn rebase_warning(&self, idle: bool, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let continue_graph = self.graph.clone();
        let abort_graph = self.graph.clone();
        self.render_warning("A rebase stopped on a conflict. Resolve it, then continue.".into(), cx)
            .child(small_button("git-rebase-continue", "Continue", idle, &t).on_click(move |_, window, cx| {
                continue_graph.update(cx, |graph, cx| graph.continue_rebase(window, cx))
            }))
            .child(small_button("git-rebase-abort", "Abort", idle, &t).on_click(move |_, window, cx| {
                abort_graph.update(cx, |graph, cx| graph.abort_rebase(window, cx))
            }))
    }
}

/// A branch's pill: its pull request's state, else whether it is pushed.
fn status(branch: &StackBranch, pr: Option<PrState>, gh: Option<bool>, t: &Tokens) -> (SharedString, Hsla) {
    if let Some(state) = pr {
        let color = match state {
            PrState::Approved => t.git_added,
            PrState::ChecksRunning => t.warning,
            PrState::ChecksFailed | PrState::ChangesRequested => t.danger,
            PrState::Merged => t.link,
            PrState::InReview => t.text_secondary,
            PrState::Draft | PrState::Closed => t.text_muted,
        };
        return (SharedString::new_static(state.label()), color);
    }
    match (gh, &branch.upstream) {
        // Without gh there is no telling about pull requests: say what git knows.
        (Some(false), None) => ("not pushed".into(), t.text_muted),
        (Some(false), Some(_)) if branch.ahead > 0 || branch.behind > 0 => ("needs push".into(), t.warning),
        (Some(false), Some(_)) => ("pushed".into(), t.text_secondary),
        _ => ("not submitted".into(), t.text_muted),
    }
}

/// "2 commits on feat/142 · pushed to origin/feat/143 (1 ahead)".
fn branch_summary(branch: &StackBranch) -> String {
    let commits = format!(
        "{} commit{} on {}",
        branch.commits,
        if branch.commits == 1 { "" } else { "s" },
        branch.parent
    );
    let remote = match &branch.upstream {
        None => "not pushed".to_string(),
        Some(upstream) => match (branch.ahead, branch.behind) {
            (0, 0) => format!("in sync with {upstream}"),
            (ahead, 0) => format!("{ahead} ahead of {upstream}"),
            (0, behind) => format!("{behind} behind {upstream}"),
            (ahead, behind) => format!("{ahead} ahead, {behind} behind {upstream} (rewritten)"),
        },
    };
    format!("{commits} · {remote}")
}

/// A compact outlined button for the warning row.
fn small_button(id: &'static str, label: &'static str, enabled: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(3.))
        .rounded(px(7.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(12.))
        .text_color(t.text)
        .when(!enabled, |this| this.opacity(0.5))
        .when(enabled, |this| this.cursor_pointer().hover(|style| style.bg(t.hover_bg)))
        .child(label)
}

impl EventEmitter<PanelEvent> for StackPanel {}

impl Focusable for StackPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for StackPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for StackPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Stack".into())
    }

    /// The tile, "Stack" and "N branches on main".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let graph = self.graph.read(cx);
        let summary: SharedString = match graph.stack() {
            Some(stack) => format!(
                "{} branch{} on {}",
                stack.branches.len(),
                if stack.branches.len() == 1 { "" } else { "es" },
                stack.trunk
            )
            .into(),
            None => "no stack".into(),
        };
        h_flex()
            .gap(px(8.))
            .child(header_tile(IconName::Layers, &t))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child("Stack"),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(t.text_muted)
                    .child(summary),
            )
    }

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let graph = self.graph.read(cx);
        let has_stack = graph.stack().is_some();
        let behind = graph.stack().map_or(0, |stack| stack.trunk_ahead);
        let rebasing = graph.rebasing;
        let (restack, submit, fetch, refresh, abort) = (
            self.graph.clone(),
            self.graph.clone(),
            self.graph.clone(),
            self.graph.clone(),
            self.graph.clone(),
        );
        menu.item(
            PopupMenuItem::new("Restack on the trunk")
                .icon(IconName::RefreshCcw)
                .disabled(!has_stack || behind == 0 || rebasing)
                .on_click(move |_, window, cx| restack.update(cx, |graph, cx| graph.restack(window, cx))),
        )
        .item(
            PopupMenuItem::new("Submit stack")
                .icon(IconName::GitPullRequestArrow)
                .disabled(!has_stack || rebasing)
                .on_click(move |_, window, cx| submit.update(cx, |graph, cx| graph.submit(window, cx))),
        )
        .separator()
        .item(PopupMenuItem::new("Fetch all remotes").icon(IconName::Download).on_click(move |_, window, cx| {
            fetch.update(cx, |graph, cx| graph.fetch(window, cx))
        }))
        .item(
            PopupMenuItem::new("Refresh pull requests")
                .icon(IconName::RefreshCw)
                .disabled(!has_stack)
                .on_click(move |_, _, cx| refresh.update(cx, |graph, cx| graph.refresh_prs(cx))),
        )
        .when(rebasing, |menu| {
            menu.separator().item(
                PopupMenuItem::new("Abort rebase")
                    .icon(IconName::X)
                    .on_click(move |_, window, cx| abort.update(cx, |graph, cx| graph.abort_rebase(window, cx))),
            )
        })
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for StackPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let graph = self.graph.read(cx);
        let stack = graph.stack().cloned();
        let rebasing = graph.rebasing;
        let idle = graph.busy().is_none();
        let project = self.deps.project.read(cx);
        let reading = project.git().is_none() && project.git_error().is_none() && project.git_root().is_some();
        let branch = project
            .git()
            .map(|git| (git.branch.name.clone(), git.branch.detached));
        let trunk = graph.trunk_name();
        let body = match stack {
            Some(stack) => self.render_stack(&stack, window, cx),
            None => {
                let message: SharedString = match branch {
                    None if reading => "Reading git status…".into(),
                    None => "This folder is not a git repository.".into(),
                    Some((_, true)) => "HEAD is detached: check out a branch to see its stack.".into(),
                    Some((name, false)) if *name == *trunk => {
                        format!("You're on {trunk}. Branch off it, and branch off that branch, to start a stack.").into()
                    }
                    Some((name, false)) => format!("{name} has no commits of its own on {trunk} yet.").into(),
                };
                v_flex()
                    .size_full()
                    .px(px(10.))
                    .py(px(6.))
                    .gap(px(8.))
                    .when(rebasing, |this| this.child(self.rebase_warning(idle, cx)))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .px(px(4.))
                            .py(px(10.))
                            .child(Icon::new(IconName::Layers).size(px(14.)).text_color(t.text_muted))
                            .child(div().text_size(px(12.5)).text_color(t.text_muted).child(message)),
                    )
                    .into_any_element()
            }
        };
        div()
            .id("git-stack")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .child(body)
    }
}

/// The top strip's stack chip: the checked-out branch and its place in the
/// stack ("feat/144-bench 3 of 3"), when the project has one.
pub fn stack_chip(project: &Entity<crate::project::Project>, cx: &App) -> Option<AnyElement> {
    let graph = GitGraph::existing(project, cx)?;
    let stack = graph.read(cx).stack()?.clone();
    let t = tokens(cx);
    let branch = stack.current_branch().name.clone();
    let place = format!("{} of {}", stack.current + 1, stack.branches.len());
    Some(
        h_flex()
            .flex_none()
            .gap(px(6.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(9.))
            .bg(t.raised_bg)
            .child(Icon::new(IconName::Layers).size(px(13.)).text_color(t.text_secondary))
            .child(
                div()
                    .max_w(px(220.))
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(t.text_secondary)
                    .child(branch),
            )
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(place))
            .into_any_element(),
    )
}
