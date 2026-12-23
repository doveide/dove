//! The left panel's Nodes tab (135464): "Add a node" (Space) over the node
//! kinds in the design's sections (Start, Agents, Decide, Do, Finish). A
//! row drags onto the canvas or, clicked, lands at the view's centre.
//!
//! [`NodeSearch`] is the same list as a popup (139811): at the pointer for
//! Space and the canvas's right-click (with "Add a comment" and "Paste"),
//! or, after a drag from a pin let go on nothing, only what can take that
//! pin ("GIVES TEXT · pseudocode": a new agent gets it as input, a Check
//! asks yes or no about it, an existing input elsewhere…), which the new
//! node is then wired to.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use dove_flow::model::{
    AgentNode, CommitMessage, Condition, NodeColor, NodeKind, PinType, PortRef, PrCommentFilter, ReportNode, Returns, Schedule, Swarm,
    SwarmId,
};
use dove_flow::ports::{self, Port, PortDir, PortType};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Map;

use super::node_card::hue;
use crate::{
    fuzzy,
    theme::{Tokens, tokens, with_alpha},
};

const ROW_H: f32 = 28.;
const POP_W: f32 = 300.;
const POP_ROW_H: f32 = 32.;
const POP_MAX_ROWS: usize = 9;

/// One kind of node "Add a node" offers.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub id: &'static str,
    pub label: &'static str,
    /// Muted words after it ("one model, one job").
    pub hint: &'static str,
    pub section: &'static str,
    pub icon: IconName,
    pub color: NodeColor,
    /// Extra words the search matches.
    pub keywords: &'static str,
}

const fn item(
    id: &'static str,
    label: &'static str,
    hint: &'static str,
    section: &'static str,
    icon: IconName,
    color: NodeColor,
    keywords: &'static str,
) -> Item {
    Item { id, label, hint, section, icon, color, keywords }
}

pub const ITEMS: &[Item] = &[
    item("onTask", "On task", "", "START", IconName::Play, NodeColor::Green, "trigger prompt start"),
    item("onPrComment", "On PR comment", "", "START", IconName::GitPullRequest, NodeColor::Green, "trigger review github"),
    item("onPullRequest", "On PR", "", "START", IconName::GitPullRequest, NodeColor::Green, "trigger pull request open github"),
    item("onMerge", "On merge", "", "START", IconName::GitMerge, NodeColor::Green, "trigger merge branch git"),
    item("onIssue", "On issue", "", "START", IconName::CircleDot, NodeColor::Green, "trigger issue github"),
    item("onFileSave", "On file save", "", "START", IconName::FileText, NodeColor::Green, "trigger save watch"),
    item("onSchedule", "On schedule", "", "START", IconName::Clock, NodeColor::Green, "trigger time daily cron"),
    item("agent", "Agent", "one model, one job", "AGENTS", IconName::Sparkles, NodeColor::Indigo, "model llm worker"),
    item("teamLead", "Team lead", "delegates to agents", "AGENTS", IconName::Bot, NodeColor::Blue, "orchestrator lead flock"),
    item("team", "Team", "a lead and members", "AGENTS", IconName::Bot, NodeColor::Blue, "lead members swarm group"),
    item("check", "Check", "yes or no", "DECIDE", IconName::GitFork, NodeColor::Orange, "branch if condition judge"),
    item("parallel", "At the same time", "fan out lanes", "DECIDE", IconName::Columns2, NodeColor::Grey, "parallel lanes both"),
    item("waitForAll", "Wait for all", "join inputs", "DECIDE", IconName::GitMerge, NodeColor::Grey, "wait join merge"),
    item("loopUntil", "Loop until", "repeat rounds", "DECIDE", IconName::Repeat, NodeColor::Orange, "loop repeat rounds retry"),
    item("askMe", "Ask me", "wait for you", "DECIDE", IconName::Eye, NodeColor::Yellow, "approve approval human"),
    item("command", "Command", "", "DO", IconName::SquareTerminal, NodeColor::Grey, "shell run bash script"),
    item("runTests", "Run tests", "", "DO", IconName::FlaskConical, NodeColor::Grey, "test cargo"),
    item("build", "Build", "", "DO", IconName::Package, NodeColor::Grey, "compile check"),
    item("commit", "Commit", "", "DO", IconName::GitCommitHorizontal, NodeColor::Grey, "git commit push"),
    item("mcpTool", "MCP tool", "", "DO", IconName::LayoutGrid, NodeColor::Grey, "mcp server call slack linear"),
    item("report", "Report to you", "", "FINISH", IconName::Send, NodeColor::Yellow, "output summary chat"),
    item("pullRequest", "Open a pull request", "", "FINISH", IconName::GitPullRequest, NodeColor::Yellow, "pr github push"),
];

/// A fresh node of the item `id` (a team is made by the editor: it needs a
/// team definition beside it).
pub fn new_kind(id: &str) -> Option<NodeKind> {
    let agent = |role: &str, returns: &str| AgentNode {
        role: role.to_owned(),
        returns: Some(Returns { ty: PinType::Text, name: returns.to_owned() }),
        ..AgentNode::default()
    };
    Some(match id {
        "agent" => NodeKind::Agent(agent("Agent", "answer")),
        "teamLead" => NodeKind::TeamLead(agent("Team lead", "answer")),
        "check" => NodeKind::Branch { condition: Condition::Judge { question: String::new(), model: String::new() } },
        "parallel" => NodeKind::Parallel { lanes: 2 },
        "waitForAll" => NodeKind::WaitForAll { inputs: 2 },
        "loopUntil" => NodeKind::LoopUntil { condition: Condition::Passed, max_rounds: 5 },
        "askMe" => NodeKind::ask_me_first("Go on?"),
        "command" => NodeKind::RunCommand { title: "Command".to_owned(), command: String::new(), timeout_secs: None },
        "runTests" => NodeKind::RunTests { title: "Run tests".to_owned(), filter: None, command: None },
        "build" => NodeKind::Build { title: "Build".to_owned(), check_only: false },
        "commit" => NodeKind::Commit { message: CommitMessage::Written, push: false },
        "mcpTool" => NodeKind::McpTool { title: "MCP tool".to_owned(), server: String::new(), tool: String::new(), args: Map::new() },
        "onTask" => NodeKind::OnPrompt,
        "onPrComment" => NodeKind::OnPrComment { filter: PrCommentFilter::Mentions },
        "onPullRequest" => NodeKind::OnPullRequest { branch: None },
        "onMerge" => NodeKind::OnMerge { branch: None },
        "onIssue" => NodeKind::OnIssue { label: None },
        "onFileSave" => NodeKind::OnFileSave { pattern: "src/**".to_owned(), debounce_ms: 1000 },
        "onSchedule" => NodeKind::OnSchedule { schedule: Schedule::Daily { at: "09:00".to_owned() } },
        "report" => NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() }),
        "pullRequest" => NodeKind::OpenPullRequest { title: String::new(), draft: false },
        _ => return None,
    })
}

/// The first port of a new `kind` node that a wire from `from` (an output,
/// or an input when dragged backwards) can reach.
pub fn compatible_port(kind: &NodeKind, swarms: &BTreeMap<SwarmId, Swarm>, from: &Port) -> Option<Port> {
    ports::ports(kind, swarms).into_iter().find(|port| match from.dir {
        PortDir::In => ports::infer(port, from).is_some(),
        _ => ports::infer(from, port).is_some() && port.ty != PortType::Talk,
    })
}

/// Whether a drag from `from` let go on nothing offers a new `item`, as
/// 139811 draws the list: only what can take the pin, no Team (it comes from
/// Nodes, needing a definition beside it), and for a data pin no Command,
/// Run tests or Build (they're added from Nodes and wired after).
fn offered(item: &Item, from: &Port, swarms: &BTreeMap<SwarmId, Swarm>) -> bool {
    !(from.ty == PortType::Data && item.section == "DO")
        && new_kind(item.id).is_some_and(|kind| compatible_port(&kind, swarms, from).is_some())
}

/// What a new node of `id` does with a pin of type `ty` ("gets it as input").
fn takes_words(id: &str, ty: Option<PinType>) -> &'static str {
    match (id, ty) {
        ("agent" | "teamLead", Some(_)) => "gets it as input",
        ("check", Some(_)) => "ask yes or no about it",
        ("waitForAll", Some(_)) => "join with other results",
        ("loopUntil", Some(_)) => "check each round",
        ("askMe", Some(_)) => "show it to you",
        ("report", Some(_)) => "as part of the summary",
        ("pullRequest", Some(_)) => "as the changes",
        (_, None) => "runs next",
        _ => "",
    }
}

/// An item's glyph on its tinted tile (20px in the design).
pub fn item_tile(item: &Item, size: f32, t: &Tokens) -> AnyElement {
    let color = hue(item.color, t);
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(5.))
        .bg(with_alpha(color, 0x33))
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(item.icon).size(px(13.)).text_color(color))
        .into_any_element()
}

/// Items matching `query` (all, in order, for an empty one), keeping only those `allowed`.
pub fn filter(query: &str, allowed: &dyn Fn(&Item) -> bool) -> Vec<usize> {
    let haystacks: Vec<String> = ITEMS.iter().map(|item| format!("{} {} {}", item.label, item.hint, item.keywords)).collect();
    fuzzy::rank(query, haystacks.iter().map(String::as_str), false, usize::MAX).into_iter().filter(|&ix| allowed(&ITEMS[ix])).collect()
}

/// The drag a palette row starts; the canvas takes it on drop.
#[derive(Clone)]
pub struct PaletteDrag {
    pub kind: NodeKind,
    pub item: &'static str,
    pub label: SharedString,
}

impl Render for PaletteDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let item = ITEMS.iter().find(|item| item.id == self.item).copied().unwrap_or(ITEMS[4]);
        h_flex()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.flow.node_bg)
            .border_1()
            .border_color(t.flow.node_border)
            .shadow(vec![t.flow.node_shadow.clone()])
            .text_size(px(12.5))
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .child(item_tile(&item, 20., &t))
            .child(self.label.clone())
    }
}

#[derive(Clone, Debug)]
pub enum PaletteEvent {
    /// A row clicked (or Enter in the search): add it at the view's centre.
    Add(&'static str),
    /// A saved team's row: place a copy of it.
    AddTeam(String),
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
        Palette { search, shown: (0..ITEMS.len()).collect(), selected: None, rows: Rc::default(), _subscription: subscription }
    }

    /// Each shown row's centre in window px, from the last paint (automation drags).
    #[cfg(automation)]
    pub fn row_centers(&self) -> Vec<(&'static str, [f32; 2])> {
        self.rows.borrow().iter().map(|(id, bounds)| (*id, [f32::from(bounds.center().x), f32::from(bounds.center().y)])).collect()
    }
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let searching = !self.search.read(cx).value().trim().is_empty();
        self.rows.borrow_mut().clear();
        let mut list = v_flex().w_full().px(px(8.)).pb(px(8.)).gap(px(1.));
        let mut last_section = None;
        for (row, &ix) in self.shown.iter().enumerate() {
            let item = &ITEMS[ix];
            if !searching && last_section != Some(item.section) {
                last_section = Some(item.section);
                list = list.child(
                    div()
                        .px(px(8.))
                        .pt(px(10.))
                        .pb(px(3.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child(item.section),
                );
            }
            let hover = t.hover_bg;
            let id = item.id;
            let label = item.label;
            let kind = new_kind(id).or_else(|| (id == "team").then(|| NodeKind::Swarm { swarm: SwarmId::new("") }));
            list = list.child(
                h_flex()
                    .id(("flow-palette-item", ix))
                    .flex_none()
                    .h(px(ROW_H))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(self.selected == Some(row), |row| row.bg(t.hover_bg))
                    .hover(move |style| style.bg(hover))
                    .child(item_tile(item, 20., &t))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                    .when(!item.hint.is_empty(), |row| row.child(div().text_size(px(11.)).text_color(t.text_faint).child(item.hint)))
                    .when_some(kind, |row, kind| {
                        row.on_drag(PaletteDrag { kind, item: id, label: label.into() }, |drag, _, _, cx| cx.new(|_| drag.clone()))
                    })
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(PaletteEvent::Add(id))))
                    .relative()
                    .child({
                        let rows = self.rows.clone();
                        canvas(move |bounds, _, _| rows.borrow_mut().push((id, bounds)), |_, _, _, _| {}).absolute().size_full()
                    }),
            );
            // Teams saved for reuse, under Team.
            if id == "team" {
                let query = self.search.read(cx).value().trim().to_lowercase();
                for (n, team) in super::teams::list()
                    .into_iter()
                    .enumerate()
                    .filter(|(_, team)| query.is_empty() || team.name.to_lowercase().contains(&query))
                {
                    let name = team.name.clone();
                    let kind = NodeKind::Swarm { swarm: SwarmId::new(format!("saved:{name}")) };
                    let hover = t.hover_bg;
                    list = list.child(
                        h_flex()
                            .id(("flow-palette-team", n))
                            .flex_none()
                            .h(px(ROW_H))
                            .pl(px(36.))
                            .pr(px(8.))
                            .gap(px(8.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .child(div().text_size(px(12.5)).text_color(t.text).child(name.clone()))
                            .child(div().text_size(px(11.)).text_color(t.text_faint).child("saved team"))
                            .on_drag(PaletteDrag { kind, item: "team", label: name.clone().into() }, |drag, _, _, cx| {
                                cx.new(|_| drag.clone())
                            })
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(PaletteEvent::AddTeam(name.clone())))),
                    );
                }
            }
        }
        if self.shown.is_empty() {
            list = list.child(div().px(px(8.)).py(px(10.)).text_size(px(12.5)).text_color(t.text_muted).child("No node by that name"));
        }
        v_flex()
            .id("flow-palette")
            .size_full()
            .child(
                div().flex_none().p(px(8.)).pb(px(0.)).child(
                    h_flex()
                        .h(px(30.))
                        .px(px(9.))
                        .gap(px(7.))
                        .rounded(px(7.))
                        .bg(t.surface_subtle)
                        .border_1()
                        .border_color(t.border_subtle)
                        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_faint))
                        .child(div().flex_1().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
                        .child(div().font_family(t.mono_font.clone()).text_size(px(10.5)).text_color(t.text_faint).child("Space")),
                ),
            )
            .child(div().id("flow-palette-list").flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(t.text_muted)
                    .child("Drag onto the canvas, or drag from any pin to see what fits."),
            )
    }
}

// The search popup.

/// One row of the search popup.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// A new node of an item.
    New(&'static str),
    /// An input that's already on the canvas ("Reverser · pseudocode").
    Existing(PortRef),
    /// "Add a comment".
    Comment,
    /// "Paste".
    Paste,
}

#[derive(Clone, Debug)]
pub enum SearchEvent {
    Picked(Pick),
    Dismissed,
}

/// An existing input a dragged pin could go to: its node's colour, icon
/// and name, the row's label.
#[derive(Clone, Debug)]
pub struct Existing {
    pub port: PortRef,
    pub label: String,
    /// What it takes ("text", "in the summary").
    pub takes: String,
    pub color: NodeColor,
    pub icon: IconName,
}

struct Row {
    pick: Pick,
    label: SharedString,
    hint: SharedString,
    tile: Option<(IconName, NodeColor)>,
    /// Its keys as a binding writes them ("c", `secondary!("v")`).
    kbd: Option<&'static str>,
    section: Option<SharedString>,
}

/// "Add a node" at the pointer.
pub struct NodeSearch {
    search: Entity<InputState>,
    /// What the dragged pin gives (`None`: no drag, the whole list plus
    /// comment and paste).
    from: Option<Port>,
    from_label: String,
    /// C on a focused pin: "Connect pseudocode to…" the inputs already there.
    connect: bool,
    existing: Vec<Existing>,
    rows: Vec<Row>,
    selected: usize,
    /// Window position of its top left.
    pub at: Point<Pixels>,
    _subscription: Subscription,
}

impl EventEmitter<SearchEvent> for NodeSearch {}

impl Focusable for NodeSearch {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self.search.read(cx), cx)
    }
}

impl NodeSearch {
    /// `from`: the pin a drag let go of, with its name; `existing`: inputs
    /// elsewhere that take it (only those when `connect`, C on a focused
    /// pin, finds some); `swarms` for the ports of new kinds.
    pub fn new(
        at: Point<Pixels>,
        from: Option<(Port, String)>,
        existing: Vec<Existing>,
        connect: bool,
        swarms: BTreeMap<SwarmId, Swarm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pin = from.as_ref().and_then(|(port, _)| (port.ty == PortType::Data).then(|| port.pin.unwrap_or(PinType::Text)));
        let placeholder = match (&from, pin) {
            (Some((_, label)), _) if connect && !existing.is_empty() => format!("Connect {label} to…"),
            (Some(_), Some(ty)) => format!("Things that take {}", ty.word()),
            (Some(_), None) => "What runs next".to_owned(),
            (None, _) => "Add a node".to_owned(),
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscription = cx.subscribe(&search, move |this: &mut Self, search, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let query = search.read(cx).value().to_string();
                this.refilter(&query, &swarms);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.pick(cx),
            _ => {}
        });
        let (from, from_label) = match from {
            Some((port, label)) => (Some(port), label),
            None => (None, String::new()),
        };
        let mut this =
            NodeSearch { search, from, from_label, connect, existing, rows: Vec::new(), selected: 0, at, _subscription: subscription };
        this.rows = this.build_rows("", &BTreeMap::new());
        this
    }

    fn refilter(&mut self, query: &str, swarms: &BTreeMap<SwarmId, Swarm>) {
        self.rows = self.build_rows(query, swarms);
        self.selected = 0;
    }

    fn build_rows(&self, query: &str, swarms: &BTreeMap<SwarmId, Swarm>) -> Vec<Row> {
        let mut rows = Vec::new();
        let pin = self.from.as_ref().and_then(|port| (port.ty == PortType::Data).then(|| port.pin.unwrap_or(PinType::Text)));
        let fits = |item: &Item| self.from.as_ref().is_none_or(|port| offered(item, port, swarms));
        let mut shown = filter(query, &fits);
        // The canvas's own menu opens on what flows add most (agents, then
        // decisions…); the starts a flow already has come last.
        if self.from.is_none() && query.trim().is_empty() {
            shown.sort_by_key(|&ix| ITEMS[ix].section == "START");
        }
        let mut section: Option<&'static str> = None;
        let header = match (&self.from, pin) {
            (Some(_), Some(ty)) => Some(format!("GIVES {} · {}", ty.word().to_uppercase(), self.from_label)),
            (Some(_), None) => Some(format!("AFTER {}", self.from_label.to_uppercase())),
            (None, _) => None,
        };
        for (n, ix) in shown.into_iter().enumerate() {
            let item = &ITEMS[ix];
            let label = if self.from.is_some() && item.id == "agent" { "New agent" } else { item.label };
            let (hint, row_section) = match &self.from {
                Some(_) => (takes_words(item.id, pin), (n == 0).then(|| header.clone()).flatten().map(SharedString::from)),
                None => {
                    let heading = (section != Some(item.section) && query.trim().is_empty()).then(|| SharedString::from(item.section));
                    section = Some(item.section);
                    (item.hint, heading)
                }
            };
            rows.push(Row {
                pick: Pick::New(item.id),
                label: label.into(),
                hint: hint.into(),
                tile: Some((item.icon, item.color)),
                kbd: None,
                section: row_section,
            });
        }
        if self.from.is_some() {
            let query = query.trim().to_lowercase();
            let existing = self.existing.iter().filter(|existing| query.is_empty() || existing.label.to_lowercase().contains(&query));
            // C on a focused pin: only the inputs already there, with what each takes.
            if self.connect && !self.existing.is_empty() {
                return existing
                    .map(|existing| Row {
                        pick: Pick::Existing(existing.port.clone()),
                        label: existing.label.clone().into(),
                        hint: existing.takes.clone().into(),
                        tile: Some((existing.icon, existing.color)),
                        kbd: None,
                        section: None,
                    })
                    .collect();
            }
            for existing in existing {
                rows.push(Row {
                    pick: Pick::Existing(existing.port.clone()),
                    label: existing.label.clone().into(),
                    hint: "existing input".into(),
                    tile: Some((existing.icon, existing.color)),
                    kbd: None,
                    section: rows.is_empty().then(|| header.clone()).flatten().map(SharedString::from),
                });
            }
            // The design lists new nodes, then inputs already there, then the endings.
            rows.sort_by_key(|row| match &row.pick {
                Pick::New("agent") => 0,
                Pick::New("check") => 1,
                Pick::Existing(_) => 2,
                _ => 3,
            });
            if let Some(first) = rows.first_mut()
                && first.section.is_none()
            {
                first.section = header.map(SharedString::from);
            }
            for row in rows.iter_mut().skip(1) {
                row.section = None;
            }
        } else {
            rows.push(Row {
                pick: Pick::Comment,
                label: "Add a comment".into(),
                hint: "".into(),
                tile: Some((IconName::FileText, NodeColor::Grey)),
                kbd: Some("c"),
                section: Some("".into()),
            });
            rows.push(Row {
                pick: Pick::Paste,
                label: "Paste".into(),
                hint: "".into(),
                tile: Some((IconName::Copy, NodeColor::Grey)),
                kbd: Some(crate::actions::secondary!("v")),
                section: None,
            });
        }
        rows
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        match self.rows.get(self.selected) {
            Some(row) => cx.emit(SearchEvent::Picked(row.pick.clone())),
            None => cx.emit(SearchEvent::Dismissed),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(SearchEvent::Dismissed),
            "down" => self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1)),
            "up" => self.selected = self.selected.saturating_sub(1),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for NodeSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let mut out: Vec<AnyElement> = Vec::new();
            if let Some(section) = &row.section {
                if section.is_empty() {
                    out.push(div().h(px(9.)).flex().items_center().child(div().w_full().h(px(1.)).bg(t.surface_active)).into_any_element());
                } else {
                    out.push(
                        div()
                            .px(px(1.))
                            .pt(px(1.))
                            .pb(px(1.))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .child(section.clone())
                            .into_any_element(),
                    );
                }
            }
            let pick = row.pick.clone();
            let hover = t.surface_hover;
            out.push(
                h_flex()
                    .id(("flow-search-row", ix))
                    .flex_none()
                    .h(px(POP_ROW_H))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(ix == self.selected, |row| row.bg(t.surface_active))
                    .hover(move |style| style.bg(hover))
                    .children(row.tile.map(|(icon, color)| {
                        div()
                            .flex_none()
                            .size(px(20.))
                            .rounded(px(5.))
                            .bg(with_alpha(hue(color, &t), 0x33))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(13.)).text_color(hue(color, &t)))
                    }))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(row.label.clone()))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(row.hint.clone()))
                    .children(row.kbd.map(|keys| {
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(crate::actions::keys_name(keys))
                    }))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(SearchEvent::Picked(pick.clone()))))
                    .into_any_element(),
            );
            (matches!(row.pick, Pick::Comment | Pick::Paste), out)
        });
        // Add a comment and Paste stay in view under the scrolling list.
        let (mut list, mut pinned) = (v_flex().gap(px(1.)), v_flex().flex_none().gap(px(1.)));
        for (pin, elements) in rows {
            if pin {
                pinned = pinned.children(elements);
            } else {
                list = list.children(elements);
            }
        }
        if self.rows.is_empty() {
            list = list.child(div().px(px(8.)).py(px(8.)).text_size(px(12.5)).text_color(t.text_muted).child("Nothing here takes that"));
        }
        // Beside the pointer, a little above it (C on a pin: right of the
        // pin, level with it), kept inside the window (`at` is in window
        // coordinates; the editor sits below the top bar).
        let offset = if self.connect { point(px(80.), px(-55.)) } else { point(px(12.), px(-96.)) };
        // The canvas's menu shows about five kinds above the pinned rows, as the design's.
        let max_rows = if self.from.is_none() { 5 } else { POP_MAX_ROWS };
        deferred(
            anchored().position(self.at + offset).snap_to_window_with_margin(px(8.)).child(
                v_flex()
                    .id("flow-node-search")
                    .w(px(POP_W))
                    .p(px(6.))
                    .gap(px(1.))
                    .rounded(px(12.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.border_default)
                    .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
                    .font_family(t.ui_font.clone())
                    .occlude()
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(SearchEvent::Dismissed)))
                    .child(
                        h_flex()
                            .flex_none()
                            .h(px(30.))
                            .px(px(9.))
                            .gap(px(7.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_faint))
                            .child(div().flex_1().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5)))),
                    )
                    .child(
                        div()
                            .id("flow-node-search-list")
                            .pt(px(1.))
                            .overflow_y_scroll()
                            .max_h(px(max_rows as f32 * (POP_ROW_H + 1.) + 40.))
                            .child(list),
                    )
                    .children((!self.rows.is_empty() && self.from.is_none()).then_some(pinned)),
            ),
        )
        .with_priority(2)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn every_item_but_a_team_makes_a_node_and_new_agents_return_text() {
        for item in ITEMS {
            assert_eq!(new_kind(item.id).is_some(), item.id != "team", "{}", item.id);
        }
        let Some(NodeKind::Agent(agent)) = new_kind("agent") else { panic!("an agent") };
        assert_eq!(agent.returns.map(|returns| (returns.ty, returns.name)), Some((PinType::Text, "answer".to_owned())));
    }

    #[test]
    fn a_text_pin_offers_what_takes_text_and_a_then_pin_what_runs() {
        let text = ports::ports(&NodeKind::OnPrompt, &BTreeMap::new()).into_iter().find(|port| port.id.as_str() == "task").unwrap();
        let check = new_kind("check").unwrap();
        // A trigger's request hands work: agents take it, a Check doesn't.
        assert!(compatible_port(&new_kind("agent").unwrap(), &BTreeMap::new(), &text).is_some());
        assert!(compatible_port(&check, &BTreeMap::new(), &text).is_none());
        let result =
            ports::ports(&new_kind("agent").unwrap(), &BTreeMap::new()).into_iter().find(|port| port.id.as_str() == "result").unwrap();
        assert!(compatible_port(&check, &BTreeMap::new(), &result).is_some_and(|port| port.id.as_str() == "value"));
        assert_eq!(takes_words("check", Some(PinType::Text)), "ask yes or no about it");
    }

    #[test]
    fn a_text_pin_dragged_onto_nothing_offers_the_designs_list() {
        let agent = new_kind("agent").unwrap();
        let pin = |id: &str| ports::ports(&agent, &BTreeMap::new()).into_iter().find(|port| port.id.as_str() == id).unwrap();
        let offers = |from: &Port| -> Vec<&'static str> {
            ITEMS.iter().filter(|item| offered(item, from, &BTreeMap::new())).map(|item| item.id).collect()
        };
        let text = offers(&pin("result"));
        for id in ["agent", "check", "askMe", "report"] {
            assert!(text.contains(&id), "{id} in {text:?}");
        }
        for id in ["team", "command", "runTests", "build"] {
            assert!(!text.contains(&id), "{id} in {text:?}");
        }
        // After a then pin anything can run next, a team still from Nodes.
        let then = offers(&pin("then"));
        assert!(then.contains(&"command") && !then.contains(&"team"), "{then:?}");
    }
}
