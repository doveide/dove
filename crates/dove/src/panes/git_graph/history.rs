//! The history pane: the commit graph in coloured lanes, with branch, remote
//! and tag pills, the uncommitted changes on top, a scope switch (every
//! branch, this stack, the trunk) and a search. Rows are virtualized, so a
//! long history costs only what is on screen; clicking a row shows the
//! commit (or the working tree) in the changes pane.

use std::{ops::Range, rc::Rc, sync::Arc};

use dove_git::{
    graph::{GraphRow, Span},
    log::{RefKind, RefLabel},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{GitGraph, History, NextMatch, PinKind, Scope, SelectNext, SelectPrevious, Selection, age, header_tile, lane_color};
use crate::{
    panes::{HOVER_EASE, PaneDeps, SELECT_EASE, Tool, Tools, ease, ease_id, mix},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.git.history";
/// Key context of the history pane.
pub const CONTEXT: &str = "DoveGitHistory";

/// Height of a row.
const ROW_HEIGHT: f32 = 30.;
/// Centre of lane 0, and the distance between lanes.
const LANE_X: f32 = 11.;
const LANE_STEP: f32 = 18.;
/// The lane column is at least this wide (three lanes), and at most this
/// many lanes are drawn.
const MIN_LANES_WIDTH: f32 = 70.;
const MAX_LANES: usize = 14;
/// Radius of the bend where a lane turns into another.
const BEND: f32 = 8.;
/// Opacity of lane lines (dots are solid).
const LINE_OPACITY: f32 = 0.667;

pub struct HistoryPanel {
    deps: PaneDeps,
    graph: Entity<GitGraph>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    search: Entity<InputState>,
    searching: bool,
    /// Rows matching the search, for the history and query they were found in.
    matches: Rc<Vec<usize>>,
    matched: Option<(usize, String)>,
    hovered: Option<usize>,
    hovered_scope: Option<Scope>,
    tools: Tools,
    _subscriptions: Vec<Subscription>,
}

impl HistoryPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let graph = GitGraph::for_project(&deps.project, cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search commits, authors, ids…"));
        let subscriptions = vec![
            cx.observe(&graph, |_, _, cx| cx.notify()),
            cx.observe(&deps.project, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.jump_to_match(false, cx);
                    cx.notify();
                }
            }),
        ];
        let weak = cx.weak_entity();
        let refresh = graph.clone();
        let tools: Tools = Rc::new([
            Tool {
                id: "git-history-search",
                icon: IconName::Search,
                label: "Search history",
                run: Box::new(move |window, cx| {
                    let _ = weak.update(cx, |this, cx| this.toggle_search(window, cx));
                }),
            },
            Tool {
                id: "git-history-refresh",
                icon: IconName::RefreshCw,
                label: "Refresh",
                run: Box::new(move |_, cx| {
                    refresh.update(cx, |graph, cx| {
                        graph.reload(cx);
                        graph.refresh_prs(cx);
                    })
                }),
            },
        ]);
        Self {
            deps,
            graph,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            search,
            searching: false,
            matches: Rc::default(),
            matched: None,
            hovered: None,
            hovered_scope: None,
            tools,
            _subscriptions: subscriptions,
        }
    }

    /// Search and Refresh, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = !self.searching;
        if self.searching {
            self.search.update(cx, |search, cx| search.focus(window, cx));
        } else {
            self.search.update(cx, |search, cx| search.set_value("", window, cx));
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    /// The rows matching the search (cached per history and query).
    fn matches(&mut self, history: &Arc<History>, cx: &App) -> Rc<Vec<usize>> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let key = (Arc::as_ptr(history) as usize, query.clone());
        if self.matched.as_ref() != Some(&key) {
            let rows = if query.is_empty() {
                Vec::new()
            } else {
                history
                    .log
                    .commits
                    .iter()
                    .enumerate()
                    .filter(|(_, commit)| {
                        commit.summary.to_lowercase().contains(&query)
                            || commit.author.to_lowercase().contains(&query)
                            || commit.id.starts_with(&query)
                    })
                    .map(|(ix, _)| ix + usize::from(history.worktree))
                    .collect()
            };
            self.matches = Rc::new(rows);
            self.matched = Some(key);
        }
        self.matches.clone()
    }

    /// Select the next match after the selection (or the first one).
    fn jump_to_match(&mut self, after_selection: bool, cx: &mut Context<Self>) {
        let Some(history) = self.graph.read(cx).history().cloned() else {
            return;
        };
        let matches = self.matches(&history, cx);
        if matches.is_empty() {
            return;
        }
        let current = self.selected_row(&history, cx);
        let next = match (after_selection, current) {
            (true, Some(current)) => matches.iter().copied().find(|&row| row > current).unwrap_or(matches[0]),
            _ => matches[0],
        };
        self.select_row(next, &history, cx);
    }

    fn selected_row(&self, history: &History, cx: &App) -> Option<usize> {
        match &self.graph.read(cx).selection {
            Selection::Worktree => history.worktree.then_some(0),
            Selection::Commit(id) => history.row_of(id),
        }
    }

    fn select_row(&mut self, row: usize, history: &History, cx: &mut Context<Self>) {
        let selection = match history.commit(row) {
            Some(commit) => Selection::Commit(commit.id.clone().into()),
            None if history.worktree => Selection::Worktree,
            None => return,
        };
        self.graph.update(cx, |graph, cx| graph.select(selection, cx));
        self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(history) = self.graph.read(cx).history().cloned() else {
            return;
        };
        if history.rows.is_empty() {
            return;
        }
        let next = match self.selected_row(&history, cx) {
            Some(row) => (row as isize + delta).clamp(0, history.rows.len() as isize - 1) as usize,
            None => 0,
        };
        self.select_row(next, &history, cx);
        // Near the end of a long history, read the next page.
        if history.log.truncated && next + 50 >= history.rows.len() {
            self.graph.update(cx, |graph, cx| graph.load_more(cx));
        }
    }

    /// The segmented scope switch: All branches, This stack, the trunk.
    fn render_scopes(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let graph = self.graph.read(cx);
        let current = graph.scope;
        let trunk = graph.trunk_name();
        let has_stack = graph.stack().is_some();
        let segments: [(Scope, SharedString); 3] = [
            (Scope::All, "All branches".into()),
            (Scope::Stack, "This stack".into()),
            (Scope::Trunk, trunk),
        ];
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .children(segments.into_iter().map(|(scope, label)| {
                let active = ease(
                    ease_id("git-scope-active", scope as u64),
                    if scope == current { 1. } else { 0. },
                    SELECT_EASE,
                    window,
                    cx,
                );
                let hovered = self.hovered_scope == Some(scope);
                let ink = mix(if hovered { t.text_secondary } else { t.text_muted }, t.text, active);
                div()
                    .id(("git-scope", scope as usize))
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(ink)
                    .cursor_pointer()
                    .when(active > 0.01, |this| {
                        this.bg(t.panel_bg.opacity(t.panel_bg.a * active)).shadow(vec![BoxShadow {
                            color: hsla(0., 0., 0., 0.08 * active),
                            offset: point(px(0.), px(1.)),
                            blur_radius: px(2.),
                            spread_radius: px(0.),
                            inset: false,
                        }])
                    })
                    .when(scope == Scope::Stack && !has_stack, |this| {
                        this.tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new("HEAD and the trunk: this branch has no stack")
                                .build(window, cx)
                        })
                    })
                    .child(label)
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        let next = if *hovered { Some(scope) } else if this.hovered_scope == Some(scope) { None } else { this.hovered_scope };
                        if next != this.hovered_scope {
                            this.hovered_scope = next;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.graph.update(cx, |graph, cx| graph.set_scope(scope, cx));
                    }))
            }))
    }

    fn render_row(
        &mut self,
        row: usize,
        history: &Arc<History>,
        matches: &[usize],
        lanes_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let graph_row = &history.rows[row];
        let selected = self.selected_row(history, cx) == Some(row);
        let selected_ease = ease(
            ease_id("git-history-selected", row as u64),
            if selected { 1. } else { 0. },
            SELECT_EASE,
            window,
            cx,
        );
        let hover = ease(
            ease_id("git-history-hovered", row as u64),
            if self.hovered == Some(row) { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );
        let searching = !self.search.read(cx).value().trim().is_empty();
        let dimmed = searching && matches.binary_search(&row).is_err();
        let commit = history.commit(row);
        let lanes = render_lanes(graph_row, &history.pins, commit.is_none(), lanes_width, &t);

        let mut el = h_flex()
            .id(("git-history-row", row))
            .h(px(ROW_HEIGHT))
            .w_full()
            .gap(px(8.))
            .pr(px(10.))
            .cursor_pointer()
            .when(hover > 0.01, |this| this.bg(t.hover_bg.opacity(hover)))
            .when(selected_ease > 0.01, |this| {
                this.bg(mix(t.hover_bg.opacity(hover), t.accent.opacity(0.12), selected_ease))
            })
            .when(dimmed, |this| this.opacity(0.4))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(row)
                } else if this.hovered == Some(row) {
                    None
                } else {
                    this.hovered
                };
                if next != this.hovered {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus_handle.focus(window, cx);
                if let Some(history) = this.graph.read(cx).history().cloned() {
                    this.select_row(row, &history, cx);
                }
            }))
            .child(lanes);

        let Some(commit) = commit else {
            // The uncommitted changes.
            let (staged, unstaged) = self
                .deps
                .project
                .read(cx)
                .git()
                .map(|git| {
                    git.files.iter().fold((0, 0), |(staged, unstaged), file| {
                        (
                            staged + file.staged_stat.added + file.staged_stat.deleted,
                            unstaged + file.unstaged_stat.added + file.unstaged_stat.deleted,
                        )
                    })
                })
                .unwrap_or((0, 0));
            let label = match (staged, unstaged) {
                (0, unstaged) => format!("Uncommitted: {} unstaged", super::lines_label(unstaged)),
                (staged, 0) => format!("Uncommitted: {} staged", super::lines_label(staged)),
                (staged, unstaged) => format!("Uncommitted: {} staged, {unstaged} unstaged", super::lines_label(staged)),
            };
            el = el.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child(label),
            );
            return el.into_any_element();
        };

        let is_head = history.log.refs.head.as_deref() == Some(commit.id.as_str());
        let lane_ink = lane_color(graph_row.color, &history.pins, &t);
        let labels = history.log.refs.by_commit.get(&commit.id);
        let detached_head = is_head && history.log.refs.head_branch.is_none();
        let mine = history.log.me.as_deref().is_some_and(|me| me.eq_ignore_ascii_case(&commit.email));
        let author: SharedString = if mine { "you".into() } else { first_name(&commit.author).into() };

        el.when(detached_head, |this| {
            this.child(ref_pill(IconName::GitCommitHorizontal, "HEAD".into(), t.accent, true, &t))
        })
        .children(labels.into_iter().flatten().map(|label| {
            let (icon, color, border) = pill_style(label, history, lane_ink, &t);
            ref_pill(icon, label.name.clone().into(), color, border, &t)
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .font_weight(if is_head { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(t.text)
                .child(commit.summary.clone()),
        )
        .child(
            div()
                .flex_none()
                .max_w(px(120.))
                .truncate()
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .child(author),
        )
        .child(
            div()
                .flex_none()
                .w(px(34.))
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(age(commit.time)),
        )
        .child(
            div()
                .flex_none()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(SharedString::from(commit.short_id().to_string())),
        )
        .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let graph = self.graph.read(cx);
        let message = |text: SharedString| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .p(px(16.))
                .text_size(t.row_size)
                .text_color(t.text_muted)
                .child(Icon::new(IconName::GitBranch).large().text_color(t.text_muted))
                .child(text)
                .into_any_element()
        };
        if self.deps.project.read(cx).git_root().is_none() {
            return message("This folder is not a git repository.".into());
        }
        let Some(history) = graph.history().cloned() else {
            return match graph.history_error() {
                Some(error) => message(error.clone()),
                None => message("Reading the history…".into()),
            };
        };
        if history.rows.is_empty() {
            return message("No commits yet.".into());
        }
        let matches = self.matches(&history, cx);
        let lanes_width = px((history.lanes.min(MAX_LANES) as f32 * LANE_STEP + 16.).max(MIN_LANES_WIDTH));
        let count = history.rows.len();
        let truncated = history.log.truncated;
        let _ = window;
        uniform_list(
            "git-history-rows",
            count,
            cx.processor(move |this, range: Range<usize>, window, cx| {
                if truncated && range.end + 50 >= count {
                    // Scrolled near the end of what was read: read on.
                    let graph = this.graph.clone();
                    window.defer(cx, move |_, cx| graph.update(cx, |graph, cx| graph.load_more(cx)));
                }
                range
                    .map(|row| this.render_row(row, &history, &matches, lanes_width, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

/// A row's lanes: the segments through it and the commit's dot (hollow for
/// the uncommitted changes).
fn render_lanes(row: &GraphRow, pins: &[PinKind], hollow: bool, width: Pixels, t: &Tokens) -> impl IntoElement {
    let segments: Vec<(Span, usize, usize, Hsla)> = row
        .segments
        .iter()
        .filter(|segment| segment.from < MAX_LANES && segment.to < MAX_LANES)
        .map(|segment| {
            (
                segment.span,
                segment.from,
                segment.to,
                lane_color(segment.color, pins, t).opacity(LINE_OPACITY),
            )
        })
        .collect();
    let lane = row.lane.min(MAX_LANES - 1);
    let dot = lane_color(row.color, pins, t);
    let fill = if hollow { t.panel_bg } else { dot };
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let x = |lane: usize| bounds.origin.x + px(LANE_X + LANE_STEP * lane as f32);
            let top = bounds.origin.y;
            let mid = top + px(ROW_HEIGHT / 2.);
            let bottom = top + px(ROW_HEIGHT);
            let bend = px(BEND);
            for (span, from, to, color) in &segments {
                let (xf, xt) = (x(*from), x(*to));
                let mut path = PathBuilder::stroke(px(2.));
                match span {
                    Span::Full => {
                        path.move_to(point(xf, top));
                        path.line_to(point(xf, bottom));
                    }
                    Span::Top if from == to => {
                        path.move_to(point(xf, top));
                        path.line_to(point(xf, mid));
                    }
                    Span::Top => {
                        let dir = if xt > xf { 1. } else { -1. };
                        path.move_to(point(xf, top));
                        path.line_to(point(xf, mid - bend));
                        path.curve_to(point(xf + bend * dir, mid), point(xf, mid));
                        path.line_to(point(xt, mid));
                    }
                    Span::Bottom if from == to => {
                        path.move_to(point(xf, mid));
                        path.line_to(point(xf, bottom));
                    }
                    Span::Bottom => {
                        let dir = if xt > xf { 1. } else { -1. };
                        path.move_to(point(xf, mid));
                        path.line_to(point(xt - bend * dir, mid));
                        path.curve_to(point(xt, mid + bend), point(xt, mid));
                        path.line_to(point(xt, bottom));
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, *color);
                }
            }
            let center = point(x(lane), mid);
            window.paint_quad(quad(
                Bounds::new(point(center.x - px(6.), center.y - px(6.)), size(px(12.), px(12.))),
                px(6.),
                fill,
                px(2.),
                dot,
                BorderStyle::Solid,
            ));
        },
    )
    .flex_none()
    .w(width)
    .h(px(ROW_HEIGHT))
}

/// A branch or tag pill: icon and mono name on a tint of `color`.
fn ref_pill(icon: IconName, name: SharedString, color: Hsla, border: bool, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(4.))
        .px(px(7.))
        .py(px(1.))
        .rounded(px(6.))
        .bg(color.opacity(if border { 0.10 } else { 0.133 }))
        .when(border, |this| this.border_1().border_color(color.opacity(0.333)))
        .child(Icon::new(icon).size(px(11.)).text_color(color))
        .child(
            div()
                .max_w(px(180.))
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(color)
                .child(name),
        )
}

/// A ref's icon, colour and whether its pill has a border: the stack's
/// branches in the accent with the stack glyph, other branches in their
/// lane's colour, remote branches muted, tags in amber.
fn pill_style(label: &RefLabel, history: &History, lane: Hsla, t: &Tokens) -> (IconName, Hsla, bool) {
    match label.kind {
        RefKind::Branch if history.stack_branches.contains(&label.name) => (IconName::Layers, t.accent, true),
        RefKind::Branch => (IconName::GitBranch, lane, true),
        RefKind::Remote => (IconName::GitBranch, t.text_muted, true),
        RefKind::Tag => (IconName::Tag, t.warning, false),
    }
}

/// "Ana" from "Ana Lopez".
fn first_name(name: &str) -> String {
    name.split_whitespace().next().unwrap_or(name).to_string()
}

impl EventEmitter<PanelEvent> for HistoryPanel {}

impl Focusable for HistoryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for HistoryPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for HistoryPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("History".into())
    }

    /// The tile, "History" and the scope switch.
    fn title(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex()
            .gap(px(8.))
            .child(header_tile(IconName::GitBranch, &t))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child("History"),
            )
            .child(self.render_scopes(window, cx))
    }

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let graph = self.graph.read(cx);
        let truncated = graph.history().is_some_and(|history| history.log.truncated);
        let selected = match &graph.selection {
            Selection::Commit(id) => Some(id.clone()),
            Selection::Worktree => None,
        };
        let fetch = self.graph.clone();
        let more = self.graph.clone();
        menu.item(PopupMenuItem::new("Fetch all remotes").icon(IconName::Download).on_click(move |_, window, cx| {
            fetch.update(cx, |graph, cx| graph.fetch(window, cx))
        }))
        .item(
            PopupMenuItem::new("Load more history")
                .icon(IconName::ArrowDownToLine)
                .disabled(!truncated)
                .on_click(move |_, _, cx| more.update(cx, |graph, cx| graph.load_more(cx))),
        )
        .when_some(selected, |menu, id| {
            menu.item(PopupMenuItem::new("Copy commit id").icon(IconName::Copy).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()))
            }))
        })
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for HistoryPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let query_empty = self.search.read(cx).value().is_empty();
        let show_search = self.searching || !query_empty;
        let body = self.render_body(window, cx);
        v_flex()
            .id("git-history")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &NextMatch, _, cx| this.jump_to_match(true, cx)))
            .size_full()
            .p(px(6.))
            .when(show_search, |this| {
                this.child(
                    div().flex_none().pb(px(4.)).child(
                        h_flex()
                            .h(px(32.))
                            .px(px(8.))
                            .gap(px(8.))
                            .rounded(px(9.))
                            .bg(t.raised_bg)
                            .border_1()
                            .border_color(t.border)
                            .child(Icon::new(IconName::Search).small().text_color(t.text_muted))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.search)
                                        .small()
                                        .appearance(false)
                                        .cleanable(true)
                                        .px_0()
                                        .text_size(t.row_size),
                                ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .child(match self.matches.len() {
                                        _ if query_empty => SharedString::default(),
                                        0 => SharedString::new_static("no matches"),
                                        1 => SharedString::new_static("1 match"),
                                        n => format!("{n} matches · ↵ next").into(),
                                    }),
                            ),
                    ),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}
