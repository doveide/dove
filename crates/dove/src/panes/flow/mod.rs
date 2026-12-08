//! The Flow board (frame 9791): the project's work as cards in the
//! workflow's columns (Backlog, In progress, Review, Merged).
//!
//! Cards come from real sources: GitHub issues and pull requests through
//! the `gh` CLI when it is signed in (reviews, checks, linked issues), the
//! repository's `TODO.md` as a local backlog, and local git (branches,
//! ahead/behind, last commit, merged state, uncommitted work). Without
//! GitHub the board works on local data alone and offers to connect.
//!
//! Dragging a card to another column runs the workflow's transition
//! ([`store::plan`]): create a branch from an issue, push and open a draft
//! PR, merge, close or reopen; external and destructive steps ask first.
//! Cards show the Flock sessions working on their branch, and the card
//! pane ([`card`]) shows one card in full with its next step.

mod card;
pub(crate) mod gh;
pub(crate) mod git;
mod model;
pub(crate) mod run;
mod store;
mod todo;
mod view;

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use chrono::{DateTime, Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, panel_handle, register_panel},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

pub use card::{CARD_PANEL_NAME, FlowCardPanel};
use gh::GhStatus;
use model::{Card, Column, WORKFLOW_FILE, Workflow};
use store::{Board, FlowStore, Plan};
use view::{CardExtras, card_body, dot, stage_color};

use crate::{
    panes::{HOVER_EASE, PaneDeps, SELECT_EASE, ease, ease_id, mix, panel_state, problems::tile, read_info},
    project::NoticeLevel,
    theme::{Tokens, tokens},
    workspace::notify,
};

pub const PANEL_NAME: &str = "dove.flow";

/// Builders for restoring the board and the card pane from a saved layout.
pub fn register(cx: &mut App) {
    register_panel(cx, PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let state = read_info::<FlowState>(context.info()).unwrap_or_default();
        panel_handle(cx.new(|cx| FlowPanel::new(deps, state, window, cx)))
    });
    register_panel(cx, CARD_PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let state = read_info::<card::CardState>(context.info()).unwrap_or_default();
        panel_handle(cx.new(|cx| FlowCardPanel::new(deps, state.key, window, cx)))
    });
}

/// The header's views of the same cards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum View {
    #[default]
    Board,
    List,
    Timeline,
}

/// Persisted state of the board pane.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FlowState {
    #[serde(default)]
    pub view: View,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Filter {
    mine: bool,
    agents: bool,
    hide_merged: bool,
    label: Option<String>,
}

impl Filter {
    fn active(&self) -> bool {
        *self != Filter::default()
    }
}

/// What dragging a card carries.
#[derive(Clone)]
pub struct CardDrag {
    key: String,
    board: EntityId,
}

/// The inline "new item" box at the top of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComposerKind {
    Todo,
    Issue,
    Branch,
}

struct Composer {
    column: Column,
    kind: ComposerKind,
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// What the drag preview shows under the lifted card: the move and what it
/// does, or why the card can't go there.
type DropTip = Rc<RefCell<Option<(SharedString, SharedString, bool)>>>;

pub struct FlowPanel {
    deps: PaneDeps,
    store: Entity<FlowStore>,
    focus_handle: FocusHandle,
    view: View,
    filter: Filter,
    hovered: Option<String>,
    dragging: Option<String>,
    /// The column under a dragged card, and what dropping there would do.
    drop: Option<(Column, Result<Plan, String>)>,
    tip: DropTip,
    preview: Option<WeakEntity<DragPreview>>,
    composer: Option<Composer>,
    _subscriptions: Vec<Subscription>,
}

/// A stable number for a card key, for its transitions.
fn key_id(key: &str) -> u64 {
    key.bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3))
}

fn shadow(color: Hsla, y: f32, blur: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: point(px(0.), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// Type `program` with `args` into a new terminal tab in the project folder,
/// as that terminal's shell takes it.
pub(crate) fn run_in_terminal(deps: &PaneDeps, program: PathBuf, args: &[&str], window: &mut Window, cx: &mut App) {
    let workspace = deps.workspace.clone();
    let command = dove_build::RunCommand {
        program,
        args: args.iter().map(|arg| arg.to_string()).collect(),
        cwd: deps.project.read(cx).root().to_path_buf(),
    };
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| workspace.type_in_new_terminal(&command, window, cx));
    });
}

/// The GitHub CLI as each package manager names it.
const GH: dove_os::open::Package =
    dove_os::open::Package { name: "GitHub CLI", winget: "GitHub.cli", brew: "gh", apt: "gh", dnf: "gh", pacman: "github-cli", zypper: "gh" };

/// Install the GitHub CLI (with this machine's package manager), sign in,
/// or publish the repository, in a dove terminal (they all ask questions).
pub(crate) fn connect_github(deps: &PaneDeps, status: &GhStatus, window: &mut Window, cx: &mut App) {
    let (program, args): (PathBuf, Vec<String>) = match status {
        GhStatus::Missing => match dove_os::open::install_command(&GH, false) {
            Some(install) => (install.program, install.args),
            None => {
                cx.open_url("https://github.com/cli/cli#installation");
                return;
            }
        },
        // By its path when it is installed but not on `PATH`.
        GhStatus::SignedOut => {
            let program = dove_os::paths::find_program("gh").map(|_| "gh".into()).or_else(gh::program);
            (program.unwrap_or_else(|| "gh".into()), vec!["auth".into(), "login".into()])
        }
        GhStatus::Ready { .. } => ("gh".into(), vec!["repo".into(), "create".into()]),
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_in_terminal(deps, program, &args, window, cx);
}

/// The GitHub affordance for the header, when GitHub isn't fully there.
fn github_action(board: &Board) -> Option<(&'static str, IconName)> {
    match &board.gh {
        GhStatus::Missing => Some(("Install GitHub CLI", IconName::Download)),
        GhStatus::SignedOut => Some(("Connect GitHub", IconName::LogIn)),
        GhStatus::Ready { repo: None, .. } => Some(("Publish to GitHub", IconName::CloudUpload)),
        GhStatus::Ready { .. } => None,
    }
}

impl FlowPanel {
    pub fn new(deps: PaneDeps, state: FlowState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store::store(&deps.project, cx);
        let subscriptions = vec![cx.observe(&store, |_, _, cx| cx.notify())];
        Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            view: state.view,
            filter: Filter::default(),
            hovered: None,
            dragging: None,
            drop: None,
            tip: Rc::new(RefCell::new(None)),
            preview: None,
            composer: None,
            _subscriptions: subscriptions,
        }
    }

    fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            cx.notify();
        }
    }

    fn visible(&self, card: &Card, cx: &App) -> bool {
        let filter = &self.filter;
        if filter.hide_merged && card.column == Column::Merged {
            return false;
        }
        if filter.mine && !card.person.as_ref().is_some_and(|person| person.you) {
            return false;
        }
        if let Some(label) = &filter.label
            && !card.labels.iter().any(|candidate| candidate == label)
        {
            return false;
        }
        !(filter.agents && self.store.read(cx).agents(card, cx).is_empty())
    }

    /// Show `key` in the card pane, opening it beside the board.
    fn select(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.select(Some(key), cx));
        let workspace = self.deps.workspace.clone();
        let beside = cx.entity_id();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_flow_card(beside, window, cx));
        });
    }

    fn extras<'a>(&self, card: &'a Card, store: &'a FlowStore, now: DateTime<Utc>, cx: &App) -> CardExtras<'a> {
        CardExtras {
            age: model::age(card.updated, now),
            checks: store.checks(card),
            agents: store.agents(card, cx),
            busy: store.busy(&card.key).map(|busy| busy.label.clone()),
        }
    }

    // Drag and drop.

    fn drag_over(&mut self, column: Column, drag: &CardDrag, over: bool, cx: &mut Context<Self>) {
        if drag.board != cx.entity_id() {
            return;
        }
        let current = self.drop.as_ref().map(|(column, _)| *column);
        if !over {
            if current == Some(column) {
                self.drop = None;
                *self.tip.borrow_mut() = None;
                self.notify_preview(cx);
                cx.notify();
            }
            return;
        }
        if current == Some(column) {
            return;
        }
        let store = self.store.read(cx);
        let Some(board) = store.board() else { return };
        let Some(card) = board.card(&drag.key) else { return };
        let plan = store::plan(card, column, board);
        *self.tip.borrow_mut() = match &plan {
            Ok(plan) => Some((plan.title.clone().into(), plan.detail.clone().into(), true)),
            Err(reason) if reason.is_empty() => None,
            Err(reason) => Some(("Can't move here".into(), reason.clone().into(), false)),
        };
        self.drop = Some((column, plan));
        self.notify_preview(cx);
        cx.notify();
    }

    fn notify_preview(&self, cx: &mut Context<Self>) {
        if let Some(preview) = self.preview.as_ref().and_then(WeakEntity::upgrade) {
            preview.update(cx, |_, cx| cx.notify());
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        self.dragging = None;
        self.drop = None;
        self.preview = None;
        *self.tip.borrow_mut() = None;
        cx.notify();
    }

    fn dropped(&mut self, column: Column, drag: &CardDrag, window: &mut Window, cx: &mut Context<Self>) {
        let plan = self
            .drop
            .take()
            .filter(|(target, _)| *target == column)
            .map(|(_, plan)| plan);
        self.end_drag(cx);
        let Some(board) = self.store.read(cx).board().cloned() else { return };
        let Some(card) = board.card(&drag.key).cloned() else { return };
        let plan = plan.unwrap_or_else(|| store::plan(&card, column, &board));
        match plan {
            Ok(plan) => self.store.update(cx, |store, cx| store.perform(&card, plan, window, cx)),
            Err(reason) if reason.is_empty() => {}
            Err(reason) => notify(window, cx, NoticeLevel::Info, reason),
        }
    }

    // New items.

    fn open_composer(&mut self, column: Column, kind: ComposerKind, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = match kind {
            ComposerKind::Todo => "New item for TODO.md",
            ComposerKind::Issue => "New GitHub issue title",
            ComposerKind::Branch => "New branch name",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        if kind == ComposerKind::Branch
            && let Some(board) = self.store.read(cx).board()
        {
            let suggestion = board.workflow.branch_for(None, "");
            let suggestion = suggestion.trim_end_matches("work").to_string();
            input.update(cx, |input, cx| input.set_value(suggestion, window, cx));
        }
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.submit_composer(window, cx),
            InputEvent::Blur => {
                let empty = this
                    .composer
                    .as_ref()
                    .is_some_and(|composer| composer.input.read(cx).value().trim().is_empty());
                if empty {
                    this.composer = None;
                    cx.notify();
                }
            }
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.composer = Some(Composer {
            column,
            kind,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn submit_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.take() else { return };
        let value = composer.input.read(cx).value().trim().to_string();
        cx.notify();
        if value.is_empty() {
            return;
        }
        match composer.kind {
            ComposerKind::Todo | ComposerKind::Issue => {
                let github = composer.kind == ComposerKind::Issue;
                self.store.update(cx, |store, cx| store.add_item(value, github, window, cx));
            }
            ComposerKind::Branch => {
                if !git::is_valid_branch_name(&value) {
                    notify(window, cx, NoticeLevel::Error, format!("“{value}” isn't a valid branch name"));
                    return;
                }
                let Some(base) = self.store.read(cx).board().map(|board| board.local.default_branch.clone()) else {
                    return;
                };
                self.store.update(cx, |store, cx| {
                    store.run_step(
                        "new",
                        "New branch",
                        store::Step::StartBranch { name: value, base },
                        None,
                        window,
                        cx,
                    )
                });
            }
        }
    }

    /// Open the workflow file, writing the defaults first if there is none.
    fn edit_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.store.read(cx).root(cx) else { return };
        let path = root.join(WORKFLOW_FILE);
        if !path.exists() {
            let text = serde_json::to_string_pretty(&Workflow::default()).unwrap_or_default();
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|_| std::fs::write(&path, format!("{text}\n")));
            if let Err(err) = written {
                notify(window, cx, NoticeLevel::Error, format!("Couldn't write {WORKFLOW_FILE}: {err}"));
                return;
            }
        }
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
        });
    }

    // Rendering.

    fn render_workflow(&self, board: &Board, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let stage = |column: Column| {
            h_flex()
                .flex_none()
                .gap(px(6.))
                .child(dot(8., stage_color(column, t)))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(column.label()),
                )
        };
        let arrow = || Icon::new(IconName::ArrowRight).size(px(14.)).text_color(t.line_number);
        let auto = |text: String, tip: &'static str| {
            div()
                .id(tip)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(7.))
                .bg(t.panel_bg)
                .border_1()
                .border_color(t.border)
                .child(Icon::new(IconName::Zap).size(px(12.)).text_color(t.accent))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .whitespace_nowrap()
                        .child(SharedString::from(text)),
                )
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        };
        let workflow = &board.workflow;
        let review = if board.github() {
            workflow.review_chip(&board.ci)
        } else {
            "needs GitHub".to_string()
        };
        let merge = if board.github() {
            workflow.merge_chip()
        } else {
            format!("local {}", workflow.merge_chip())
        };
        h_flex()
            .id("flow-workflow")
            .w_full()
            .flex_none()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(11.))
            .bg(t.raised_bg)
            .overflow_x_hidden()
            .child(Icon::new(IconName::Workflow).size(px(15.)).text_color(t.text_secondary))
            .child(div().w(px(4.)))
            .child(stage(Column::Backlog))
            .child(arrow())
            .child(stage(Column::InProgress))
            .child(auto(workflow.branch_chip(), "Moving a card here creates its branch"))
            .child(arrow())
            .child(stage(Column::Review))
            .child(auto(review, "Moving a card here pushes its branch and opens a pull request"))
            .child(arrow())
            .child(stage(Column::Merged))
            .child(auto(merge, "Moving a card here merges it and closes its item"))
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("flow-workflow-edit")
                    .flex_none()
                    .gap(px(5.))
                    .px(px(9.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.hover_bg))
                    .child(Icon::new(IconName::Pencil).size(px(12.)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Edit"))
                    .tooltip(|window, cx| Tooltip::new(WORKFLOW_FILE).build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.edit_workflow(window, cx))),
            )
    }

    fn render_columns(&mut self, board: &Arc<Board>, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = tokens(cx);
        let mut columns = Vec::with_capacity(4);
        for column in Column::ALL {
            columns.push(self.render_column(column, board, &t, window, cx));
        }
        h_flex()
            .id("flow-columns")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(10.))
            .items_start()
            .overflow_x_scroll()
            .children(columns)
    }

    fn render_column(
        &mut self,
        column: Column,
        board: &Arc<Board>,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = Utc::now();
        let entity = cx.entity_id();
        let cards: Vec<&Card> = board
            .column(column)
            .filter(|card| self.visible(card, cx))
            .collect();
        let target = self
            .drop
            .as_ref()
            .filter(|(target, _)| *target == column)
            .map(|(_, plan)| plan);
        let over = ease(
            ease_id("flow-column-over", column as u64),
            if target.is_some_and(Result::is_ok) { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );

        let mut items: Vec<AnyElement> = Vec::with_capacity(cards.len() + 2);
        if let Some(composer) = self.composer.as_ref().filter(|composer| composer.column == column) {
            let hint = match composer.kind {
                ComposerKind::Todo => "↵ add to TODO.md · esc cancel",
                ComposerKind::Issue => "↵ open on GitHub · esc cancel",
                ComposerKind::Branch => "↵ create and switch · esc cancel",
            };
            items.push(
                v_flex()
                    .id("flow-composer")
                    .w_full()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(8.))
                    .rounded(px(11.))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.accent_border)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.composer = None;
                            cx.notify();
                        }
                    }))
                    .child(Input::new(&composer.input).appearance(false).small().text_size(px(13.)))
                    .child(div().px(px(4.)).text_size(px(11.)).text_color(t.text_muted).child(hint))
                    .into_any_element(),
            );
        }
        let selected = self.store.read(cx).selected().map(str::to_string);
        for card in &cards {
            let key = card.key.clone();
            let id = key_id(&key);
            let hovered = self.hovered.as_deref() == Some(key.as_str());
            let picked = selected.as_deref() == Some(key.as_str());
            let hover = ease(ease_id("flow-card-hover", id), if hovered { 1. } else { 0. }, HOVER_EASE, window, cx);
            let pick = ease(ease_id("flow-card-pick", id), if picked { 1. } else { 0. }, SELECT_EASE, window, cx);
            let lifted = self.dragging.as_deref() == Some(key.as_str());
            let store = self.store.read(cx);
            let extras = self.extras(card, store, now, cx);
            let body = card_body(card, board, &extras, t, cx);
            let preview_card = (*card).clone();
            let preview_board = board.clone();
            let preview_checks = extras.checks.to_vec();
            let preview_age = extras.age.clone();
            let tip = self.tip.clone();
            let weak = cx.weak_entity();
            let border_color = mix(mix(t.border_strong, t.accent_border, hover * 0.5), t.accent, pick);
            let element = div()
                .id(SharedString::from(format!("flow-card-{key}")))
                .w_full()
                .flex_none()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(11.))
                .bg(t.panel_bg)
                .border(px(1. + 0.5 * pick))
                .border_color(border_color)
            .shadow(shadow(t.shadow.opacity(0.4 + 0.4 * hover), 1. + hover, 3. + 3. * hover))
            .cursor_pointer()
            .when(card.column == Column::Merged, |this| this.opacity(0.6))
            .when(lifted, |this| this.opacity(0.35))
            .on_hover(cx.listener({
                let key = key.clone();
                move |this, hovered: &bool, _, cx| {
                    let key = Some(key.clone());
                    if *hovered {
                        this.hovered = key;
                    } else if this.hovered == key {
                        this.hovered = None;
                    }
                    cx.notify();
                }
            }))
            .on_click(cx.listener({
                let key = key.clone();
                move |this, _, window, cx| this.select(key.clone(), window, cx)
            }))
            .on_drag(
                CardDrag {
                    key: key.clone(),
                    board: entity,
                },
                move |_, _, _, cx| {
                    let preview = cx.new(|_| DragPreview {
                        card: preview_card.clone(),
                        board: preview_board.clone(),
                        checks: preview_checks.clone(),
                        age: preview_age.clone(),
                        tip: tip.clone(),
                    });
                    let key = preview_card.key.clone();
                    let downgraded = preview.downgrade();
                    let _ = weak.update(cx, |this, cx| {
                        this.dragging = Some(key);
                        this.preview = Some(downgraded);
                        cx.notify();
                    });
                    preview
                },
            )
            .child(body);
            items.push(element.into_any_element());
        }
        if let Some(plan) = target {
            items.push(drop_zone(column, plan, t).into_any_element());
        }

        let header_menu = self.column_menu(column, board, cx);
        let header = h_flex()
            .w_full()
            .flex_none()
            .gap(px(7.))
            .px(px(4.))
            .child(dot(8., stage_color(column, t)))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(column.label()),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(cards.len().to_string())),
            )
            .child(div().flex_1())
            .child(header_menu);

        let empty = cards.is_empty() && target.is_none() && self.composer.as_ref().is_none_or(|c| c.column != column);
        v_flex()
            .id(("flow-column", column as usize))
            .flex_1()
            .min_w(px(176.))
            .h_full()
            .gap(px(8.))
            .px(px(8.))
            .py(px(10.))
            .rounded(px(12.))
            .bg(mix(t.pill_bg, t.accent_tint, over * 0.6))
            .on_drag_move::<CardDrag>(cx.listener(move |this, event: &DragMoveEvent<CardDrag>, _, cx| {
                let over = event.bounds.contains(&event.event.position);
                let drag = event.drag(cx).clone();
                this.drag_over(column, &drag, over, cx);
            }))
            .on_drop::<CardDrag>(cx.listener(move |this, drag: &CardDrag, window, cx| {
                this.dropped(column, drag, window, cx)
            }))
            .child(header)
            .child(
                v_flex()
                    .id(("flow-column-cards", column as usize))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap(px(8.))
                    .overflow_y_scrollbar()
                    .children(items)
                    .when(empty, |this| {
                        this.child(
                            div()
                                .px(px(4.))
                                .pt(px(2.))
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(empty_hint(column, board)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// Move `key` to `column` (a menu's "move here"), asking first when the
    /// step says so.
    fn move_card(&mut self, key: &str, column: Column, window: &mut Window, cx: &mut Context<Self>) {
        let Some(board) = self.store.read(cx).board().cloned() else { return };
        let Some(card) = board.card(key).cloned() else { return };
        match store::plan(&card, column, &board) {
            Ok(plan) => self.store.update(cx, |store, cx| store.perform(&card, plan, window, cx)),
            Err(reason) if reason.is_empty() => {}
            Err(reason) => notify(window, cx, NoticeLevel::Info, reason),
        }
    }

    /// A column's + menu: new items for the backlog, a new branch, and the
    /// cards that can move into the column.
    fn column_menu(&self, column: Column, board: &Arc<Board>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        let board = board.clone();
        Button::new(("flow-column-add", column as usize))
            .ghost()
            .rounded(px(6.))
            .w(px(22.))
            .h(px(22.))
            .p_0()
            .tab_stop(false)
            .child(Icon::new(IconName::Plus).size(px(14.)))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let compose = |label: &'static str, icon: IconName, kind: ComposerKind| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.set_view(View::Board, cx);
                            this.open_composer(column, kind, window, cx)
                        });
                    })
                };
                match column {
                    Column::Backlog => {
                        menu = menu.item(compose("New TODO.md item", IconName::ListTodo, ComposerKind::Todo));
                        if board.github() {
                            menu = menu.item(compose("New GitHub issue", IconName::CircleDot, ComposerKind::Issue));
                        }
                        return menu;
                    }
                    Column::InProgress => {
                        menu = menu.item(compose("New branch", IconName::GitBranch, ComposerKind::Branch));
                    }
                    _ => {}
                }
                // The cards one stage back, as "move here" items.
                let from = Column::ALL[column.index() - 1];
                let mut sources: Vec<&Card> = board.column(from).collect();
                if column == Column::Merged && !board.github() {
                    sources = board.column(Column::InProgress).collect();
                }
                if sources.is_empty() {
                    return menu.separator().label(format!("Nothing in {}", from.label()));
                }
                menu = menu.separator().label(format!("Move here from {}", from.label()));
                for card in sources.into_iter().take(10) {
                    let plan = store::plan(card, column, &board);
                    let label = format!("{} · {}", card.id, card.title);
                    let key = card.key.clone();
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .disabled(plan.is_err())
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| this.move_card(&key, column, window, cx));
                            }),
                    );
                }
                menu
            })
    }

    fn render_list(&mut self, board: &Arc<Board>, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let now = Utc::now();
        let selected = self.store.read(cx).selected().map(str::to_string);
        let mut rows: Vec<AnyElement> = Vec::new();
        for column in Column::ALL {
            let cards: Vec<&Card> = board.column(column).filter(|card| self.visible(card, cx)).collect();
            rows.push(
                h_flex()
                    .flex_none()
                    .gap(px(7.))
                    .px(px(10.))
                    .pt(px(if column == Column::Backlog { 2. } else { 12. }))
                    .pb(px(4.))
                    .child(dot(8., stage_color(column, &t)))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(column.label()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(cards.len().to_string())),
                    )
                    .into_any_element(),
            );
            for card in cards {
                let key = card.key.clone();
                let id = key_id(&key);
                let hover = ease(
                    ease_id("flow-row-hover", id),
                    if self.hovered.as_deref() == Some(key.as_str()) { 1. } else { 0. },
                    HOVER_EASE,
                    window,
                    cx,
                );
                let store = self.store.read(cx);
                let extras = self.extras(card, store, now, cx);
                let picked = selected.as_deref() == Some(key.as_str());
                let git = match (&card.pr, &card.branch_name) {
                    (Some(pr), _) => format!("#{}", pr.number),
                    (None, Some(branch)) => branch.clone(),
                    (None, None) => String::new(),
                };
                rows.push(
                    h_flex()
                        .id(SharedString::from(format!("flow-row-{key}")))
                        .flex_none()
                        .h(px(34.))
                        .px(px(10.))
                        .gap(px(10.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .bg(if picked { t.accent_tint } else { t.hover_bg.opacity(hover) })
                        .when(card.column == Column::Merged, |this| this.opacity(0.6))
                        .child(view::card_icon(card, board, &t))
                        .child(
                            div()
                                .flex_none()
                                .w(px(72.))
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(SharedString::from(card.id.clone())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(t.text)
                                .child(SharedString::from(card.title.clone())),
                        )
                        .children(card.labels.iter().take(2).map(|label| view::label_chip(label, &t)))
                        .child(
                            div()
                                .flex_none()
                                .w(px(150.))
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_secondary)
                                .child(SharedString::from(git)),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .w(px(34.))
                                .gap(px(5.))
                                .children(extras.checks.iter().take(3).map(|check| dot(7., view::check_color(check.state, &t)))),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(30.))
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .children(extras.age.map(SharedString::from)),
                        )
                        .child(div().flex_none().w(px(18.)).children(card.person.as_ref().map(|person| view::avatar(person, 18., &t))))
                        .on_hover(cx.listener({
                            let key = key.clone();
                            move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.hovered = Some(key.clone());
                                } else if this.hovered.as_deref() == Some(key.as_str()) {
                                    this.hovered = None;
                                }
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| this.select(key.clone(), window, cx)))
                        .into_any_element(),
                );
            }
        }
        v_flex()
            .id("flow-list")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(2.))
            .overflow_y_scrollbar()
            .children(rows)
    }

    /// Cards by when they last moved, newest first, a heading per day.
    fn render_timeline(&mut self, board: &Arc<Board>, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let selected = self.store.read(cx).selected().map(str::to_string);
        let mut cards: Vec<&Card> = board.cards.iter().filter(|card| self.visible(card, cx)).collect();
        cards.sort_by_key(|card| std::cmp::Reverse(card.updated));
        let today = Local::now().date_naive();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_day: Option<Option<chrono::NaiveDate>> = None;
        for card in cards {
            let local = card.updated.map(|time| time.with_timezone(&Local));
            let day = local.map(|time| time.date_naive());
            if last_day != Some(day) {
                last_day = Some(day);
                let label: SharedString = match day {
                    Some(day) if day == today => "Today".into(),
                    Some(day) if Some(day) == today.pred_opt() => "Yesterday".into(),
                    Some(day) => day.format("%a %-d %b %Y").to_string().into(),
                    None => "No date (TODO.md)".into(),
                };
                rows.push(
                    div()
                        .flex_none()
                        .px(px(10.))
                        .pt(px(if rows.is_empty() { 2. } else { 12. }))
                        .pb(px(4.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child(label)
                        .into_any_element(),
                );
            }
            let key = card.key.clone();
            let hover = ease(
                ease_id("flow-event-hover", key_id(&key)),
                if self.hovered.as_deref() == Some(key.as_str()) { 1. } else { 0. },
                HOVER_EASE,
                window,
                cx,
            );
            let picked = selected.as_deref() == Some(key.as_str());
            let color = stage_color(card.column, &t);
            rows.push(
                h_flex()
                    .id(SharedString::from(format!("flow-event-{key}")))
                    .flex_none()
                    .h(px(44.))
                    .px(px(10.))
                    .gap(px(12.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(if picked { t.accent_tint } else { t.hover_bg.opacity(hover) })
                    .child(
                        div()
                            .flex_none()
                            .w(px(40.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .children(local.map(|time| SharedString::from(time.format("%H:%M").to_string()))),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(10.))
                            .h_full()
                            .child(div().absolute().left(px(4.)).top_0().bottom_0().w(px(2.)).bg(t.border_strong))
                            .child(dot(8., color).absolute().left(px(1.)).top(px(18.))),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(SharedString::from(card.title.clone())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .child(SharedString::from(event_text(card, board))),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(5.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(20.))
                            .bg(color.opacity(0.133))
                            .child(dot(6., color))
                            .child(div().text_size(px(11.)).text_color(color).child(card.column.label())),
                    )
                    .child(div().flex_none().w(px(18.)).children(card.person.as_ref().map(|person| view::avatar(person, 18., &t))))
                    .on_hover(cx.listener({
                        let key = key.clone();
                        move |this, hovered: &bool, _, cx| {
                            if *hovered {
                                this.hovered = Some(key.clone());
                            } else if this.hovered.as_deref() == Some(key.as_str()) {
                                this.hovered = None;
                            }
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.select(key.clone(), window, cx)))
                    .into_any_element(),
            );
        }
        v_flex()
            .id("flow-timeline")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(2.))
            .overflow_y_scrollbar()
            .children(rows)
    }

    fn render_segments(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let shown = ease(
            ease_id("flow-view", cx.entity_id().as_u64()),
            self.view as usize as f32,
            SELECT_EASE,
            window,
            cx,
        );
        let this = cx.weak_entity();
        let segment = |id: &'static str, label: &'static str, view: View| {
            let on = (1. - (shown - view as usize as f32).abs()).clamp(0., 1.);
            let this = this.clone();
            div()
                .id(id)
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(t.panel_bg.opacity(on))
                .text_color(mix(t.text_muted, t.text, on))
                .when(on > 0.5, |segment| segment.shadow_sm())
                .hover(|style| style.text_color(t.text))
                .child(label)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.set_view(view, cx));
                })
        };
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .text_size(px(12.))
            .font_weight(FontWeight::NORMAL)
            .child(segment("flow-view-board", "Board", View::Board))
            .child(segment("flow-view-list", "List", View::List))
            .child(segment("flow-view-timeline", "Timeline", View::Timeline))
    }

    fn render_filter(&self, board: Option<&Arc<Board>>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let weak = cx.weak_entity();
        let filter = self.filter.clone();
        let mut labels: Vec<String> = board
            .map(|board| board.cards.iter().flat_map(|card| card.labels.iter().cloned()).collect())
            .unwrap_or_default();
        labels.sort();
        labels.dedup();
        Button::new("flow-filter")
            .ghost()
            .rounded(px(7.))
            .w(px(26.))
            .h(px(26.))
            .p_0()
            .tab_stop(false)
            .when(filter.active(), |this| this.bg(t.accent_tint))
            .child(
                Icon::new(IconName::Funnel)
                    .size(px(15.))
                    .text_color(if filter.active() { t.accent } else { t.text_muted }),
            )
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let toggle = |label: &'static str, on: bool, change: fn(&mut Filter)| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).checked(on).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            change(&mut this.filter);
                            cx.notify();
                        });
                    })
                };
                menu = menu
                    .item(toggle("Mine only", filter.mine, |filter| filter.mine = !filter.mine))
                    .item(toggle("With agents", filter.agents, |filter| filter.agents = !filter.agents))
                    .item(toggle("Hide merged", filter.hide_merged, |filter| {
                        filter.hide_merged = !filter.hide_merged
                    }));
                if !labels.is_empty() {
                    menu = menu.separator().label("Label");
                    for label in &labels {
                        let weak = weak.clone();
                        let on = filter.label.as_deref() == Some(label.as_str());
                        let value = label.clone();
                        menu = menu.item(PopupMenuItem::new(label.clone()).checked(on).on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.filter.label = if on { None } else { Some(value.clone()) };
                                cx.notify();
                            });
                        }));
                    }
                }
                if filter.active() {
                    let weak = weak.clone();
                    menu = menu.separator().item(PopupMenuItem::new("Clear filters").on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.filter = Filter::default();
                            cx.notify();
                        });
                    }));
                }
                menu
            })
    }

    fn render_new(&self, board: Option<&Arc<Board>>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let weak = cx.weak_entity();
        let github = board.is_some_and(|board| board.github());
        Button::new("flow-new")
            // Button's variants all tint or own the hover, and the frame's
            // New is a solid ink pill: the ghost button carries the menu
            // and the content draws the pill.
            .ghost()
            .p_0()
            .rounded(px(8.))
            .h(px(26.))
            .tab_stop(false)
            .child(
                h_flex()
                    .h_full()
                    .px(px(10.))
                    .gap(px(5.))
                    .rounded(px(8.))
                    .bg(t.text)
                    .hover({
                        let hover = t.text.opacity(0.85);
                        move |style| style.bg(hover)
                    })
                    .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.panel_bg))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.panel_bg)
                            .child("New"),
                    ),
            )
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let compose = |label: &'static str, icon: IconName, column: Column, kind: ComposerKind| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.set_view(View::Board, cx);
                            this.open_composer(column, kind, window, cx)
                        });
                    })
                };
                menu = menu.item(compose("TODO.md item", IconName::ListTodo, Column::Backlog, ComposerKind::Todo));
                if github {
                    menu = menu.item(compose("GitHub issue", IconName::CircleDot, Column::Backlog, ComposerKind::Issue));
                }
                menu.item(compose("Branch", IconName::GitBranch, Column::InProgress, ComposerKind::Branch))
            })
    }
}

/// The dashed slot a dragged card would drop into ("Drop to move to
/// Review" and what that does), or why it can't.
fn drop_zone(column: Column, plan: &Result<Plan, String>, t: &Tokens) -> Div {
    let (color, title, detail): (Hsla, SharedString, SharedString) = match plan {
        Ok(plan) => (
            t.accent,
            format!("Drop to move to {}", column.label()).into(),
            plan.detail.clone().into(),
        ),
        Err(reason) => (t.text_muted, "Can't move here".into(), reason.clone().into()),
    };
    v_flex()
        .w_full()
        .flex_none()
        .h(px(92.))
        .gap(px(4.))
        .px(px(12.))
        .items_center()
        .justify_center()
        .rounded(px(11.))
        .bg(color.opacity(0.063))
        .border_2()
        .border_dashed()
        .border_color(color.opacity(0.533))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(color)
                .text_center()
                .child(detail),
        )
}

/// What an empty column says.
fn empty_hint(column: Column, board: &Board) -> &'static str {
    match column {
        Column::Backlog if board.github() => "No open issues or TODO.md items",
        Column::Backlog => "No TODO.md items yet: + adds one",
        Column::InProgress => "No branches in progress",
        Column::Review if board.github() => "No open pull requests",
        Column::Review => "Pull requests show here once GitHub is connected",
        Column::Merged => "Nothing merged recently",
    }
}

/// What last happened to a card, for the timeline.
fn event_text(card: &Card, board: &Board) -> String {
    match (&card.pr, &card.branch) {
        (Some(pr), _) if pr.state == gh::PrState::Merged => format!("Merged #{} into {}", pr.number, pr.base),
        (Some(pr), _) => format!(
            "{} #{} · {}",
            if pr.draft { "Draft PR" } else { "PR" },
            pr.number,
            pr.head
        ),
        (None, Some(branch)) if branch.merged => format!("{} merged into {}", branch.name, board.local.default_branch),
        (None, Some(branch)) => format!("{} · {}", branch.name, branch.subject),
        (None, None) if card.dirty > 0 => format!("{} uncommitted files", card.dirty),
        (None, None) if card.done => format!("{} closed", card.id),
        (None, None) => format!("{} opened", card.id),
    }
}

/// The lifted card under the pointer while it is dragged, with what
/// dropping it where it is would do.
pub struct DragPreview {
    card: Card,
    board: Arc<Board>,
    checks: Vec<gh::Check>,
    age: Option<String>,
    tip: DropTip,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let extras = CardExtras {
            age: self.age.clone(),
            checks: &self.checks,
            agents: Vec::new(),
            busy: None,
        };
        let opaque = Hsla { a: 1., ..t.panel_bg };
        let tip = self.tip.borrow().clone();
        v_flex()
            .gap(px(16.))
            .child(
                div()
                    .w(px(220.))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(11.))
                    .bg(opaque)
                    .border_1()
                    .border_color(t.border_strong)
                    .shadow(shadow(t.shadow.opacity(1.667), 22., 40.))
                    .child(card_body(&self.card, &self.board, &extras, &t, cx)),
            )
            .when_some(tip, |this, (title, detail, ok)| {
                this.child(
                    v_flex()
                        .ml(px(48.))
                        .w(px(250.))
                        .gap(px(3.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(14.))
                        .bg(t.popover_bg)
                        .border_1()
                        .border_color(t.glass_border)
                        .shadow(vec![t.popover_shadow.clone()])
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .child(
                                    Icon::new(if ok { IconName::Zap } else { IconName::Ban })
                                        .size(px(13.))
                                        .text_color(if ok { t.accent } else { t.text_muted }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child(title),
                                ),
                        )
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(detail)),
                )
            })
    }
}

impl EventEmitter<PanelEvent> for FlowPanel {}

impl Focusable for FlowPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for FlowPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        panel_state(PANEL_NAME, &FlowState { view: self.view })
    }
}

impl Panel for FlowPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Flow".into())
    }

    /// The workflow tile, "Flow", and where the cards come from:
    /// "dove · sprint 14 · TODO.md + GitHub".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let project = self.deps.project.read(cx).name();
        let meta = store.board().map(|board| {
            let mut parts = vec![project.to_string()];
            if let Some(milestone) = &board.milestone {
                parts.push(milestone.clone());
            }
            parts.push(board.sources_label());
            parts.join(" · ")
        });
        h_flex()
            .gap(px(8.))
            .child(tile(IconName::Workflow, t.accent))
            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child("Flow"))
            .when_some(meta, |this, meta| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(t.text_muted)
                        .child(SharedString::from(meta)),
                )
            })
    }

    /// GitHub's state when it isn't connected, the Board / List / Timeline
    /// segments, the filter and New.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let board = self.store.read(cx).board().cloned();
        let github = board.as_ref().and_then(|board| {
            let error = board.gh_error.clone();
            match (github_action(board), error) {
                (Some((label, icon)), _) => Some((label, icon, None)),
                (None, Some(error)) => Some(("GitHub unavailable", IconName::TriangleAlert, Some(error))),
                (None, None) => None,
            }
        });
        let segments = self.render_segments(window, cx);
        let filter = self.render_filter(board.as_ref(), cx);
        let new = self.render_new(board.as_ref(), cx);
        let deps = self.deps.clone();
        let store = self.store.clone();
        Some(
            h_flex()
                .gap(px(8.))
                .when_some(github, |this, (label, icon, error)| {
                    let status = board.as_ref().map(|board| board.gh.clone());
                    this.child(
                        h_flex()
                            .id("flow-github")
                            .flex_none()
                            .gap(px(5.))
                            .px(px(9.))
                            .h(px(26.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .bg(t.accent_tint)
                            .hover(|style| style.bg(t.accent_tint.opacity(1.6)))
                            .child(Icon::new(icon).size(px(13.)).text_color(t.accent))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.accent)
                                    .child(label),
                            )
                            .tooltip(move |window, cx| {
                                let text: SharedString = match &error {
                                    Some(error) => format!("{error}. Click to try again.").into(),
                                    None => "Runs the GitHub CLI in a terminal; the board picks it up when it's done".into(),
                                };
                                Tooltip::new(text).build(window, cx)
                            })
                            .on_click(move |_, window, cx| match &status {
                                Some(status) if github_action_for(status) => connect_github(&deps, status, window, cx),
                                _ => store.update(cx, |store, cx| store.refresh(cx)),
                            }),
                    )
                })
                .child(segments)
                .child(filter)
                .child(new),
        )
    }

    fn dropdown_menu(
        &mut self,
        menu: gpui_kit::component::menu::PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::component::menu::PopupMenu {
        let store = self.store.clone();
        let root = self.store.read(cx).root(cx);
        let workspace = self.deps.workspace.clone();
        let mut menu = menu.item(
            PopupMenuItem::new("Refresh board")
                .icon(IconName::RefreshCw)
                .on_click(move |_, _, cx| store.update(cx, |store, cx| store.refresh(cx))),
        );
        if let Some(path) = root.map(|root| root.join(todo::FILE_NAME)).filter(|path| path.is_file()) {
            menu = menu.item(PopupMenuItem::new("Open TODO.md").icon(IconName::FileText).on_click(
                move |_, window, cx| {
                    let path: PathBuf = path.clone();
                    let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
                },
            ));
        }
        menu
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

/// Whether clicking the GitHub chip connects (rather than retries).
fn github_action_for(status: &GhStatus) -> bool {
    !matches!(status, GhStatus::Ready { repo: Some(_), .. })
}

impl Render for FlowPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A drag let go outside the board ends here.
        if self.dragging.is_some() && !cx.has_active_drag() {
            self.dragging = None;
            self.drop = None;
            self.preview = None;
            *self.tip.borrow_mut() = None;
        }
        let t = tokens(cx);
        let store = self.store.read(cx);
        let board = store.board().cloned();
        let loading = store.is_loading();
        let has_root = self.deps.project.read(cx).git_root().is_some();
        let root = v_flex()
            .id("flow")
            .track_focus(&self.focus_handle)
            .size_full()
            .gap(px(12.))
            .px(px(12.))
            .py(px(10.));
        let Some(board) = board else {
            let message = if !has_root {
                "Flow works on a git repository: this folder isn't one."
            } else if loading {
                "Reading branches, TODO.md and GitHub…"
            } else {
                "Nothing to show yet."
            };
            return root
                .items_center()
                .justify_center()
                .child(Icon::new(IconName::Workflow).size(px(22.)).text_color(t.text_muted))
                .child(div().text_size(t.row_size).text_color(t.text_secondary).child(message))
                .into_any_element();
        };
        let body = match self.view {
            View::Board => self.render_columns(&board, window, cx).into_any_element(),
            View::List => self.render_list(&board, window, cx).into_any_element(),
            View::Timeline => self.render_timeline(&board, window, cx).into_any_element(),
        };
        root.child(self.render_workflow(&board, &t, cx)).child(body).into_any_element()
    }
}
