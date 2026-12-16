//! A function document (frames A3, A4, A5): one function of a binary as C,
//! as assembly or as its graph. The chrome over it: the breadcrumb
//! (binary › section › function, and the instruction in Assembly) with the
//! Ask chip, and the header: the name, the engine's own name when a saved
//! one replaced it, how complete the C is, where the function lies and its
//! size ("0x10001a10 – 0x10001b72 · 354 bytes · 17 blocks"), and the
//! C / Assembly / Graph switch.

use std::rc::Rc;

use dove_binary::wire::{
    self, BinaryRef,
    blocks::{self, GraphCount},
    instructions::{FunctionAt, FunctionExtent},
    overview::{self, Segment},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Crumb, Document, DocumentId, DocumentView, Kind};
use crate::{
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent, Shown, Stop},
    pages::binary::{
        AssemblyView, CodeView,
        code::{CodeState, CodeSummary},
        graph::GraphView,
    },
    theme::{Tokens, tokens, with_alpha},
};

pub const KIND: Kind = Kind { name: "function", open };

fn open(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let address = id.function_address()?;
    let doc = cx.new(|cx| FunctionDocument::new(session.clone(), id.binary, address, Mode::C, cx));
    Some(Rc::new(doc))
}

/// What a function document shows of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    C,
    Assembly,
    Graph,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::C, Mode::Assembly, Mode::Graph];

    pub fn label(self) -> &'static str {
        match self {
            Mode::C => "C",
            Mode::Assembly => "Assembly",
            Mode::Graph => "Graph",
        }
    }

    fn icon(self) -> (IconName, f32) {
        match self {
            Mode::C => (IconName::Braces, 10.4),
            Mode::Assembly => (IconName::Cpu, 13.),
            Mode::Graph => (IconName::Workflow, 13.),
        }
    }
}

pub struct FunctionDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    /// The function's start.
    address: u64,
    mode: Mode,
    /// The name the function had where it was opened from, until the C
    /// names it.
    opened_as: Option<SharedString>,
    code: Entity<CodeView>,
    assembly: Option<Entity<AssemblyView>>,
    graph: Option<Entity<GraphView>>,
    extent: Option<FunctionExtent>,
    count: Option<GraphCount>,
    section: Option<SharedString>,
    /// The facts were asked for (once the binary is ready).
    fetching: bool,
    /// The C beside the function's graph, following it (frame A5): its
    /// sync bar stands for the breadcrumb and the header.
    linked: bool,
    focus_handle: FocusHandle,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl FunctionDocument {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, address: u64, mode: Mode, cx: &mut Context<Self>) -> Self {
        let code = cx.new(|cx| CodeView::for_function(session.clone(), key, address, cx));
        let opened_as = session
            .read(cx)
            .get(key)
            .and_then(|binary| binary.place.as_ref().filter(|place| place.function == Some(address))?.name.clone());
        let learn = crate::binary::learn::Learn::of(&session, cx);
        let subscriptions = vec![
            cx.observe(&code, |_, _, cx| cx.notify()),
            // The tab's pink pencil and the header's former name follow what was learned.
            cx.observe(&learn, |_, _, cx| cx.notify()),
            cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| match *event {
                SessionEvent::Ready(at) if at == key => this.fetch(cx),
                SessionEvent::Selected(at) | SessionEvent::Navigated(at) if at == key => cx.notify(),
                _ => {}
            }),
        ];
        let mut this = Self {
            session,
            key,
            address,
            mode: Mode::C,
            opened_as,
            code,
            assembly: None,
            graph: None,
            extent: None,
            count: None,
            section: None,
            fetching: false,
            linked: false,
            focus_handle: cx.focus_handle(),
            _tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.set_mode(mode, cx);
        this.fetch(cx);
        this
    }

    /// Follow the graph beside it (or stop): no header of its own then.
    pub fn set_linked(&mut self, linked: bool, cx: &mut Context<Self>) {
        if self.linked != linked {
            self.linked = linked;
            cx.notify();
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn key(&self) -> BinaryKey {
        self.key
    }

    pub fn address(&self) -> u64 {
        self.address
    }

    pub fn code(&self) -> &Entity<CodeView> {
        &self.code
    }

    /// The assembly, once the document showed it.
    pub fn assembly(&self) -> Option<&Entity<AssemblyView>> {
        self.assembly.as_ref()
    }

    pub fn graph(&self) -> Option<&Entity<GraphView>> {
        self.graph.as_ref()
    }

    /// Whether the focus is in the document (its C, assembly or graph).
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// The focus of the view the document shows: focused after a switch,
    /// its keys (F8, Tab, N…) work, as the hidden view's focus went with it.
    pub fn shown_focus(&self, cx: &App) -> Option<FocusHandle> {
        match self.mode {
            Mode::C => Some(self.code.focus_handle(cx)),
            Mode::Assembly => self.assembly.as_ref().map(|view| view.focus_handle(cx)),
            Mode::Graph => self.graph.as_ref().map(|view| view.focus_handle(cx)),
        }
    }

    /// Show the function as `mode`.
    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let (session, key, address) = (self.session.clone(), self.key, self.address);
        match mode {
            Mode::C => {}
            Mode::Assembly if self.assembly.is_none() => {
                let code = self.code.clone();
                let view = cx.new(|cx| AssemblyView::for_function(session, key, address, code, cx));
                self._subscriptions.push(cx.observe(&view, |_, _, cx| cx.notify()));
                self.assembly = Some(view);
            }
            Mode::Graph if self.graph.is_none() => {
                let view = cx.new(|cx| GraphView::new(session, key, address, cx));
                self._subscriptions.push(cx.observe(&view, |_, _, cx| cx.notify()));
                self.graph = Some(view);
            }
            Mode::Assembly | Mode::Graph => {}
        }
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    /// Where the function lies, how many blocks it has, and the section
    /// holding it: asked for once the binary is ready.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        if self.fetching {
            return;
        }
        let Some((client, id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        self.fetching = true;
        // The ⋯ menu's diagnostic count is there when it opens.
        crate::pages::binary::menu::warm(&self.session, self.key, self.address, cx);
        let address = self.address;
        let reference = BinaryRef::Id(id.clone());
        let extent_args = FunctionAt { binary: reference.clone(), address }.arguments();
        let (extent_client, count_client) = (client.clone(), client.clone());
        self._tasks.push(cx.spawn(async move |this, cx| {
            let reply = extent_client.call("function_at", extent_args).await;
            let extent = reply.ok().as_ref().and_then(FunctionExtent::parse);
            let _ = this.update(cx, |this, cx| {
                this.extent = extent;
                cx.notify();
            });
        }));
        let count_args = blocks::arguments(&reference, address);
        self._tasks.push(cx.spawn(async move |this, cx| {
            let reply = count_client.call("analyze_function", count_args).await;
            let count = reply.ok().as_ref().and_then(|reply| GraphCount::parse(reply).ok());
            let _ = this.update(cx, |this, cx| {
                this.count = count;
                cx.notify();
            });
        }));
        self._tasks.push(cx.spawn(async move |this, cx| {
            let reply = client.call("inspect_artifact", overview::inspect_arguments(&id, 0)).await;
            let segments = reply.ok().and_then(|reply| overview::Summary::parse(&reply).ok()).map(|summary| summary.segments);
            let _ = this.update(cx, |this, cx| {
                this.section = segments.as_deref().and_then(|segments| section_of(segments, address));
                cx.notify();
            });
        }));
    }

    fn summary(&self, cx: &App) -> Option<CodeSummary> {
        self.code.read(cx).summary()
    }

    /// The address the session has selected in this function.
    fn selected(&self, cx: &App) -> Option<u64> {
        let binary = self.session.read(cx).get(self.key)?;
        binary.place.as_ref().filter(|place| place.function == Some(self.address))?.address
    }

    fn name(&self, cx: &App) -> SharedString {
        // An agent's rename waiting for you names it already, even when
        // its C was read before the rename (C4's tab).
        let renamed = crate::binary::learn::existing(&self.session, cx)
            .and_then(|learn| learn.read(cx).renamed(self.key, &crate::binary::learn::Token::Function(self.address)))
            .map(|renamed| renamed.new);
        renamed
            .or_else(|| self.summary(cx).and_then(|summary| summary.name))
            .or_else(|| self.opened_as.clone())
            .unwrap_or_else(|| format!("sub_{:x}", self.address).into())
    }

    fn render_header(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let summary = self.summary(cx);
        let learned =
            crate::binary::learn::existing(&self.session, cx).and_then(|learn| learn.read(cx).original_name(self.key, self.address));
        let alias = learned.or_else(|| summary.as_ref().and_then(|summary| summary.original.clone())).filter(|_| self.mode != Mode::Graph);
        let state = summary.as_ref().map_or(CodeState::Decompiling, |summary| summary.state);
        let facts = match self.mode {
            Mode::Graph => {
                let graph = self.graph.as_ref().map(|graph| graph.read(cx));
                let selected = graph.and_then(|graph| graph.selected_blocks());
                let blocks = graph.and_then(|graph| graph.block_count()).or(self.count.as_ref().map(|count| count.blocks));
                graph_facts(blocks, selected)
            }
            // State 06: a partial function says what the C leaves out.
            _ => match summary.as_ref().map_or(0, |summary| summary.unmodeled) {
                0 => {
                    code_facts(self.extent.as_ref().map(|extent| (extent.start, extent.end)), self.count.as_ref().map(|count| count.blocks))
                }
                1 => Some("1 instruction not modeled".to_owned()),
                n => Some(format!("{n} instructions not modeled")),
            },
        };
        h_flex()
            .id("binary-function-header")
            .flex_none()
            .w_full()
            .h(px(40.))
            .gap(px(9.))
            .pl(px(16.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(self.name(cx)))
            .children(
                alias.map(|alias| {
                    div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_faint).child(alias)
                }),
            )
            .child(state_chip(state, t))
            .when_some(facts, |row, facts| {
                row.child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(11.5)).text_color(t.text_muted).child(facts))
            })
            .child(div().flex_1())
            .child(self.render_switch(t, cx))
    }

    /// C · Assembly · Graph (frame A3's view switch).
    fn render_switch(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let items = Mode::ALL.into_iter().map(|mode| {
            let on = mode == self.mode;
            let (icon, size) = mode.icon();
            h_flex()
                .id(("binary-mode", mode as usize))
                .gap(px(5.))
                .pl(px(8.))
                .pr(px(9.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .role(accesskit::Role::Tab)
                .aria_label(mode.label())
                .aria_selected(on)
                .when(on, |item| item.bg(t.veil(0x1c)))
                .when(!on, |item| item.hover(|item| item.bg(t.veil(0x0f))))
                .child(div().flex().items_center().justify_center().size(px(13.)).child(Icon::new(icon).size(px(size)).text_color(if on {
                    t.text
                } else {
                    t.text_muted
                })))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(if on { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                        .text_color(if on { t.text } else { t.text_secondary })
                        .child(mode.label()),
                )
                // Through the view: the graph splits its C beside it.
                .on_click(cx.listener(move |this, _, window, cx| {
                    let workspace = this.session.read(cx).workspace().clone();
                    let me = cx.entity();
                    // After this update: the workspace updates the document.
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| workspace.binary_set_mode(&me, mode, window, cx));
                    });
                }))
        });
        h_flex().flex_none().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.veil(0x0d)).children(items)
    }
}

/// The section `address` lies in.
fn section_of(segments: &[Segment], address: u64) -> Option<SharedString> {
    segments
        .iter()
        .find(|segment| segment.address.is_some_and(|start| (start..start + segment.memory_size.max(segment.file_size)).contains(&address)))
        .map(|segment| wire::text::label(&segment.name).into())
}

/// "0x10001a10 – 0x10001b72 · 354 bytes · 17 blocks", as far as known.
fn code_facts(extent: Option<(u64, u64)>, blocks: Option<usize>) -> Option<String> {
    let mut words = Vec::new();
    if let Some((start, end)) = extent {
        words.push(format!("{} \u{2013} {}", wire::hex(start), wire::hex(end)));
        words.push(format!("{} bytes", end - start));
    }
    words.extend(blocks.map(block_count));
    (!words.is_empty()).then(|| words.join(" · "))
}

/// "1 block", "17 blocks".
fn block_count(blocks: usize) -> String {
    match blocks {
        1 => "1 block".to_owned(),
        blocks => format!("{blocks} blocks"),
    }
}

/// "17 blocks · 1 selected" (Graph).
fn graph_facts(blocks: Option<usize>, selected: Option<usize>) -> Option<String> {
    let blocks = blocks?;
    Some(match selected {
        Some(selected) => format!("{} · {selected} selected", block_count(blocks)),
        None => block_count(blocks),
    })
}

/// How complete the C is: Complete, Partial, Decompiling, Failed.
fn state_chip(state: CodeState, t: &Tokens) -> Div {
    let (label, color) = match state {
        CodeState::Complete => ("Complete", t.green),
        CodeState::Partial => ("Partial", t.yellow),
        CodeState::Decompiling => ("Decompiling", t.text_muted),
        CodeState::Failed => ("Failed", t.red),
    };
    h_flex()
        .flex_none()
        .gap(px(5.))
        .pl(px(6.))
        .pr(px(7.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(color, 0x24))
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(color).child(label))
}

/// The view it shows (its C, assembly or graph) takes the focus given the
/// document: its keys are that view's.
impl Focusable for FunctionDocument {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.shown_focus(cx).unwrap_or_else(|| self.focus_handle.clone())
    }
}

impl Document for FunctionDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId::function(self.key, self.address)
    }

    fn changed(&self, cx: &App) -> bool {
        crate::binary::learn::existing(&self.session, cx).is_some_and(|learn| learn.read(cx).changed_by_agent(self.key, self.address))
    }

    fn icon(&self, _: &App) -> IconName {
        match self.mode {
            Mode::Graph => IconName::Workflow,
            Mode::C if self.linked => IconName::Braces,
            Mode::C | Mode::Assembly => IconName::SquareFunction,
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        self.name(cx)
    }

    fn crumbs(&self, cx: &App) -> Vec<Crumb> {
        let mut crumbs: Vec<Crumb> = self.section.clone().map(Crumb::text).into_iter().collect();
        crumbs.push(Crumb::text(self.name(cx)));
        if self.mode == Mode::Assembly
            && let Some(address) = self.selected(cx)
        {
            crumbs.push(Crumb::mono(wire::hex(address)));
        }
        crumbs
    }

    fn breadcrumb(&self, _: &App) -> bool {
        self.mode != Mode::Graph
    }

    fn ask(&self, _: &App) -> Option<SharedString> {
        Some(match self.mode {
            Mode::Assembly => "Ask about this instruction".into(),
            Mode::C | Mode::Graph => "Ask about this function".into(),
        })
    }

    fn ask_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(crate::binary::AskAboutFunction), cx);
    }

    fn stop(&self, cx: &App) -> Stop {
        Stop::Place(Place { function: Some(self.address), address: self.selected(cx).or(Some(self.address)), name: Some(self.name(cx)) })
    }

    fn shown(&self, cx: &App) -> Shown {
        let selected = self.selected(cx);
        let offset = match &self.assembly {
            Some(assembly) => selected.and_then(|address| assembly.read(cx).file_offset(address)),
            None => None,
        };
        let line = self.code.read(cx).selected_line();
        let mut status: Vec<SharedString> = Vec::new();
        match self.mode {
            Mode::C => {
                status.extend(line.map(|line| SharedString::from(format!("Line {line}"))));
                status.push(wire::hex(selected.unwrap_or(self.address)).into());
            }
            Mode::Assembly => match self.assembly.as_ref().and_then(|assembly| assembly.read(cx).status_words(cx)) {
                Some(words) => status.extend(words),
                None => {
                    status.push(wire::hex(selected.unwrap_or(self.address)).into());
                    status.extend(offset.map(|offset| SharedString::from(format!("file {}", wire::hex(offset)))));
                }
            },
            Mode::Graph => match self.graph.as_ref().and_then(|graph| graph.read(cx).status()) {
                Some(words) => status.push(words),
                None => status.push(wire::hex(self.address).into()),
            },
        }
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: self.name(cx),
            mode: Some(self.mode.label()),
            line,
            file_offset: offset,
            status,
            convention: self.summary(cx).and_then(|summary| summary.convention).map(|name| crate::binary::convention_label(&name)),
            whole: false,
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.linked {
            return None;
        }
        let t = tokens(cx);
        Some(self.render_header(&t, cx).into_any_element())
    }

    /// The ⋯ menu (state 22).
    fn menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Vec<crate::kit::MenuItem>> {
        Some(crate::pages::binary::menu::function_menu(&self.session, self.key, self.address, window, cx))
    }

    /// The copy beside it reads the C: the graph's other half (frame A5).
    fn split(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Entity<Self>> {
        let mode = if self.mode == Mode::Graph { Mode::C } else { self.mode };
        let (session, key, address) = (self.session.clone(), self.key, self.address);
        Some(cx.new(|cx| FunctionDocument::new(session, key, address, mode, cx)))
    }
}

impl Render for FunctionDocument {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let body: AnyView = match (self.mode, &self.assembly, &self.graph) {
            (Mode::Assembly, Some(assembly), _) => assembly.clone().into(),
            (Mode::Graph, _, Some(graph)) => graph.clone().into(),
            _ => self.code.clone().into(),
        };
        div().id("binary-function").track_focus(&self.focus_handle).size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_header_says_where_the_function_lies_and_how_big_it_is() {
        assert_eq!(
            code_facts(Some((0x10001a10, 0x10001b72)), Some(17)).as_deref(),
            Some("0x10001a10 \u{2013} 0x10001b72 · 354 bytes · 17 blocks")
        );
        assert_eq!(code_facts(None, Some(3)).as_deref(), Some("3 blocks"), "only what is known");
        assert_eq!(code_facts(None, Some(1)).as_deref(), Some("1 block"));
        assert_eq!(code_facts(None, None), None);
        assert_eq!(graph_facts(Some(17), Some(1)).as_deref(), Some("17 blocks · 1 selected"));
        assert_eq!(graph_facts(None, Some(1)), None);
    }

    #[test]
    fn a_function_lies_in_the_section_holding_its_start() {
        let text = Segment { name: ".text".into(), address: Some(0x10001000), memory_size: 0x25000, ..Segment::default() };
        let data = Segment { name: ".data".into(), address: Some(0x1003d000), memory_size: 0x3000, ..Segment::default() };
        assert_eq!(section_of(&[text.clone(), data.clone()], 0x10001a10).as_deref(), Some(".text"));
        assert_eq!(section_of(&[text, data], 0x150000000), None);
    }
}
