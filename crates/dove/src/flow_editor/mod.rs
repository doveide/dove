//! The Flock flow editor (design/app/flock-flow-editor.png): a full-window
//! overlay over the workspace, opened from Settings › Models & roles (Edit,
//! New flow), "Edit Flock flow…" in the palette or the composer's flow
//! chip. A title bar (the crumb back to Settings, the flow's name and saved
//! state, the validity pill, Templates, Test run, Done), the palette on the
//! left, the canvas, and the inspector on the right.
//!
//! Like the other overlays it is always rendered by the workspace and draws
//! nothing while hidden. Flows are per user, so this is not a view of the
//! project: it edits a file under the agent directory through `FlowStore`,
//! saving 400 ms after each change.
//!
//! "Flow" here is a Flock flow, not the Flow board (`panes/flow`).

pub mod canvas;
pub mod doc;
pub mod edit;
pub mod geometry;
pub mod inspector;
pub mod node_card;
pub mod paint;
pub mod palette;
pub mod report_sheet;
pub mod tools_sheet;
pub mod run_view;

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_flow::{
    Severity, Target,
    model::{Flow, FlowId, PortRef, Wire, WireId},
    store::FlowStore,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::{
    canvas::{CanvasEvent, FlowCanvas},
    doc::{DocEvent, FlowDoc, SaveState},
    inspector::{Inspector, InspectorEvent},
    palette::{Palette, PaletteEvent, QuickAdd, QuickAddEvent},
};
use crate::{
    chrome::top_strip,
    flow_triggers::FlowLibrary,
    motion,
    settings_sheet::flock_flows::{TemplatePicker, TemplatePickerEvent},
    theme::{Tokens, tokens},
};

const TITLE_H: f32 = 48.;
const FADE_IN: Duration = Duration::from_millis(160);
const FADE_OUT: Duration = Duration::from_millis(120);
/// A notice ("A swarm needs one way in…") shows this long.
const NOTICE_FOR: Duration = Duration::from_secs(4);
const BUTTON_H: f32 = 30.;

#[derive(Clone, Debug)]
pub enum FlowEditorEvent {
    /// Done: closed. Back to Settings › Models & roles when it came from there.
    Closed { back_to_settings: bool },
    /// Test run: a new Flock chat on this flow (previews MCP posts unless `post`).
    TestRun { flow: FlowId, post: bool },
    /// "Add MCP server": Settings › MCP.
    OpenMcpSettings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Hidden,
    Open,
    Closing,
}

/// What's open while editing.
struct Session {
    doc: Entity<FlowDoc>,
    canvas: Entity<FlowCanvas>,
    inspector: Entity<Inspector>,
    _subscriptions: Vec<Subscription>,
}

struct QuickAddOpen {
    popover: Entity<QuickAdd>,
    world: geometry::Pos,
    from: Option<PortRef>,
    _subscription: Subscription,
}

pub struct FlowEditor {
    visibility: Visibility,
    generation: u64,
    focus_handle: FocusHandle,
    restore_focus: Option<FocusHandle>,
    from_settings: bool,
    session: Option<Session>,
    palette: Entity<Palette>,
    quick_add: Option<QuickAddOpen>,
    templates: Option<(Entity<TemplatePicker>, Subscription)>,
    problems_open: bool,
    test_menu_open: bool,
    notice: Option<(SharedString, Instant)>,
    notice_task: Option<Task<()>>,
    close_task: Option<Task<()>>,
    /// The project the editor was opened from: its MCP servers.
    cwd: Option<PathBuf>,
    /// What the environment check last looked at (models and MCP uses).
    env_signature: Option<String>,
    env_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FlowEditorEvent> for FlowEditor {}

impl Focusable for FlowEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FlowEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let palette = cx.new(|cx| Palette::new(window, cx));
        let subscriptions = vec![cx.subscribe_in(&palette, window, |this, _, event: &PaletteEvent, window, cx| match event {
            PaletteEvent::Add(id) => this.add_at_center(id, window, cx),
        })];
        FlowEditor {
            visibility: Visibility::Hidden,
            generation: 0,
            focus_handle: cx.focus_handle(),
            restore_focus: None,
            from_settings: false,
            session: None,
            palette,
            quick_add: None,
            templates: None,
            problems_open: false,
            test_menu_open: false,
            notice: None,
            notice_task: None,
            close_task: None,
            cwd: None,
            env_signature: None,
            env_task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visibility == Visibility::Open
    }

    pub fn doc(&self) -> Option<&Entity<FlowDoc>> {
        self.session.as_ref().map(|session| &session.doc)
    }

    /// Open on `flow` (saved through `store`; `None` edits a scratch copy).
    /// `cwd`: the project it was opened from, for its MCP servers.
    pub fn open(
        &mut self,
        flow: Flow,
        store: Option<Arc<FlowStore>>,
        cwd: Option<PathBuf>,
        from_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.visibility == Visibility::Hidden {
            self.restore_focus = window.focused(cx);
        }
        self.flush(cx);
        let doc = cx.new(|_| FlowDoc::new(flow, store));
        let canvas = cx.new(|cx| FlowCanvas::new(doc.clone(), cx));
        let cwd_for_check = cwd.clone();
        let inspector = cx.new(|cx| Inspector::new(doc.clone(), cwd, window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&canvas, window, |this, _, event: &CanvasEvent, window, cx| match event {
                CanvasEvent::QuickAdd { screen, world, from } => this.open_quick_add(*screen, *world, from.clone(), window, cx),
                CanvasEvent::Notice(text) => this.show_notice(text.clone(), cx),
                CanvasEvent::OpenCopy { .. } => {}
            }),
            cx.subscribe(&inspector, |this, _, event: &InspectorEvent, cx| match event {
                InspectorEvent::OpenMcpSettings => cx.emit(FlowEditorEvent::OpenMcpSettings),
                InspectorEvent::Notice(text) => this.show_notice(text.clone(), cx),
            }),
            cx.subscribe(&doc, |this, doc, event: &DocEvent, cx| {
                if matches!(event, DocEvent::Saved) && *doc.read(cx).save_state() == SaveState::Saved {
                    // Composer chips, the Advanced card and triggers read the library.
                    FlowLibrary::refresh_global(cx);
                }
                if matches!(event, DocEvent::Changed) {
                    this.check_environment(cx);
                }
                cx.notify();
            }),
        ];
        let focus = canvas.read(cx).focus_handle(cx);
        self.session = Some(Session { doc, canvas, inspector, _subscriptions: subscriptions });
        self.cwd = cwd_for_check;
        self.env_signature = None;
        self.check_environment(cx);
        self.from_settings = from_settings;
        self.quick_add = None;
        self.templates = None;
        self.problems_open = false;
        self.test_menu_open = false;
        self.notice = None;
        self.close_task = None;
        if self.visibility != Visibility::Open {
            self.visibility = Visibility::Open;
            self.generation += 1;
        }
        focus.focus(window, cx);
        cx.notify();
    }

    /// Done: save what's pending, fade out, hand focus back.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visibility != Visibility::Open {
            return;
        }
        self.flush(cx);
        self.visibility = Visibility::Closing;
        self.generation += 1;
        self.quick_add = None;
        self.templates = None;
        let fade = motion::duration(FADE_OUT, cx);
        let restore = self.restore_focus.take();
        if let Some(previous) = restore {
            previous.focus(window, cx);
        }
        self.close_task = Some(cx.spawn(async move |this, cx| {
            if !fade.is_zero() {
                cx.background_executor().timer(fade).await;
            }
            let _ = this.update(cx, |this, cx| {
                if this.visibility == Visibility::Closing {
                    this.visibility = Visibility::Hidden;
                    this.session = None;
                    cx.notify();
                }
            });
        }));
        FlowLibrary::refresh_global(cx);
        cx.emit(FlowEditorEvent::Closed { back_to_settings: self.from_settings });
        cx.notify();
    }

    /// Check the environment (models signed in, MCP servers set up) off the
    /// UI thread, when what it looks at changed: at open, and after an edit
    /// to a model, a grant, an MCP tool node or a report destination.
    fn check_environment(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let flow = session.doc.read(cx).flow().clone();
        let signature = environment_signature(&flow);
        if self.env_signature.as_ref() == Some(&signature) {
            return;
        }
        self.env_signature = Some(signature);
        let Some(cwd) = self.cwd.clone().or_else(dove_agents::native::agent_dir) else { return };
        let doc = session.doc.downgrade();
        let work = cx.background_executor().spawn(async move { dove_agents::native::check_flow(&flow, &cwd) });
        self.env_task = Some(cx.spawn(async move |_, cx| {
            match work.await {
                Ok(problems) => {
                    let _ = doc.update(cx, |doc, cx| doc.set_env_problems(problems, cx));
                }
                Err(err) => log::warn!("checking the flow's models and MCP servers: {err:#}"),
            }
        }));
    }

    /// Write a pending change now (Done, or another flow opening).
    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        if let Some(Err(err)) = session.doc.update(cx, |doc, _| doc.flush()) {
            log::warn!("saving the flow: {err}");
        }
    }

    fn show_notice(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.notice = Some((text, Instant::now()));
        self.notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    // Adding nodes.

    fn add_at_center(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let Some(kind) = palette::new_kind(id) else { return };
        let center = session.canvas.read(cx).center_world();
        let at = geometry::snap([center[0] - geometry::NODE_W / 2., center[1] - geometry::HEADER_H]);
        session.doc.update(cx, |doc, cx| doc.add_node(kind, at, Vec::new(), cx));
        let focus = session.canvas.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    fn open_quick_add(
        &mut self,
        screen: Point<Pixels>,
        world: geometry::Pos,
        from: Option<PortRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else { return };
        let from_port = from.as_ref().and_then(|end| {
            let doc = session.doc.read(cx);
            let node = doc.node(&end.node)?;
            dove_flow::ports::find(&node.kind, &doc.flow().swarms, &end.port)
        });
        let swarms = session.doc.read(cx).flow().swarms.clone();
        let takes = move |kind: &dove_flow::model::NodeKind| match &from_port {
            Some(port) => palette::compatible_port(kind, &swarms, port).is_some(),
            None => true,
        };
        let popover = cx.new(|cx| QuickAdd::new(screen, takes, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &QuickAddEvent, window, cx| {
            let open = this.quick_add.take();
            if let (QuickAddEvent::Picked(id), Some(open)) = (event, open) {
                this.add_from_quick(id, open.world, open.from, window, cx);
            }
            if let Some(session) = &this.session {
                let focus = session.canvas.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }
            cx.notify();
        });
        self.quick_add = Some(QuickAddOpen { popover, world, from, _subscription: subscription });
        cx.notify();
    }

    /// A node picked in quick add, wired to the port the drag came from.
    fn add_from_quick(&mut self, id: &str, world: geometry::Pos, from: Option<PortRef>, _: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let Some(kind) = palette::new_kind(id) else { return };
        let doc = session.doc.clone();
        let wire = from.and_then(|end| {
            let doc = doc.read(cx);
            let node = doc.node(&end.node)?;
            let port = dove_flow::ports::find(&node.kind, &doc.flow().swarms, &end.port)?;
            let other = palette::compatible_port(&kind, &doc.flow().swarms, &port)?;
            let blank = PortRef { node: dove_flow::model::NodeId::new(""), port: other.id.clone() };
            let (from, to, wire_kind) = match port.dir {
                dove_flow::ports::PortDir::In => (blank, end, dove_flow::ports::infer(&other, &port)?),
                _ => (end, blank, dove_flow::ports::infer(&port, &other)?),
            };
            Some(Wire { id: WireId::new(""), kind: wire_kind, from, to, retry: None })
        });
        // The new card's port lands where the drag let go.
        let at = match &wire {
            Some(wire) if wire.to.node.as_str().is_empty() => [world[0], world[1] - geometry::HEADER_H - 20.],
            Some(_) => [world[0] - geometry::NODE_W, world[1] - geometry::HEADER_H - 20.],
            None => [world[0] - geometry::NODE_W / 2., world[1] - geometry::HEADER_H / 2.],
        };
        doc.update(cx, |doc, cx| doc.add_node(kind, geometry::snap(at), wire.into_iter().collect(), cx));
    }

    // Title bar actions.

    fn open_templates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.session.as_ref().and_then(|session| session.doc.read(cx).flow().template.clone());
        let picker = cx.new(|cx| TemplatePicker::new(selected.as_deref(), window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, _, event: &TemplatePickerEvent, window, cx| {
            this.templates = None;
            match event {
                TemplatePickerEvent::Picked { flow, .. } => {
                    if let Some(session) = &this.session {
                        session.doc.update(cx, |doc, cx| doc.use_template(flow.clone(), cx));
                        session.canvas.update(cx, |canvas, cx| canvas.fit(cx));
                    }
                }
                TemplatePickerEvent::Imported { path } => this.import(path.clone(), cx),
                TemplatePickerEvent::Cancelled => {}
            }
            if let Some(session) = &this.session {
                let focus = session.canvas.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }
            cx.notify();
        });
        self.templates = Some((picker, subscription));
        cx.notify();
    }

    /// A `.dove-flow` file's graph into this flow (as a template is).
    fn import(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let parsed = std::fs::read_to_string(&path)
            .map_err(|err| dove_flow::LoadError::Io(err.to_string()))
            .and_then(|text| dove_flow::parse(&text));
        match parsed {
            Ok(flow) => {
                session.doc.update(cx, |doc, cx| doc.use_template(flow, cx));
                session.canvas.update(cx, |canvas, cx| canvas.fit(cx));
            }
            Err(err) => self.show_notice(format!("{} couldn't be imported: {err}", path.display()).into(), cx),
        }
    }

    fn test_run(&mut self, post: bool, cx: &mut Context<Self>) {
        self.test_menu_open = false;
        let Some(session) = &self.session else { return };
        let doc = session.doc.read(cx);
        if doc.error_count() > 0 {
            self.show_notice("Fix the flow's problems first: errors block a test run.".into(), cx);
            return;
        }
        let flow = doc.flow().id.clone();
        session.doc.update(cx, |doc, _| {
            if let Some(Err(err)) = doc.flush() {
                log::warn!("saving the flow before its test run: {err}");
            }
        });
        cx.emit(FlowEditorEvent::TestRun { flow, post });
    }

    fn reveal_problem(&mut self, target: Target, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        self.problems_open = false;
        let shown = session.doc.update(cx, |doc, cx| doc.reveal(&target, cx));
        if !shown {
            return;
        }
        let node = match &target {
            Target::Node { node, .. } => Some(node.clone()),
            Target::Wire { wire, .. } => session.doc.read(cx).wire(wire).map(|wire| wire.from.node.clone()),
            Target::Flow => None,
        };
        let canvas = session.canvas.clone();
        // The scope may have changed: lay out next frame, then centre.
        cx.defer(move |cx| {
            canvas.update(cx, |canvas, cx| {
                if let Some(rect) = node.and_then(|node| canvas.node_rect(&node)) {
                    canvas.center_on(rect, cx);
                }
            });
        });
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" {
            return;
        }
        if self.problems_open || self.test_menu_open {
            self.problems_open = false;
            self.test_menu_open = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Esc closes an open sheet, picker or menu first; in the palette
        // search or an inspector field it then goes back to the canvas.
        if let Some(session) = &self.session {
            let canvas_focus = session.canvas.read(cx).focus_handle(cx);
            let closed = session.inspector.update(cx, |inspector, cx| inspector.escape(cx));
            if closed {
                cx.stop_propagation();
            } else if !canvas_focus.contains_focused(window, cx) {
                canvas_focus.focus(window, cx);
                cx.stop_propagation();
            }
        }
    }

    // Drawing.

    fn render_title(&self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let session = self.session.as_ref();
        let doc = session.map(|session| session.doc.read(cx));
        let name = doc.map(|doc| doc.flow().name.clone()).unwrap_or_default();
        let saved = match doc.map(|doc| doc.save_state().clone()) {
            Some(SaveState::Saved) | None => "your flow · saved".to_owned(),
            Some(SaveState::Pending) | Some(SaveState::Saving) => "your flow · saving…".to_owned(),
            Some(SaveState::Failed(err)) => format!("your flow · not saved: {err}"),
        };
        let scope_names = doc.map(|doc| doc.scope_names()).unwrap_or_default();
        let errors = doc.map_or(0, |doc| doc.error_count());

        // The crumb: Settings › Models & roles › Flow (› swarm…).
        let crumb_muted = t.text_muted;
        let mut crumb = h_flex().gap(px(8.)).text_size(px(13.)).text_color(t.text_muted);
        if self.from_settings {
            crumb = crumb
                .child(
                    div()
                        .id("flow-crumb-settings")
                        // Over the title bar's drag area: a button, not a place to drag the window.
                        .occlude()
                        .cursor_pointer()
                        .hover(move |style| style.text_color(crumb_muted.opacity(1.)))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close(window, cx)))
                        .child("Settings"),
                )
                .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.line_number))
                .child("Models & roles");
        }
        let depth = scope_names.len();
        let flow_label = div()
            .id("flow-crumb-flow")
            // Over the title bar's drag area: a button, not a place to drag the window.
            .occlude()
            .when(depth == 0, |label| label.text_color(t.text).font_weight(FontWeight::MEDIUM))
            .when(depth > 0, |label| {
                label.cursor_pointer().on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(session) = &this.session {
                        session.doc.update(cx, |doc, cx| doc.leave_to(0, cx));
                    }
                }))
            })
            .child(if self.from_settings { "Flow" } else { "Flock flow" });
        crumb = crumb.child(flow_label);
        for (ix, swarm) in scope_names.iter().enumerate() {
            let last = ix + 1 == depth;
            crumb = crumb.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.line_number)).child(
                div()
                    .id(("flow-crumb-swarm", ix))
                    // Over the title bar's drag area: a button, not a place to drag the window.
                    .occlude()
                    .when(last, |label| label.text_color(t.text).font_weight(FontWeight::MEDIUM))
                    .when(!last, |label| {
                        label.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(session) = &this.session {
                                session.doc.update(cx, |doc, cx| doc.leave_to(ix + 1, cx));
                            }
                        }))
                    })
                    .child(swarm.clone()),
            );
        }

        let pill = self.render_validity(t, cx);
        let hover = t.hover_bg;
        let outline = |id: &'static str, label: &'static str| {
            h_flex()
                .id(id)
                // Over the title bar's drag area: a button, not a place to drag the window.
                .occlude()
                .h(px(BUTTON_H))
                .px(px(14.))
                .rounded(px(7.))
                .border_1()
                .border_color(t.border_strong)
                .text_size(px(13.))
                .text_color(t.text)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(label)
        };
        let test_run = h_flex()
            .child(
                outline("flow-test-run", "Test run")
                    .rounded_r(px(0.))
                    .when(errors > 0, |button| button.opacity(0.5))
                    .tooltip(move |window, cx| {
                        let text = if errors > 0 { "Fix the flow's errors to test it" } else { "A new Flock chat on this flow; MCP posts are previews" };
                        Tooltip::new(text).build(window, cx)
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_run(false, cx))),
            )
            .child(
                h_flex()
                    .id("flow-test-run-menu")
                    // Over the title bar's drag area: a button, not a place to drag the window.
                    .occlude()
                    .h(px(BUTTON_H))
                    .px(px(6.))
                    .rounded_r(px(7.))
                    .border_1()
                    .border_l_0()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_secondary))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.test_menu_open = !this.test_menu_open;
                        cx.notify();
                    })),
            );
        let primary = t.primary;
        let done = h_flex()
            .id("flow-done")
            // Over the title bar's drag area: a button, not a place to drag the window.
            .occlude()
            .h(px(BUTTON_H))
            .px(px(18.))
            .rounded(px(7.))
            .bg(primary)
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.on_primary)
            .cursor_pointer()
            .hover(move |style| style.bg(primary.opacity(0.88)))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close(window, cx)))
            .child("Done");

        // The overlay covers the app's top strip, so this bar is the window's
        // title bar: its empty space drags the window (and double-click
        // zooms it) exactly as the strip does, and it ends in the caption buttons.
        let captions = top_strip::caption_buttons(window, cx, t);
        let bar = h_flex()
            .id("flow-title-bar")
            .h_full()
            .min_w_0()
            .flex_1()
            .pl(top_strip::leading_inset(window))
            .pr(px(if captions.is_some() { 12. } else { 16. }))
            .when(!cfg!(target_family = "wasm"), |bar| bar.window_control_area(WindowControlArea::Drag))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(14.))
                    .child(img(t.brand_mark).flex_none().size(px(20.)))
                    .child(crumb),
            )
            .child(
                v_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(1.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(saved)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .gap(px(8.))
                    .child(pill)
                    .child(outline("flow-templates", "Templates").on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_templates(window, cx)
                    })))
                    .child(test_run)
                    .child(done),
            );
        top_strip::window_moves(
            h_flex()
                .id("flow-title")
                .flex_none()
                .w_full()
                .h(px(TITLE_H))
                .bg(t.flow.chrome_bg)
                .border_b_1()
                .border_color(t.border),
            "flow-title-drag",
            window,
            cx,
        )
        .child(bar)
        .children(captions)
    }

    fn render_validity(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let doc = self.session.as_ref().map(|session| session.doc.read(cx));
        let (errors, warnings, agents) = doc.map_or((0, 0, 0), |doc| (doc.error_count(), doc.warning_count(), doc.agent_count()));
        let plural = |n: usize, word: &str| if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") };
        let (color, icon, label) = if errors > 0 {
            (t.danger, IconName::CircleAlert, plural(errors + warnings, "problem"))
        } else if warnings > 0 {
            (t.warning, IconName::TriangleAlert, plural(warnings, "warning"))
        } else {
            (t.status_done, IconName::Check, format!("Flow is valid · {}", plural(agents, "agent")))
        };
        h_flex()
            .id("flow-validity")
            // Over the title bar's drag area: a button, not a place to drag the window.
            .occlude()
            .h(px(BUTTON_H))
            .px(px(12.))
            .gap(px(6.))
            .rounded(px(7.))
            .bg(color.opacity(0.12))
            .border_1()
            .border_color(color.opacity(0.25))
            .text_size(px(12.5))
            .text_color(color)
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.problems_open = !this.problems_open;
                cx.notify();
            }))
            .child(Icon::new(icon).size(px(13.)).text_color(color))
            .child(label)
    }

    fn render_problems(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.problems_open {
            return None;
        }
        let doc = self.session.as_ref()?.doc.read(cx);
        let problems: Vec<_> = doc.problems().cloned().collect();
        let mut list = v_flex().p(px(6.)).gap(px(2.));
        if problems.is_empty() {
            list = list.child(div().p(px(10.)).text_size(px(12.5)).text_color(t.text_secondary).child("Nothing to fix: this flow can run."));
        }
        for (ix, problem) in problems.into_iter().enumerate() {
            let color = if problem.severity == Severity::Error { t.danger } else { t.warning };
            let target = problem.at.first().cloned();
            let hover = t.hover_bg;
            list = list.child(
                h_flex()
                    .id(("flow-problem", ix))
                    .items_start()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(div().pt(px(2.)).child(Icon::new(if problem.severity == Severity::Error { IconName::CircleAlert } else { IconName::TriangleAlert }).size(px(13.)).text_color(color)))
                    .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text).child(problem.message.clone()))
                    .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(problem.code))
                    .when_some(target, |row, target| {
                        row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.reveal_problem(target.clone(), cx)))
                    }),
            );
        }
        Some(
            deferred(
                div()
                    .id("flow-problems")
                    .absolute()
                    .top(px(TITLE_H + 4.))
                    .right(px(260.))
                    .w(px(380.))
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .rounded(t.radius_popover)
                    .bg(t.popover_bg)
                    .backdrop_blur(t.popover_blur)
                    .border_1()
                    .border_color(t.glass_border)
                    .shadow(t.popover_shadows())
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.problems_open = false;
                        cx.notify();
                    }))
                    .child(list),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn render_test_menu(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.test_menu_open {
            return None;
        }
        let hover = t.hover_bg;
        let row = |id: &'static str, label: &'static str, detail: &'static str| {
            v_flex()
                .id(id)
                .px(px(10.))
                .py(px(7.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(div().text_size(px(13.)).text_color(t.text).child(label))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(detail))
        };
        Some(
            deferred(
                v_flex()
                    .id("flow-test-menu")
                    .absolute()
                    .top(px(TITLE_H + 4.))
                    .right(px(84.))
                    .w(px(260.))
                    .p(px(6.))
                    .rounded(t.radius_popover)
                    .bg(t.popover_bg)
                    .backdrop_blur(t.popover_blur)
                    .border_1()
                    .border_color(t.glass_border)
                    .shadow(t.popover_shadows())
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.test_menu_open = false;
                        cx.notify();
                    }))
                    .child(
                        row("flow-test-preview", "Test run", "MCP posts show as previews in the chat")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_run(false, cx))),
                    )
                    .child(
                        row("flow-test-post", "Test run, post for real", "Report destinations really post")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_run(true, cx))),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The `flowEditor` key of the automation `state`: what's open, the
    /// shown graph, the selection and the problems.
    pub fn automation_state(&self, cx: &App) -> serde_json::Value {
        let Some(session) = self.session.as_ref().filter(|_| self.visibility == Visibility::Open) else {
            return serde_json::json!({ "open": false });
        };
        let doc = session.doc.read(cx);
        let canvas = session.canvas.read(cx);
        let graph = doc.graph();
        let view = canvas.viewport();
        serde_json::json!({
            "open": true,
            "flow": doc.flow().id.as_str(),
            "name": doc.flow().name,
            "rev": doc.flow().rev,
            "saved": match doc.save_state() { SaveState::Saved => "saved".to_owned(), SaveState::Pending => "pending".to_owned(), SaveState::Saving => "saving".to_owned(), SaveState::Failed(err) => format!("failed: {err}") },
            "scope": doc.scope().iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            "nodes": graph.nodes.iter().map(|node| {
                let screen = canvas.world_to_window(node.at);
                serde_json::json!({
                    "id": node.id.as_str(),
                    "kind": serde_json::to_value(&node.kind).ok().and_then(|kind| kind.get("kind").cloned()),
                    "title": geometry::title(&doc.flow().swarms, &node.kind),
                    "at": node.at,
                    // Window px of the card's top left, for clicks.
                    "screen": [f32::from(screen.x), f32::from(screen.y)],
                    "size": canvas.node_rect(&node.id).map(|rect| [rect.w * view.zoom, rect.h * view.zoom]),
                })
            }).collect::<Vec<_>>(),
            "wires": graph.wires.iter().map(|wire| serde_json::json!({
                "id": wire.id.as_str(),
                "kind": serde_json::to_value(wire.kind).ok(),
                "from": format!("{}.{}", wire.from.node, wire.from.port),
                "to": format!("{}.{}", wire.to.node, wire.to.port),
                "retry": wire.retry,
            })).collect::<Vec<_>>(),
            "selection": {
                "nodes": doc.selection().nodes.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
                "wires": doc.selection().wires.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            },
            "problems": doc.problems().map(|problem| serde_json::json!({ "code": problem.code, "message": problem.message })).collect::<Vec<_>>(),
            "zoom": view.zoom,
            "pan": view.pan,
            "can_undo": doc.can_undo(),
            "can_redo": doc.can_redo(),
            "quick_add": self.quick_add.is_some(),
            "templates": self.templates.is_some(),
            "notice": self.notice.as_ref().map(|(text, _)| text.to_string()),
            // Palette rows' centres in window px, by kind id (scripted drags).
            "palette": self.palette.read(cx).row_centers().into_iter().map(|(id, at)| (id.to_owned(), serde_json::json!(at))).collect::<serde_json::Map<_, _>>(),
            "inspector": session.inspector.read(cx).automation_state(cx),
        })
    }

    /// Port anchors in window px, for automation drags (`node.port` keys).
    pub fn port_positions(&self, cx: &App) -> serde_json::Value {
        let Some(session) = &self.session else { return serde_json::Value::Null };
        let doc = session.doc.read(cx);
        let canvas = session.canvas.read(cx);
        let mut map = serde_json::Map::new();
        for node in &doc.graph().nodes {
            let wired = |port: &dove_flow::model::PortId| {
                doc.graph().wires.iter().any(|wire| (wire.from.node == node.id && &wire.from.port == port) || (wire.to.node == node.id && &wire.to.port == port))
            };
            let card = geometry::card(&doc.flow().swarms, node, &wired, false, &[]);
            for slot in &card.ports {
                let at = [node.at[0] + slot.at[0], node.at[1] + slot.at[1]];
                let screen = canvas.world_to_window(at);
                map.insert(format!("{}.{}", node.id, slot.port.id), serde_json::json!([f32::from(screen.x), f32::from(screen.y)]));
            }
        }
        serde_json::Value::Object(map)
    }
}

impl Render for FlowEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.visibility == Visibility::Hidden {
            return div().into_any_element();
        }
        let Some(session) = &self.session else { return div().into_any_element() };
        let t = tokens(cx);
        let open = self.visibility == Visibility::Open;
        let canvas = session.canvas.clone();
        let inspector = session.inspector.clone();
        let title = self.render_title(&t, window, cx);
        let problems = self.render_problems(&t, cx);
        let test_menu = self.render_test_menu(&t, cx);
        let notice = self.notice.as_ref().map(|(text, _)| {
            div().absolute().top(px(TITLE_H + 12.)).left_0().right_0().flex().justify_center().child(
                h_flex()
                    .max_w(px(560.))
                    .px(px(14.))
                    .py(px(8.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(t.popover_bg)
                    .border_1()
                    .border_color(t.glass_border)
                    .shadow(t.popover_shadows())
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(Icon::new(IconName::Info).size(px(14.)).text_color(t.text_secondary))
                    .child(text.clone()),
            )
        });
        let fade = motion::duration(if open { FADE_IN } else { FADE_OUT }, cx);
        let overlay = v_flex()
            .id("flow-editor")
            .absolute()
            .inset_0()
            .bg(t.flow.canvas_bg)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .line_height(relative(1.21))
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key_down))
            .when(open, |overlay| overlay.occlude())
            .child(title)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.palette.clone())
                    .child(div().flex_1().min_w_0().h_full().child(canvas))
                    .child(inspector),
            )
            .children(notice)
            .children(problems)
            .children(test_menu)
            .children(self.quick_add.as_ref().map(|open| open.popover.clone()))
            .children(self.templates.as_ref().map(|(picker, _)| picker.clone()));
        if fade.is_zero() {
            return if open { overlay.into_any_element() } else { div().into_any_element() };
        }
        overlay
            .with_animation(("flow-editor-fade", self.generation), Animation::new(fade), move |overlay, t| {
                let eased = 1. - (1. - t).powi(3);
                overlay.opacity(if open { eased } else { 1. - eased })
            })
            .into_any_element()
    }
}

/// What the environment check depends on: every node's model, MCP grants,
/// MCP tool and report destinations, by node.
fn environment_signature(flow: &Flow) -> String {
    use dove_flow::model::NodeKind;
    let graphs = std::iter::once(&flow.graph).chain(flow.swarms.values().map(|swarm| &swarm.graph));
    let mut parts = Vec::new();
    for graph in graphs {
        for node in &graph.nodes {
            let part = match &node.kind {
                NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                    serde_json::json!([node.id.as_str(), agent.model, agent.effort, agent.tools.mcp])
                }
                NodeKind::McpTool { server, tool, .. } => serde_json::json!([node.id.as_str(), server, tool]),
                NodeKind::ReportToYou(report) => serde_json::json!([node.id.as_str(), report.destinations]),
                _ => continue,
            };
            parts.push(part);
        }
    }
    serde_json::Value::Array(parts).to_string()
}
