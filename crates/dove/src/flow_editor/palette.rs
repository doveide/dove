//! The palette (flock-flow-editor.png, left): "Add a node" search over the
//! node kinds in their sections (Agents, Flow control, Tools, Triggers,
//! Output). A row drags onto the canvas or, clicked, lands at the view's
//! centre. Space on the canvas opens the same list as a quick-add popover
//! at the pointer; let go of a connect drag on the background and it opens
//! filtered to what can take the wire, which the new node then gets.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use dove_flow::model::{
    AgentNode, CommitMessage, Condition, NodeKind, PrCommentFilter, ReportNode, Schedule, Swarm, SwarmId,
};
use dove_flow::ports::{self, Port, PortDir};
use serde_json::Map;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    geometry::{self, Group},
    node_card::{self, group_colors, kind_icon},
};
use crate::{fuzzy, theme::{Tokens, tokens}};

pub const PALETTE_W: f32 = 248.;
const ROW_H: f32 = 30.;
const TILE: f32 = 16.;
const QUICK_W: f32 = 260.;
const QUICK_MAX_ROWS: usize = 9;

/// One kind of node the palette offers.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub id: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// Extra words the search matches.
    pub keywords: &'static str,
}

pub const ITEMS: &[Item] = &[
    Item { id: "agent", label: "Agent", group: Group::Agent, keywords: "worker llm model" },
    Item { id: "teamLead", label: "Team lead", group: Group::Agent, keywords: "orchestrator lead flock" },
    Item { id: "branch", label: "Branch", group: Group::Control, keywords: "if condition yes no" },
    Item { id: "parallel", label: "Parallel", group: Group::Control, keywords: "fan out lanes both" },
    Item { id: "waitForAll", label: "Wait for all", group: Group::Control, keywords: "join merge" },
    Item { id: "loopUntil", label: "Loop until", group: Group::Control, keywords: "repeat rounds" },
    Item { id: "askMeFirst", label: "Ask me first", group: Group::Control, keywords: "approval approve gate" },
    Item { id: "runCommand", label: "Run command", group: Group::Tool, keywords: "shell bash terminal" },
    Item { id: "runTests", label: "Run tests", group: Group::Tool, keywords: "test check ctest cargo" },
    Item { id: "build", label: "Build", group: Group::Tool, keywords: "compile check" },
    Item { id: "commit", label: "Commit", group: Group::Tool, keywords: "git push" },
    Item { id: "mcpTool", label: "MCP tool", group: Group::Tool, keywords: "server call slack linear" },
    Item { id: "onPrompt", label: "On prompt", group: Group::Trigger, keywords: "chat message start" },
    Item { id: "onPrComment", label: "On PR comment", group: Group::Trigger, keywords: "pull request review github" },
    Item { id: "onFileSave", label: "On file save", group: Group::Trigger, keywords: "watch save pattern" },
    Item { id: "onSchedule", label: "On schedule", group: Group::Trigger, keywords: "cron daily time" },
    Item { id: "reportToYou", label: "Report to you", group: Group::Output, keywords: "report slack summary output" },
];

pub fn group_label(group: Group) -> &'static str {
    match group {
        Group::Agent => "Agents",
        Group::Control => "Flow control",
        Group::Tool => "Tools",
        Group::Trigger => "Triggers",
        Group::Output => "Output",
    }
}

/// A fresh node of the palette item `id`.
pub fn new_kind(id: &str) -> Option<NodeKind> {
    let agent = |role: &str| AgentNode { role: role.to_owned(), ..AgentNode::default() };
    Some(match id {
        "agent" => NodeKind::Agent(agent("Agent")),
        "teamLead" => NodeKind::TeamLead(agent("Team lead")),
        "branch" => NodeKind::Branch { condition: Condition::Passed },
        "parallel" => NodeKind::Parallel { lanes: 2 },
        "waitForAll" => NodeKind::WaitForAll { inputs: 2 },
        "loopUntil" => NodeKind::LoopUntil { condition: Condition::Passed, max_rounds: 5 },
        "askMeFirst" => NodeKind::AskMeFirst { question: "Go on?".to_owned() },
        "runCommand" => NodeKind::RunCommand { title: "Run command".to_owned(), command: String::new(), timeout_secs: None },
        "runTests" => NodeKind::RunTests { title: "Tests pass?".to_owned(), filter: None },
        "build" => NodeKind::Build { title: "Build".to_owned(), check_only: false },
        "commit" => NodeKind::Commit { message: CommitMessage::Written, push: false },
        "mcpTool" => NodeKind::McpTool { title: "MCP tool".to_owned(), server: String::new(), tool: String::new(), args: Map::new() },
        "onPrompt" => NodeKind::OnPrompt,
        "onPrComment" => NodeKind::OnPrComment { filter: PrCommentFilter::Mentions },
        "onFileSave" => NodeKind::OnFileSave { pattern: String::new(), debounce_ms: 1000 },
        "onSchedule" => NodeKind::OnSchedule { schedule: Schedule::Daily { at: "09:00".to_owned() } },
        "reportToYou" => NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() }),
        _ => return None,
    })
}

/// The first port of a new `kind` node that a wire from `from` (an output,
/// an input when dragged backwards, or a talk diamond) can reach.
pub fn compatible_port(kind: &NodeKind, swarms: &BTreeMap<SwarmId, Swarm>, from: &Port) -> Option<Port> {
    ports::ports(kind, swarms).into_iter().find(|port| match from.dir {
        PortDir::In => ports::infer(port, from).is_some(),
        _ => ports::infer(from, port).is_some(),
    })
}

/// The drag a palette row starts; the canvas takes it on drop.
#[derive(Clone)]
pub struct PaletteDrag {
    pub kind: NodeKind,
    pub label: &'static str,
}

impl Render for PaletteDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (head, _) = group_colors(geometry::group(&self.kind), &t);
        h_flex()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(head)
            .border_1()
            .border_color(t.flow.node_border)
            .shadow(vec![t.flow.node_shadow.clone()])
            .text_size(px(13.))
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .child(node_card::kind_glyph(&self.kind, 16., &t))
            .child(self.label)
    }
}

/// An item's glyph on its group-tinted tile.
pub fn item_tile(item: &Item, size: f32, t: &Tokens) -> AnyElement {
    let (head, color) = group_colors(item.group, t);
    let Some(kind) = new_kind(item.id) else { return div().into_any_element() };
    let icon = match &kind {
        NodeKind::Agent(_) => gpui_kit::assets::IconName::Sparkle,
        kind => kind_icon(kind),
    };
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(4.))
        .bg(head)
        .flex()
        .items_center()
        .justify_center()
        .child(gpui_kit::component::Icon::new(icon).size(px(size * 0.7)).text_color(color))
        .into_any_element()
}

/// Items matching `query` (all, in order, for an empty one), keeping
/// only those `allowed`.
pub fn filter(query: &str, allowed: &dyn Fn(&Item) -> bool) -> Vec<usize> {
    let haystacks: Vec<String> = ITEMS.iter().map(|item| format!("{} {}", item.label, item.keywords)).collect();
    fuzzy::rank(query, haystacks.iter().map(String::as_str), false, usize::MAX).into_iter().filter(|&ix| allowed(&ITEMS[ix])).collect()
}

#[derive(Clone, Debug)]
pub enum PaletteEvent {
    /// A row clicked (or Enter in the search): add it at the view's centre.
    Add(&'static str),
}

pub struct Palette {
    search: Entity<InputState>,
    shown: Vec<usize>,
    selected: Option<usize>,
    /// Where each row was painted.
    rows: Rc<RefCell<Vec<(&'static str, Bounds<Pixels>)>>>,
    _subscription: Subscription,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Add a node"));
        let subscription = cx.subscribe(&search, |this: &mut Self, search, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let query = search.read(cx).value().to_string();
                this.shown = filter(&query, &|_| true);
                this.selected = (!query.trim().is_empty()).then_some(0).filter(|_| !this.shown.is_empty());
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(ix) = this.selected.and_then(|selected| this.shown.get(selected)) {
                    cx.emit(PaletteEvent::Add(ITEMS[*ix].id));
                }
            }
            _ => {}
        });
        Palette {
            search,
            shown: (0..ITEMS.len()).collect(),
            selected: None,
            rows: Rc::default(),
            _subscription: subscription,
        }
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |search, cx| search.focus(window, cx));
    }

    /// Each shown row's centre in window px, from the last paint (automation drags).
    pub fn row_centers(&self) -> Vec<(&'static str, [f32; 2])> {
        self.rows
            .borrow()
            .iter()
            .map(|(id, bounds)| (*id, [f32::from(bounds.center().x), f32::from(bounds.center().y)]))
            .collect()
    }
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.rows.borrow_mut().clear();
        let mut list = v_flex().w_full().px(px(8.)).pb(px(12.));
        let mut last_group = None;
        for (row, &ix) in self.shown.iter().enumerate() {
            let item = &ITEMS[ix];
            if !searching && last_group != Some(item.group) {
                last_group = Some(item.group);
                list = list.child(
                    div()
                        .px(px(8.))
                        .pt(px(if row == 0 { 4. } else { 10. }))
                        .pb(px(4.))
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(group_label(item.group)),
                );
            }
            let hover = t.hover_bg;
            let id = item.id;
            let label = item.label;
            let kind = new_kind(id);
            list = list.child(
                h_flex()
                    .id(("flow-palette-item", ix))
                    .h(px(ROW_H))
                    .px(px(8.))
                    .gap(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(self.selected == Some(row), |row| row.bg(t.hover_bg))
                    .hover(move |style| style.bg(hover))
                    .text_size(px(13.))
                    .text_color(t.text)
                    .child(item_tile(item, TILE, &t))
                    .child(label)
                    .when_some(kind, |row, kind| {
                        row.on_drag(PaletteDrag { kind, label }, |drag, _, _, cx| cx.new(|_| drag.clone()))
                    })
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(PaletteEvent::Add(id))))
                    .relative()
                    .child({
                        let rows = self.rows.clone();
                        canvas(move |bounds, _, _| rows.borrow_mut().push((id, bounds)), |_, _, _, _| {}).absolute().size_full()
                    }),
            );
        }
        if self.shown.is_empty() {
            list = list.child(div().px(px(8.)).py(px(10.)).text_size(px(12.5)).text_color(t.text_muted).child("No node by that name"));
        }
        v_flex()
            .id("flow-palette")
            .flex_none()
            .w(px(PALETTE_W))
            .h_full()
            .bg(t.flow.chrome_bg)
            .border_r_1()
            .border_color(t.border)
            .child(
                div().p(px(12.)).child(
                    h_flex()
                        .h(px(32.))
                        .px(px(10.))
                        .gap(px(8.))
                        .rounded(px(8.))
                        .bg(t.raised_bg.opacity(0.6))
                        .border_1()
                        .border_color(t.border_strong)
                        .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Search).size(px(14.)).text_color(t.text_muted))
                        .child(div().flex_1().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(13.)))),
                ),
            )
            .child(div().id("flow-palette-list").flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(
                div()
                    .px(px(16.))
                    .py(px(10.))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child("Drag onto the canvas, or press Space on the canvas"),
            )
    }
}

// Quick add.

#[derive(Clone, Debug)]
pub enum QuickAddEvent {
    Picked(&'static str),
    Dismissed,
}

/// The palette as a popover at the pointer (Space, or a connect drag let
/// go on the background, then only kinds that take the wire).
pub struct QuickAdd {
    search: Entity<InputState>,
    allowed: Vec<bool>,
    shown: Vec<usize>,
    selected: usize,
    /// Window position of its top left.
    pub at: Point<Pixels>,
    _subscription: Subscription,
}

impl EventEmitter<QuickAddEvent> for QuickAdd {}

impl Focusable for QuickAdd {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self.search.read(cx), cx)
    }
}

impl QuickAdd {
    /// `takes`: whether a new node of a kind can take the dragged wire.
    pub fn new(at: Point<Pixels>, takes: impl Fn(&NodeKind) -> bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Add a node"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let allowed: Vec<bool> = ITEMS.iter().map(|item| new_kind(item.id).is_some_and(|kind| takes(&kind))).collect();
        let subscription = cx.subscribe(&search, |this: &mut Self, search, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let query = search.read(cx).value().to_string();
                this.refilter(&query);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.pick(cx),
            _ => {}
        });
        let mut this = QuickAdd { search, allowed, shown: Vec::new(), selected: 0, at, _subscription: subscription };
        this.refilter("");
        this
    }

    fn refilter(&mut self, query: &str) {
        let allowed = self.allowed.clone();
        self.shown = filter(query, &|item| ITEMS.iter().position(|it| it.id == item.id).is_some_and(|ix| allowed[ix]));
        self.selected = 0;
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        match self.shown.get(self.selected) {
            Some(ix) => cx.emit(QuickAddEvent::Picked(ITEMS[*ix].id)),
            None => cx.emit(QuickAddEvent::Dismissed),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(QuickAddEvent::Dismissed),
            "down" => self.selected = (self.selected + 1).min(self.shown.len().saturating_sub(1)),
            "up" => self.selected = self.selected.saturating_sub(1),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for QuickAdd {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let rows = self.shown.len().clamp(1, QUICK_MAX_ROWS) as f32;
        let height = 44. + rows * ROW_H + 12.;
        // Kept inside the window.
        let left = self.at.x.min(viewport.width - px(QUICK_W + 8.)).max(px(8.));
        let top = self.at.y.min(viewport.height - px(height + 8.)).max(px(8.));
        let mut list = v_flex().p(px(6.)).gap(px(1.));
        for (row, &ix) in self.shown.iter().enumerate() {
            let item = &ITEMS[ix];
            let id = item.id;
            let hover = t.hover_bg;
            list = list.child(
                h_flex()
                    .id(("flow-quick-add", ix))
                    .h(px(ROW_H))
                    .px(px(8.))
                    .gap(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(row == self.selected, |row| row.bg(t.accent_tint))
                    .hover(move |style| style.bg(hover))
                    .text_size(px(13.))
                    .text_color(t.text)
                    .child(item_tile(item, TILE, &t))
                    .child(item.label)
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(group_label(item.group)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(QuickAddEvent::Picked(id)))),
            );
        }
        if self.shown.is_empty() {
            list = list.child(div().px(px(8.)).py(px(8.)).text_size(px(12.5)).text_color(t.text_muted).child("Nothing here takes that wire"));
        }
        deferred(
            div()
                .id("flow-quick-add")
                .absolute()
                .left(left)
                .top(top)
                .w(px(QUICK_W))
                .max_h(px(height))
                .rounded(t.radius_popover)
                .bg(t.popover_bg)
                .backdrop_blur(t.popover_blur)
                .border_1()
                .border_color(t.glass_border)
                .shadow(t.popover_shadows())
                .font_family(t.ui_font.clone())
                .occlude()
                .capture_key_down(cx.listener(Self::on_key_down))
                .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(QuickAddEvent::Dismissed)))
                .child(
                    h_flex()
                        .h(px(40.))
                        .px(px(12.))
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(t.border)
                        .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Search).size(px(14.)).text_color(t.text_muted))
                        .child(div().flex_1().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(13.)))),
                )
                .child(div().id("flow-quick-add-list").overflow_y_scroll().max_h(px(QUICK_MAX_ROWS as f32 * ROW_H + 12.)).child(list)),
        )
        .with_priority(2)
    }
}
