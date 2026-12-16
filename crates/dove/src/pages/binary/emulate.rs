//! The Emulate tab (frame C2): run one function in Dove's emulator with
//! arguments you give, its calls outside the file answered by stubs, and
//! see what it returned, why it stopped, the calls it made and what it
//! wrote. The last run shows on the function's C: a bar over it ("Last
//! run: lines that ran are marked"), green bars on the lines that ran and
//! badges at their ends (how a condition went, what a call gave, what the
//! function returned), and the status bar's "Emulator · returned 3".
//!
//! Each function keeps its own inputs and last run while the binary is
//! open. Agents' runs show in their chat; this tab is the user's own.
//!
//! Open it with [`EmulateFunction`] (the function in front) or [`open`]; a
//! packed program's Overview runs its entry with
//! [`run_entry_until_new_code`].

mod form;
mod lines;

use std::{collections::HashMap, time::Instant};

use dove_binary::wire::{
    BinaryRef,
    calls::{CallDirection, CallPage},
    emulate::{
        ArgKind, EmulateRequest, Run, StopReason, Stub, StubReturn, TRACE, UnknownCalls, Unpacking, Until, parse_number, signed_or_hex,
    },
    hex,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::{
    form::Param,
    lines::{Badge, line_runs},
};
use super::{
    bottom::{self, Tool},
    code::{CodeEvent, CodeView, Decoration, Source, fetch},
    document::{ContextBar, DocumentPanel, function::FunctionDocument},
    sidebar::dropdown::{self, Item},
};
use crate::{
    binary::session::{BinaryKey, BinarySession, SessionEvent},
    kit,
    theme::{Tokens, tokens, with_alpha},
};

actions!(
    binary,
    [
        /// Open the Emulate tab for the function in front.
        EmulateFunction
    ]
);

/// The bottom panel's height while the Emulate tab shows (frame C2).
const PANEL_HEIGHT: f32 = 280.;

/// Every function's Emulate tab, per project: each keeps its inputs and
/// last run while its binary is open.
#[derive(Default)]
struct Tabs(HashMap<(EntityId, BinaryKey, u64), Entity<EmulateView>>);

impl Global for Tabs {}

/// The Emulate tab of `function` in `key`: the one it had, or a new one.
fn tab(session: &Entity<BinarySession>, key: BinaryKey, function: u64, window: &mut Window, cx: &mut App) -> Entity<EmulateView> {
    let id = (session.entity_id(), key, function);
    if let Some(view) = cx.default_global::<Tabs>().0.get(&id) {
        return view.clone();
    }
    let view = cx.new(|cx| EmulateView::new(session.clone(), key, function, window, cx));
    cx.global_mut::<Tabs>().0.insert(id, view.clone());
    view
}

/// Show the Emulate tab of `function` in `key`, in the bottom panel.
pub fn open(session: &Entity<BinarySession>, key: BinaryKey, function: u64, window: &mut Window, cx: &mut App) -> Entity<EmulateView> {
    let view = tab(session, key, function, window, cx);
    bottom::show_tool(session, Tool::Emulate, Some(view.clone().into()), window, cx);
    bottom::set_height(session, px(PANEL_HEIGHT), window, cx);
    view.update(cx, |view, cx| view.attach(window, cx));
    view
}

/// [`EmulateFunction`]: the Emulate tab of the function document in front.
/// The workspace dispatches it while it is being updated: the tab opens
/// right after.
pub fn open_for_active(session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    window.defer(cx, move |window, cx| {
        let Some(panel) = super::active_document(&session, cx) else {
            return;
        };
        let id = panel.read(cx).id(cx);
        if let Some(function) = id.function_address() {
            open(&session, id.binary, function, window, cx);
        }
    });
}

/// A packed program's Overview (state 5): run the entry until it runs code
/// it wrote itself, every call outside the file answered with 0; the tab
/// says where, or why it stopped first.
pub fn run_entry_until_new_code(session: &Entity<BinarySession>, key: BinaryKey, entry: u64, window: &mut Window, cx: &mut App) {
    let view = open(session, key, entry, window, cx);
    view.update(cx, |view, cx| view.run(Mode::Unpacking, cx));
}

/// What a run is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Run to the end.
    Whole,
    /// Run until an address.
    Until(u64),
    /// From the entry, until it runs code it wrote.
    Unpacking,
}

/// One argument row: its parameter, the kind it is given as and its field.
struct Arg {
    param: Param,
    kind: ArgKind,
    input: Entity<InputState>,
    error: Option<SharedString>,
}

/// The last run, as it shows.
struct LastRun {
    run: Run,
    elapsed: std::time::Duration,
    mode: Mode,
}

enum State {
    Idle,
    Running,
    Failed(SharedString),
    Done(Box<LastRun>),
}

pub struct EmulateView {
    session: Entity<BinarySession>,
    key: BinaryKey,
    function: u64,
    focus_handle: FocusHandle,
    /// None until the function's C names its parameters.
    args: Option<Vec<Arg>>,
    stubs: Vec<Stub>,
    /// The imports the function calls were asked for (they start as stubs
    /// that return 0).
    stubs_seeded: bool,
    unknown: UnknownCalls,
    /// The "Run until…" field, while it shows.
    until: Option<Entity<InputState>>,
    state: State,
    /// The C views the last run decorates, and their subscriptions.
    decorated: HashMap<EntityId, (WeakEntity<CodeView>, Subscription)>,
    bar: Entity<RunBar>,
    /// The status bar shows this tab's words.
    status_shown: bool,
    menu: dropdown::Open,
    task: Option<Task<()>>,
    seed_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EmulateView {
    fn new(session: Entity<BinarySession>, key: BinaryKey, function: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe_in(&session, window, |this, session, event: &SessionEvent, window, cx| match *event {
            SessionEvent::Closed(key) if key == this.key => {
                let id = (session.entity_id(), this.key, this.function);
                cx.global_mut::<Tabs>().0.remove(&id);
            }
            // A document of the function may have opened: show the run there.
            SessionEvent::Navigated(key) | SessionEvent::Activated(key) if key == this.key => this.attach(window, cx),
            _ => {}
        })];
        let weak = cx.weak_entity();
        let bar = cx.new(|_| RunBar { owner: weak, words: None });
        Self {
            session,
            key,
            function,
            focus_handle: cx.focus_handle(),
            args: None,
            stubs: Vec::new(),
            stubs_seeded: false,
            unknown: UnknownCalls::Stop,
            until: None,
            state: State::Idle,
            decorated: HashMap::new(),
            bar,
            status_shown: false,
            menu: None,
            task: None,
            seed_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// The C views of the function's open documents.
    fn code_views(&self, cx: &App) -> Vec<(Entity<DocumentPanel>, Entity<CodeView>)> {
        super::documents(&self.session, cx)
            .into_iter()
            .filter_map(|panel| {
                let id = panel.read(cx).id(cx);
                if id.binary != self.key || id.function_address() != Some(self.function) {
                    return None;
                }
                let document = panel.read(cx).document().view().downcast::<FunctionDocument>().ok()?;
                let code = document.read(cx).code().clone();
                Some((panel, code))
            })
            .collect()
    }

    /// Follow the function's open documents: read its parameters from the
    /// C, and show the last run on it.
    fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.seed_stubs(cx);
        for (_, code) in self.code_views(cx) {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.decorated.entry(code.entity_id()) {
                let subscription = cx.subscribe_in(&code, window, |this, code, event: &CodeEvent, window, cx| {
                    if *event == CodeEvent::Loaded {
                        this.read_params(code, window, cx);
                        this.decorate(cx);
                    }
                });
                entry.insert((code.downgrade(), subscription));
            }
            self.read_params(&code, window, cx);
        }
        self.decorate(cx);
    }

    /// The argument rows, from the C's first line, once.
    fn read_params(&mut self, code: &Entity<CodeView>, window: &mut Window, cx: &mut Context<Self>) {
        if self.args.is_some() {
            return;
        }
        let Some(params) = form::signature(code.read(cx).lines()) else {
            return;
        };
        let args: Vec<Arg> = params
            .into_iter()
            .take(dove_binary::wire::emulate::MAX_ARGS)
            .map(|param| {
                let initial = param.initial();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
                Arg { kind: param.kind(), param, input, error: None }
            })
            .collect();
        for (ix, arg) in args.iter().enumerate() {
            self._subscriptions.push(cx.subscribe(&arg.input, move |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    if let Some(arg) = this.args.as_mut().and_then(|args| args.get_mut(ix)) {
                        arg.error = None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.run_now(cx),
                _ => {}
            }));
        }
        self.args = Some(args);
        cx.notify();
    }

    /// The imports the function calls start as stubs that return 0: a run
    /// goes past them, and each says what it stood for.
    fn seed_stubs(&mut self, cx: &mut Context<Self>) {
        if self.stubs_seeded || self.seed_task.is_some() {
            return;
        }
        let Some((client, binary)) = self.connection(cx) else {
            return;
        };
        let arguments = CallDirection::Callees.arguments(&binary, self.function, 0);
        let executor = cx.background_executor().clone();
        self.seed_task = Some(cx.spawn(async move |this, cx| {
            let reply = fetch::call(&client, CallDirection::Callees.tool(), arguments, &executor, |_| {}).await;
            let imports: Vec<String> = reply
                .ok()
                .and_then(|reply| CallPage::parse(&reply, CallDirection::Callees).ok())
                .map(|page| page.rows.into_iter().filter(|row| row.import).filter_map(|row| row.name).collect())
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.stubs_seeded = true;
                this.seed_task = None;
                for name in imports {
                    if !this.stubs.iter().any(|stub| stub.function == name) {
                        this.stubs.push(Stub::returning(name, 0));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn connection(&self, cx: &App) -> Option<(dove_binary::Client, BinaryRef)> {
        let binary = self.session.read(cx).get(self.key).filter(|binary| binary.is_ready())?;
        Some((binary.client.clone()?, binary.reference()?))
    }

    /// The run the inputs ask for, or the first field that doesn't read.
    fn request(&mut self, mode: Mode, binary: BinaryRef, cx: &App) -> Option<EmulateRequest> {
        let mut request = match mode {
            Mode::Unpacking => return Some(EmulateRequest::unpacking(binary, self.function)),
            _ => EmulateRequest::new(binary, self.function),
        };
        let mut ok = true;
        for arg in self.args.iter_mut().flatten() {
            match arg.kind.parse(&arg.input.read(cx).value()) {
                Ok(value) => request.args.push(value),
                Err(error) => {
                    arg.error = Some(error.into());
                    ok = false;
                }
            }
        }
        request.stubs = self.stubs.clone();
        request.unknown_calls = self.unknown;
        if let Mode::Until(address) = mode {
            request.until = Some(Until { address, hit: 1 });
            request.show = self
                .args
                .iter()
                .flatten()
                .enumerate()
                .filter(|(_, arg)| arg.kind != ArgKind::Number)
                .map(|(ix, _)| format!("arg:{}:64", ix + 1))
                .collect();
        }
        ok.then_some(request)
    }

    pub fn run(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let Some((client, binary)) = self.connection(cx) else {
            self.state = State::Failed("The file isn't open yet.".into());
            cx.notify();
            return;
        };
        let Some(request) = self.request(mode, binary, cx) else {
            cx.notify();
            return;
        };
        self.until = None;
        self.state = State::Running;
        cx.notify();
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let reply = fetch::call(&client, request.tool(), request.arguments(), &executor, |_| {}).await;
            let elapsed = started.elapsed();
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                this.state = match reply {
                    Err(message) => State::Failed(message),
                    Ok(reply) => {
                        let run = Run::parse(&reply);
                        match run.message.clone() {
                            Some(message) if !run.ran_at_all() => State::Failed(message.into()),
                            _ => State::Done(Box::new(LastRun { run, elapsed, mode })),
                        }
                    }
                };
                this.decorate(cx);
                cx.notify();
            });
        }));
    }

    /// Show the last run on the function's C, its bar and the status bar's
    /// words; or take them away.
    fn decorate(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        let last = match &self.state {
            State::Done(last) => Some(last),
            _ => None,
        };
        let words = last.map(|last| {
            let run = &last.run;
            let ran = run.ran();
            let lines = if ran.whole {
                "lines that ran are marked".to_owned()
            } else {
                format!("lines that ran in its last {TRACE} instructions are marked")
            };
            (
                format!("Last run: {lines}"),
                format!("· {} instructions in {}", dove_binary::wire::emulate::grouped(run.instructions), form::seconds(last.elapsed)),
            )
        });
        self.bar.update(cx, |bar, cx| {
            bar.words = words.clone();
            cx.notify();
        });
        let status = last.map(|last| SharedString::from(format!("Emulator · {}", status_words(&last.run))));
        // The status bar's words are the binary's: take back only ours.
        if status.is_some() || self.status_shown {
            self.status_shown = status.is_some();
            self.session.update(cx, |session, cx| session.set_status_words(self.key, status, cx));
        }
        self.decorated.retain(|_, (code, _)| code.upgrade().is_some());
        let bar_view: AnyView = self.bar.clone().into();
        for (panel, code) in self.code_views(cx) {
            match last {
                Some(last) => {
                    let decorations = decorations(code.read(cx).lines(), &last.run, &t);
                    code.update(cx, |code, cx| code.set_decorations(Source::Emulator, decorations, cx));
                }
                None => code.update(cx, |code, cx| code.clear_decorations(Source::Emulator, cx)),
            }
            let bar = last.map(|_| ContextBar { view: bar_view.clone(), replaces_breadcrumb: false });
            panel.update(cx, |panel, cx| {
                // Another feature's bar stays.
                let ours = panel.bar().is_some_and(|shown| shown.view.entity_id() == bar_view.entity_id());
                if bar.is_some() || ours {
                    panel.set_bar(bar, cx);
                }
            });
        }
    }

    /// Clear: forget the last run.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.state = State::Idle;
        self.decorate(cx);
        cx.notify();
    }

    fn set_kind(&mut self, ix: usize, kind: ArgKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(arg) = self.args.as_mut().and_then(|args| args.get_mut(ix)) else {
            return;
        };
        let text = arg.input.read(cx).value().to_string();
        let converted = form::convert(&text, arg.kind, kind);
        arg.kind = kind;
        arg.error = None;
        arg.input.update(cx, |input, cx| input.set_value(converted, window, cx));
        cx.notify();
    }

    fn open_kind_menu(&mut self, ix: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.args.as_ref().and_then(|args| args.get(ix)).map(|arg| arg.kind) else {
            return;
        };
        let this = cx.weak_entity();
        let items = ArgKind::ALL
            .into_iter()
            .map(|kind| {
                let this = this.clone();
                Item::new(kind.label()).checked(kind == current).on_select(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.set_kind(ix, kind, window, cx));
                })
            })
            .collect();
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 180., below, window, cx));
        cx.notify();
    }

    fn open_stub_menu(&mut self, ix: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.stubs.get(ix).map(|stub| stub.returns.clone()) else {
            return;
        };
        let this = cx.weak_entity();
        let choice = |returns: StubReturn| {
            let this = this.clone();
            let label = sentence(&returns.words());
            Item::new(label).checked(returns == current).on_select(move |_, cx| {
                let returns = returns.clone();
                let _ = this.update(cx, |this, cx| {
                    if let Some(stub) = this.stubs.get_mut(ix) {
                        stub.returns = returns;
                    }
                    cx.notify();
                });
            })
        };
        let remove = {
            let this = this.clone();
            Item::new("Remove").on_select(move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    if ix < this.stubs.len() {
                        this.stubs.remove(ix);
                    }
                    cx.notify();
                });
            })
        };
        let items = vec![
            choice(StubReturn::Value(0)),
            choice(StubReturn::Value(1)),
            choice(StubReturn::Value(u64::MAX)),
            choice(StubReturn::Arg(1)),
            choice(StubReturn::Stop),
            Item::Separator,
            remove,
        ];
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 200., below, window, cx));
        cx.notify();
    }

    fn open_others_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let current = self.unknown;
        let items = [UnknownCalls::Stop, UnknownCalls::Return(0)]
            .into_iter()
            .map(|unknown| {
                let this = this.clone();
                Item::new(format!("Others: {}", unknown.words())).checked(unknown == current).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.unknown = unknown;
                        cx.notify();
                    });
                })
            })
            .collect();
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 180., below, window, cx));
        cx.notify();
    }

    /// Run until…: a field for the address, starting at the selected
    /// line's instruction.
    fn show_until(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.code_views(cx).into_iter().find_map(|(_, code)| {
            let code = code.read(cx);
            let line = code.selected_line()?;
            let line = code.lines().get(line - 1)?;
            line.control.as_ref().or(line.call_sites.first()).or(line.source.as_ref()).map(|span| span.address)
        });
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(hex(self.function)).default_value(selected.map(hex).unwrap_or_default()));
        self._subscriptions.push(cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                if let Some(address) = parse_number(&input.read(cx).value()) {
                    this.run(Mode::Until(address), cx);
                }
            }
            InputEvent::Blur if input.read(cx).value().trim().is_empty() => {
                this.until = None;
                cx.notify();
            }
            _ => {}
        }));
        input.update(cx, |input, cx| input.focus(window, cx));
        self.until = Some(input);
        cx.notify();
    }

    fn add_stub(&mut self, name: String, cx: &mut Context<Self>) {
        if !self.stubs.iter().any(|stub| stub.function == name) {
            self.stubs.push(Stub::returning(name, 0));
        }
        cx.notify();
    }

    fn on_run(&mut self, _: &RunEmulation, _: &mut Window, cx: &mut Context<Self>) {
        self.run_now(cx);
    }

    /// Run: to the end, or until the address in the "Run until…" field.
    fn run_now(&mut self, cx: &mut Context<Self>) {
        let mode = match &self.until {
            Some(input) => match parse_number(&input.read(cx).value()) {
                Some(address) => Mode::Until(address),
                None => return,
            },
            None => Mode::Whole,
        };
        self.run(mode, cx);
    }

    /// A function with many parameters scrolls its rows.
    fn render_inputs(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut inputs = v_flex()
            .id("binary-emulate-inputs")
            .flex_none()
            .w(px(430.))
            .h_full()
            .gap(px(10.))
            .px(px(16.))
            .py(px(12.))
            .border_r_1()
            .border_color(t.veil(0x12))
            .overflow_y_scroll();
        match &self.args {
            None => inputs = inputs.child(div().text_size(px(11.5)).text_color(t.text_muted).child("Reading the function's parameters…")),
            Some(args) if args.is_empty() => {
                inputs = inputs.child(div().text_size(px(11.5)).text_color(t.text_muted).child("It takes no arguments."))
            }
            Some(args) => {
                for (ix, arg) in args.iter().enumerate() {
                    inputs = inputs.child(self.render_arg(ix, arg, t, cx));
                }
            }
        }
        inputs.child(self.render_stubs(t, cx)).child(self.render_actions(t, cx))
    }

    fn render_arg(&self, ix: usize, arg: &Arg, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let value = arg.kind.parse(&arg.input.read(cx).value()).ok();
        let describe = match value.as_ref().and_then(|value| value.preview()) {
            Some(preview) => format!("pointer · {preview}"),
            None if arg.kind != ArgKind::Number => "pointer".to_owned(),
            None => arg.param.ty.clone(),
        };
        let label = h_flex()
            .h(px(16.))
            .gap(px(6.))
            .items_center()
            .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.syntax.register).child(arg.param.name.clone()))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(describe));
        let kind = h_flex()
            .id(("emulate-kind", ix))
            .flex_none()
            .gap(px(4.))
            .px(px(8.))
            .py(px(4.))
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(t.veil(0x1f))
            .cursor_pointer()
            .hover(|style| style.bg(t.veil(0x0a)))
            .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(arg.kind.label()))
            .child(Icon::new(IconName::ChevronDown).size(px(10.27)).text_color(t.text_muted))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| this.open_kind_menu(ix, event.position, window, cx)),
            );
        let field = h_flex()
            .flex_1()
            .min_w_0()
            .h(px(26.))
            .px(px(8.))
            .items_center()
            .rounded(px(6.))
            .bg(t.shade(0x38))
            .border_1()
            .border_color(if arg.error.is_some() { t.red } else { t.veil(0x14) })
            .child(
                Input::new(&arg.input)
                    .appearance(false)
                    .px_0()
                    .py_0()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text),
            );
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(4.))
            .child(label)
            .child(h_flex().w_full().gap(px(6.)).items_center().child(kind).child(field))
            .children(arg.error.clone().map(|error| div().text_size(px(11.)).text_color(t.error_text).child(error)))
            .into_any_element()
    }

    fn render_stubs(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let mut row = h_flex()
            .flex_none()
            .w_full()
            .flex_wrap()
            .gap(px(6.))
            .items_center()
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Calls outside the file"));
        for (ix, stub) in self.stubs.iter().enumerate() {
            row = row.child(
                h_flex()
                    .id(("emulate-stub", ix))
                    .flex_none()
                    .gap(px(5.))
                    .px(px(7.))
                    .py(px(2.))
                    .items_center()
                    .rounded(px(5.))
                    .bg(t.veil(0x0f))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.veil(0x17)))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.syntax.function)
                            .child(stub.function.clone()),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(stub.returns.words()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| this.open_stub_menu(ix, event.position, window, cx)),
                    ),
            );
        }
        row.child(
            div()
                .id("emulate-others")
                .flex_none()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .cursor_pointer()
                .hover(|style| style.text_color(t.text_secondary))
                .child(format!("Others: {}", self.unknown.words()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| this.open_others_menu(event.position, window, cx)),
                ),
        )
    }

    fn render_actions(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let running = matches!(self.state, State::Running);
        let run = h_flex()
            .id("emulate-run")
            .flex_none()
            .gap(px(6.))
            .px(px(9.))
            .py(px(3.))
            .items_center()
            .rounded(px(6.))
            .bg(t.text)
            .cursor_pointer()
            .when(running, |button| button.opacity(0.6))
            .child(kit::icon_or_spinner(IconName::Play, 14., t.chrome_bg))
            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.chrome_bg).child("Run"))
            // Ctrl Enter (⌘ ⏎ on macOS) in an argument runs it, as Enter does.
            .child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(t.text_faint)
                    .child(crate::actions::keys_name(crate::actions::secondary!("enter"))),
            )
            .on_click(cx.listener(|this, _, _, cx| this.run_now(cx)));
        let until: AnyElement = match &self.until {
            Some(input) => h_flex()
                .flex_none()
                .w(px(150.))
                .h(px(23.))
                .px(px(8.))
                .items_center()
                .rounded(px(6.))
                .bg(t.shade(0x38))
                .border_1()
                .border_color(t.veil(0x24))
                .child(
                    Input::new(input)
                        .appearance(false)
                        .px_0()
                        .py_0()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text),
                )
                .into_any_element(),
            None => h_flex()
                .id("emulate-run-until")
                .flex_none()
                .gap(px(6.))
                .px(px(9.))
                .py(px(3.))
                .items_center()
                .rounded(px(6.))
                .border_1()
                .border_color(t.veil(0x24))
                .cursor_pointer()
                .hover(|style| style.bg(t.veil(0x0a)))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Run until…"))
                .on_click(cx.listener(|this, _, window, cx| this.show_until(window, cx)))
                .into_any_element(),
        };
        // The design's row is 218 wide: the limit after the buttons is
        // cut off by it.
        let editing = self.until.is_some();
        h_flex()
            .flex_none()
            .when(!editing, |row| row.w(px(218.)))
            .gap(px(8.))
            .items_center()
            .overflow_hidden()
            .child(run)
            .child(until)
            .child(div().flex_1())
            .child(div().flex_none().whitespace_nowrap().text_size(px(11.)).text_color(t.text_faint).child("Limit 1M instructions · 10 s"))
    }

    fn render_result(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let result = v_flex().flex_1().min_w_0().h_full().gap(px(8.)).px(px(16.)).py(px(12.)).overflow_hidden();
        let fact = |key: &'static str, value: String| {
            h_flex()
                .w_full()
                .h(px(22.))
                .flex_none()
                .gap(px(10.))
                .items_center()
                .child(div().flex_none().w(px(110.)).text_size(px(12.)).text_color(t.text_muted).child(key))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(value))
        };
        let safe = h_flex()
            .w_full()
            .flex_none()
            .gap(px(6.))
            .pt(px(4.))
            .items_center()
            .child(Icon::new(IconName::ShieldCheck).size(px(13.)).text_color(t.green))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(t.text_muted)
                    .child("Runs in Dove's emulator, not on your computer. Every value here is inferred."),
            );
        let quiet = |text: SharedString| div().text_size(px(12.)).text_color(t.text_muted).child(text);
        match &self.state {
            State::Idle => result.child(quiet("Run it to see what it returns.".into())).child(safe),
            State::Running => result
                .child(h_flex().gap(px(8.)).items_center().child(kit::spinner(12., t.text_muted)).child(quiet("Running…".into())))
                .child(safe),
            State::Failed(message) => result.child(div().text_size(px(12.)).text_color(t.error_text).child(message.clone())).child(safe),
            State::Done(last) => {
                let run = &last.run;
                let head = match (run.returned, last.mode) {
                    (Some(returned), Mode::Whole) => h_flex()
                        .flex_none()
                        .h(px(26.))
                        .gap(px(8.))
                        .items_center()
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child("Returned"))
                        .child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(returned.words()),
                        ),
                    _ => h_flex().flex_none().h(px(26.)).items_center().child(quiet(headline(last).into())),
                };
                let stopped = match (&last.mode, run.unpacked()) {
                    (Mode::Unpacking, Unpacking::Reached { at, .. }) => format!("ran code it wrote, at {}", hex(at)),
                    (Mode::Unpacking, Unpacking::NotReached { stop, .. }) => {
                        format!("{} before running code it wrote", stop.map(|stop| stop.words()).unwrap_or_else(|| "stopped".to_owned()))
                    }
                    _ => run.stop.as_ref().map(|stop| stop.words()).unwrap_or_else(|| "stopped".to_owned()),
                };
                let outside_call = run
                    .stop
                    .as_ref()
                    .filter(|stop| stop.reason == StopReason::StoppedAtCall)
                    .and_then(|stop| stop.name.clone())
                    .filter(|name| !self.stubs.iter().any(|stub| &stub.function == name));
                let stop_row = fact("Stopped", stopped).when_some(outside_call, |row, name| {
                    row.child(
                        div()
                            .id("emulate-stub-it")
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(t.link)
                            .cursor_pointer()
                            .child("Stub it")
                            .on_click(cx.listener(move |this, _, _, cx| this.add_stub(name.clone(), cx))),
                    )
                });
                let registers = matches!(last.mode, Mode::Until(_)).then(|| {
                    let names = ["rax", "rcx", "rdx", "r8", "r9", "x0", "x1", "x2"];
                    let shown: Vec<String> = run
                        .registers
                        .iter()
                        .filter(|(name, _)| names.contains(&name.as_str()))
                        .map(|(name, value)| format!("{name} {}", signed_or_hex(*value as u64)))
                        .collect();
                    fact("Registers", shown.join(" · "))
                });
                result
                    .child(head)
                    .child(stop_row)
                    .child(fact("Ran", form::ran_words(run, last.elapsed)))
                    .child(fact("Calls", form::calls_words(run)))
                    .child(fact("Wrote", run.written.words()))
                    .children(registers)
                    .child(safe)
            }
        }
    }
}

actions!(
    binary,
    [
        /// Run the function in the Emulate tab.
        RunEmulation
    ]
);

/// What the head says of a run that did not return.
fn headline(last: &LastRun) -> String {
    match (&last.run.stop, last.mode) {
        (Some(stop), Mode::Until(_)) if stop.reason == StopReason::Reached => "Reached".to_owned(),
        (_, Mode::Unpacking) => "Entry run".to_owned(),
        _ => "Did not return".to_owned(),
    }
}

/// The status bar's words after `Emulator · `.
fn status_words(run: &Run) -> String {
    match (&run.stop, run.returned) {
        (Some(stop), Some(returned)) if stop.reason == StopReason::Returned => format!("returned {}", returned.words()),
        (Some(stop), _) if stop.reason == StopReason::Reached => "reached".to_owned(),
        _ => "stopped".to_owned(),
    }
}

/// `returns 0` as a menu row: `Returns 0`.
fn sentence(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// The last run as the C view draws it: a green bar on each line that ran,
/// a badge at its end, and the line it returned from lit whole.
fn decorations(lines: &[dove_binary::wire::decompile::PseudoLine], run: &Run, t: &Tokens) -> Vec<Decoration> {
    line_runs(lines, run)
        .into_iter()
        .map(|line| {
            let mut decoration = Decoration::line(line.index + 1).bar(t.green);
            if line.last {
                decoration = decoration.background(with_alpha(t.green, 0x1a));
            }
            if let Some(badge) = &line.badge {
                let color = if matches!(badge, Badge::Stopped(_)) { t.yellow } else { t.green };
                decoration = decoration.badge(Some(IconName::Play), badge.text().to_owned(), color);
            }
            decoration
        })
        .collect()
}

impl Focusable for EmulateView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for EmulateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let inputs = self.render_inputs(&t, cx);
        let result = self.render_result(&t, cx);
        let view = h_flex()
            .id("binary-emulate")
            .key_context("BinaryEmulate")
            .track_focus(&self.focus_handle)
            .size_full()
            .items_start()
            .bg(t.panel_bg)
            .font_family(t.ui_font.clone())
            .on_action(cx.listener(Self::on_run))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keystroke = &event.keystroke;
                if keystroke.key == "enter" && keystroke.modifiers.control && !keystroke.modifiers.shift && !keystroke.modifiers.alt {
                    cx.stop_propagation();
                    this.run_now(cx);
                } else if keystroke.key == "escape" && this.until.is_some() {
                    this.until = None;
                    cx.notify();
                }
            }))
            .child(inputs)
            .child(result);
        let menu = self.menu.as_ref().map(|(menu, _)| dropdown::overlay(menu, cx));
        view.children(menu)
    }
}

/// The bar over the function's C after a run (frame C2's "runbar").
pub struct RunBar {
    owner: WeakEntity<EmulateView>,
    words: Option<(String, String)>,
}

impl Render for RunBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (lead, detail) = self.words.clone().unwrap_or_default();
        let owner = self.owner.clone();
        h_flex()
            .id("binary-emulate-runbar")
            .flex_none()
            .w_full()
            .h(px(30.))
            .gap(px(8.))
            .pl(px(16.))
            .pr(px(12.))
            .items_center()
            .bg(with_alpha(t.green, 0x0f))
            .border_b_1()
            .border_color(t.veil(0x0d))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(t.green))
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_secondary).child(lead))
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(detail))
            .child(div().flex_1())
            .child(
                div()
                    .id("binary-emulate-clear")
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .hover(|style| style.text_color(t.text))
                    .child("Clear")
                    .on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |view, cx| view.clear(cx));
                    }),
            )
    }
}
