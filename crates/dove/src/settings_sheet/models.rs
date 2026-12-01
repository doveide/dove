//! Settings › Models & roles (`design/code/frame-settings-models-roles-ivory.html`):
//! which model each Flock agent runs on.
//!
//! **Routing** is `routing` in `agent_dir/config.json` (same model
//! everywhere, or mixed by task). **Roles** lists lead, worker, runner and
//! reviewer with the model each resolves to now (`dove_agents::native::roles`);
//! a role's chip opens the [`ModelPicker`] over the models that have a
//! credential and saves the pick with [`dove_agent::save_role`]; a pinned
//! role resets on right-click or its hover Reset. **Defaults** are the
//! session defaults: thinking, how hard a lead thinks once it has handed
//! work out (`flockThinking`), what to ask before, compaction.
//!
//! The roles card has a Basic / Advanced toggle
//! (`flock-flow-basic-templates.png`): Basic is the roles above; Advanced is
//! the user's Flock flows and which project uses which ([`FlockFlows`]). It
//! opens on Advanced once the user has a flow.

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent::{ApprovalMode, Defaults, RoleInfo, RoleSource, Routing, Thinking};
use dove_agents::{ModelInfo, native};
use dove_llm::{
    Effort, Model,
    catalog::{
        discovery,
        roles::{Family, Tier, classify},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    card, knob_color, outline_button, section_label, small_shadow,
    flock_flows::{FlockFlows, FlockFlowsEvent},
    surface::{self, foot_note, per_million, provider_tile, thousands},
};
use crate::{
    agents::AgentStore,
    chrome::model_picker::{self, ModelPicker, ModelPickerEvent},
    motion,
    theme::{Tokens, tokens},
};

/// The roles card's view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RolesView {
    /// The four roles and their models.
    Basic,
    /// The user's Flock flows.
    Advanced,
}

pub enum ModelsPageEvent {
    /// Open the flow editor on this flow.
    EditFlow(dove_flow::model::FlowId),
}

/// The toggle's segments.
const TOGGLE_SEGMENT: f32 = 94.;
const VIEWS: [(RolesView, &str); 2] = [(RolesView::Basic, "Basic"), (RolesView::Advanced, "Advanced")];

// Sizes from the frame that no token covers.
const ROLE_WIDTH: f32 = 200.;
const CHIP_LOGO: f32 = 16.;
const RADIO: f32 = 16.;
const RADIO_STROKE: f32 = 1.5;
const TOGGLE_WIDTH: f32 = 36.;
const TOGGLE_HEIGHT: f32 = 20.;
const TOGGLE_KNOB: f32 = 16.;
/// A click on a chip right after the picker closed (the same click)
/// doesn't reopen it.
const PICKER_REOPEN: Duration = Duration::from_millis(250);

const ROUTINGS: [(Routing, &str, &str); 2] = [
    (Routing::Inherit, "Same model everywhere", "Every agent runs on the lead’s model. Predictable."),
    (
        Routing::Mixed,
        "Mix by task",
        "Planning and review on Opus, implementation on Sonnet, lookups on Haiku. Cheaper on big runs.",
    ),
];

/// Auto starts low and thinks at high once the task proves hard.
const THINKING: [(Thinking, &str); 6] = [
    (Thinking::Off, "Off"),
    (Thinking::Level(Effort::Low), "Low"),
    (Thinking::Level(Effort::Medium), "Medium"),
    (Thinking::Level(Effort::High), "High"),
    (Thinking::Level(Effort::Max), "Max"),
    (Thinking::Auto, "Auto"),
];

/// What a lead thinks with once it has handed work out: its session's
/// level, or a lower one.
const LEADING: [(Option<Effort>, &str); 4] =
    [(None, "As set above"), (Some(Effort::Low), "Low"), (Some(Effort::Medium), "Medium"), (Some(Effort::High), "High")];

const APPROVALS: [(ApprovalMode, &str); 3] =
    [(ApprovalMode::Yolo, "Nothing"), (ApprovalMode::Write, "Edits & commands"), (ApprovalMode::AlwaysAsk, "Everything")];

/// The Thinking segment a stored setting shows as: the levels without a
/// segment take the nearest one.
fn thinking_segment(thinking: Thinking) -> usize {
    match thinking {
        Thinking::Off => 0,
        Thinking::Level(Effort::Minimal | Effort::Low) => 1,
        Thinking::Level(Effort::Medium) => 2,
        Thinking::Level(Effort::High | Effort::XHigh) => 3,
        Thinking::Level(Effort::Max) => 4,
        Thinking::Auto => 5,
    }
}

/// The Leading segment a stored level shows as.
fn leading_segment(effort: Option<Effort>) -> usize {
    match effort {
        None => 0,
        Some(Effort::Minimal | Effort::Low) => 1,
        Some(Effort::Medium) => 2,
        Some(Effort::High | Effort::XHigh | Effort::Max) => 3,
    }
}

/// The one-line subtitle under a role.
fn role_subtitle(info: &RoleInfo) -> &'static str {
    match info.role {
        "lead" => "plans and orchestrates",
        "worker" => "implements and fixes",
        "runner" => "fast lookups and chores",
        "reviewer" => "checks results and diffs",
        _ => info.description,
    }
}

/// A Claude model by its tier; other families by their id.
fn tier_label(model: &Model) -> String {
    match classify(model) {
        Some(class) if class.family == Family::Claude => match class.tier {
            Tier::Strong => "Opus".into(),
            Tier::Mid => "Sonnet".into(),
            Tier::Light => "Haiku".into(),
        },
        _ => model.id.to_string(),
    }
}

/// Where a role's model comes from, as its muted tag says it.
fn source_tag(info: &RoleInfo) -> String {
    match (info.source, &info.model) {
        (RoleSource::Configured, _) => "config.json".into(),
        (RoleSource::Derived, Some(model)) if info.role == "lead" => format!("newest {}", tier_label(model)),
        (RoleSource::Derived, _) => "mixed by task".into(),
        (RoleSource::Inherited, _) => "same as lead".into(),
        (RoleSource::Unavailable, _) => "nothing signed in".into(),
    }
}

/// `4 · 20`, `local` for local servers, `—` without a model.
fn price(model: Option<&Model>) -> String {
    match model {
        None => "—".into(),
        Some(model) if model.provider.as_ref() == discovery::OLLAMA || model.provider.as_ref() == discovery::LM_STUDIO => {
            "local".into()
        }
        Some(model) => format!("{} · {}", per_million(model.pricing.input), per_million(model.pricing.output)),
    }
}

/// `provider/id`, the selector the picker and `roles` use.
fn selector(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

/// Efforts a selector can end in (`:high`, `:off`).
const EFFORT_SUFFIXES: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The selector to save when `picked` replaces `configured`: a single
/// configured model's effort suffix is kept (local ids keep their `:30b`).
fn replacement(configured: Option<&str>, picked: &str) -> String {
    let effort = configured
        .filter(|configured| !configured.contains(','))
        .and_then(|configured| configured.trim().rsplit_once(':'))
        .map(|(_, suffix)| suffix)
        .filter(|suffix| EFFORT_SUFFIXES.contains(suffix));
    match effort {
        Some(effort) => format!("{picked}:{effort}"),
        None => picked.to_string(),
    }
}

struct Loaded {
    roles: Vec<RoleInfo>,
    routing: Routing,
    defaults: Defaults,
    all: Arc<[Model]>,
    /// The models that have a credential, for the picker.
    available: Vec<Model>,
    agent_dir: PathBuf,
}

fn load() -> anyhow::Result<Loaded> {
    let catalog = native::catalog()?;
    let auth = native::auth()?;
    let agent_dir = native::agent_dir().ok_or_else(|| anyhow::anyhow!("no configuration directory"))?;
    Ok(Loaded {
        roles: native::roles()?,
        routing: dove_agent::load_routing(&agent_dir),
        defaults: dove_agent::load_defaults(&agent_dir),
        available: catalog.available(&*auth),
        all: catalog.all(),
        agent_dir,
    })
}

/// A Defaults row's control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Thinking,
    Leading,
    Approval,
}

pub struct ModelsPage {
    loaded: Option<Loaded>,
    loading: bool,
    error: Option<SharedString>,
    /// Each role chip's window bounds, for the picker to rise from.
    chips: Vec<Rc<Cell<Bounds<Pixels>>>>,
    browse_button: Rc<Cell<Bounds<Pixels>>>,
    /// The picker and the role it assigns (`None`: browsing).
    picker: Option<(Entity<ModelPicker>, Option<usize>, Subscription)>,
    picker_closed: Option<Instant>,
    hovered: Option<usize>,
    generation: u64,
    load_task: Option<Task<()>>,
    /// The roles card's view as the user set it; `None` follows whether
    /// they have flows.
    view: Option<RolesView>,
    flows: Entity<FlockFlows>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ModelsPageEvent> for ModelsPage {}

impl ModelsPage {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let flows = cx.new(FlockFlows::new);
        let subscriptions = vec![
            cx.subscribe(&flows, |_, _, event: &FlockFlowsEvent, cx| match event {
                FlockFlowsEvent::Edit(id) => cx.emit(ModelsPageEvent::EditFlow(id.clone())),
            }),
            cx.observe(&flows, |_, _, cx| cx.notify()),
        ];
        Self {
            loaded: None,
            loading: true,
            error: None,
            chips: Vec::new(),
            browse_button: Rc::default(),
            picker: None,
            picker_closed: None,
            hovered: None,
            generation: 0,
            load_task: None,
            view: None,
            flows,
            _subscriptions: subscriptions,
        }
    }

    /// Read the roles, routing and defaults, and the flows, again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.flows.update(cx, |flows, cx| flows.reload(cx));
        self.reload_roles(cx);
    }

    fn reload_roles(&mut self, cx: &mut Context<Self>) {
        let work = cx.background_executor().spawn(async { load().map_err(|err| format!("{err:#}")) });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.load_task = None;
                if this.loading {
                    this.generation += 1;
                }
                this.loading = false;
                match result {
                    Ok(loaded) => {
                        this.chips.resize_with(loaded.roles.len(), Rc::default);
                        this.loaded = Some(loaded);
                        this.error = None;
                    }
                    Err(err) => this.error = Some(format!("Flock's roles can't be read: {err}").into()),
                }
                cx.notify();
            });
        }));
    }

    /// Esc: close the template picker or the model picker. `false` when
    /// neither was open.
    pub fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.flows.update(cx, |flows, cx| flows.escape(cx)) {
            return true;
        }
        if self.picker.take().is_none() {
            return false;
        }
        self.picker_closed = Some(Instant::now());
        cx.notify();
        true
    }

    /// The sheet is closing or leaving the page.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.picker = None;
        self.flows.update(cx, |flows, cx| flows.close(cx));
        cx.notify();
    }

    /// The card's view: the user's choice, else Advanced once they have flows.
    fn view(&self, cx: &App) -> RolesView {
        self.view.unwrap_or_else(|| match self.flows.read(cx).in_use() {
            Some(true) => RolesView::Advanced,
            _ => RolesView::Basic,
        })
    }

    fn set_view(&mut self, view: RolesView, cx: &mut Context<Self>) {
        self.view = Some(view);
        cx.notify();
    }

    /// Save a config change off the UI thread, then read the page again.
    fn save(&mut self, work: impl FnOnce(&std::path::Path) -> anyhow::Result<()> + Send + 'static, cx: &mut Context<Self>) {
        let Some(agent_dir) = self.loaded.as_ref().map(|loaded| loaded.agent_dir.clone()) else { return };
        let work = cx.background_executor().spawn(async move { work(&agent_dir).map_err(|err| format!("{err:#}")) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.error = Some(format!("The change wasn't saved: {err}").into());
                }
                this.reload_roles(cx);
                AgentStore::global(cx).update(cx, |store, cx| store.refresh_flock(cx));
            });
        })
        .detach();
    }

    fn set_routing(&mut self, routing: Routing, cx: &mut Context<Self>) {
        let Some(loaded) = &mut self.loaded else { return };
        if loaded.routing == routing {
            return;
        }
        // The radio moves at once; the roles follow when they are read.
        loaded.routing = routing;
        self.save(move |dir| dove_agent::save_routing(dir, routing), cx);
        cx.notify();
    }

    fn set_role(&mut self, role: usize, picked: Option<String>, cx: &mut Context<Self>) {
        let Some(info) = self.loaded.as_ref().and_then(|loaded| loaded.roles.get(role)) else { return };
        let name = info.role;
        let selector = picked.map(|picked| replacement(info.configured.as_deref(), &picked));
        self.save(move |dir| dove_agent::save_role(dir, name, selector.as_deref()), cx);
    }

    fn set_default(&mut self, which: Choice, option: usize, cx: &mut Context<Self>) {
        let Some(loaded) = &mut self.loaded else { return };
        match which {
            Choice::Thinking => {
                let effort = THINKING[option].0;
                loaded.defaults.thinking = effort;
                self.save(move |dir| dove_agent::save_thinking(dir, effort), cx);
            }
            Choice::Leading => {
                let level = LEADING[option].0;
                loaded.defaults.flock_thinking = level;
                self.save(move |dir| dove_agent::save_flock_thinking(dir, level), cx);
            }
            Choice::Approval => {
                let mode = APPROVALS[option].0;
                loaded.defaults.approval = mode;
                self.save(move |dir| dove_agent::save_approval_mode(dir, mode), cx);
            }
        }
        cx.notify();
    }

    fn toggle_compaction(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = &mut self.loaded else { return };
        let enabled = !loaded.defaults.compaction;
        loaded.defaults.compaction = enabled;
        self.save(move |dir| dove_agent::save_compaction(dir, enabled), cx);
        cx.notify();
    }

    fn toggle_heads_up(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = &mut self.loaded else { return };
        let on = !loaded.defaults.computer_heads_up;
        loaded.defaults.computer_heads_up = on;
        self.save(move |dir| dove_agent::save_computer_heads_up(dir, on), cx);
        cx.notify();
    }

    /// Open the picker over `role`'s chip (or, for `None`, over Browse with
    /// every model), or close it.
    fn toggle_picker(&mut self, role: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            cx.notify();
            return;
        }
        if self.picker_closed.take().is_some_and(|at| at.elapsed() < PICKER_REOPEN) {
            return;
        }
        let Some(loaded) = &self.loaded else { return };
        let info = |model: &Model| ModelInfo {
            id: selector(model).into(),
            name: model.name.clone(),
            provider: Some(model.provider.clone()),
        };
        let (models, current, anchor): (Vec<ModelInfo>, Option<Arc<str>>, Bounds<Pixels>) = match role {
            Some(ix) => {
                let Some(row) = loaded.roles.get(ix) else { return };
                (
                    loaded.available.iter().map(info).collect(),
                    row.model.as_ref().map(|model| selector(model).into()),
                    self.chips.get(ix).map(|chip| chip.get()).unwrap_or_default(),
                )
            }
            None => (loaded.all.iter().map(info).collect(), None, self.browse_button.get()),
        };
        if models.is_empty() {
            return;
        }
        let picker = cx.new(|cx| ModelPicker::new(models, current, anchor, window, cx));
        let subscription = cx.subscribe_in(&picker, window, move |this, picker, event: &ModelPickerEvent, _, cx| {
            if !this.picker.as_ref().is_some_and(|(open, ..)| open == picker) {
                return;
            }
            if let (ModelPickerEvent::Selected(id), Some(role)) = (event, role) {
                this.set_role(role, Some(id.to_string()), cx);
            }
            this.picker = None;
            this.picker_closed = Some(Instant::now());
            cx.notify();
        });
        self.picker = Some((picker, role, subscription));
        cx.notify();
    }

    // Drawing.

    /// The header's Browse N models.
    pub fn header_action(&mut self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.loaded.as_ref()?.all.len();
        let hover = t.hover_bg;
        let bounds = self.browse_button.clone();
        Some(
            div()
                .relative()
                .flex_none()
                .child(
                    outline_button("models-browse", t)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_picker(None, window, cx)))
                        .child(Icon::new(IconName::Layers).size(px(13.)).text_color(t.text))
                        .child(format!("Browse {} models", thousands(count))),
                )
                .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
                .into_any_element(),
        )
    }

    fn section_head(label: &'static str, note: Option<&'static str>, t: &Tokens) -> Div {
        h_flex()
            .flex_none()
            .w_full()
            .gap(px(8.))
            .child(section_label(label, t))
            .child(div().flex_1())
            .children(note.map(|note| div().text_size(px(12.)).text_color(t.text_muted).child(note)))
    }

    fn render_routing(&self, routing: Routing, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let count = ROUTINGS.len();
        let mut body = card(t).flex_none();
        for (ix, (option, title, description)) in ROUTINGS.into_iter().enumerate() {
            let selected = option == routing;
            let hover = t.hover_bg;
            let radio = div().flex_none().size(px(RADIO)).rounded_full().map(|radio| {
                if selected {
                    radio.bg(t.accent)
                } else {
                    radio.border(px(RADIO_STROKE)).border_color(t.line_number)
                }
            });
            body = body.child(
                h_flex()
                    .id(("models-routing", ix))
                    .w_full()
                    .items_start()
                    .gap(px(12.))
                    .py(px(9.))
                    .px(px(16.))
                    .when(ix == 0, |row| row.rounded_t(t.radius_popover - px(1.)))
                    .when(ix + 1 == count, |row| row.rounded_b(t.radius_popover - px(1.)))
                    .when(ix + 1 < count, |row| row.border_b_1().border_color(t.border))
                    .map(|row| {
                        if selected {
                            row.bg(t.accent_tint)
                        } else {
                            row.cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_routing(option, cx)))
                        }
                    })
                    .child(div().flex_none().pt(px(2.)).child(radio))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(t.ui_size)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(title),
                            )
                            .child(div().text_size(px(12.)).text_color(t.text_secondary).child(description)),
                    ),
            );
        }
        body
    }

    fn render_role(&self, ix: usize, info: &RoleInfo, last: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let pinned = info.configured.is_some();
        let hovered = self.hovered == Some(ix);
        // The lead and pinned roles choose their model; the rest follow.
        let own = pinned || info.role == "lead";
        let bounds = self.chips.get(ix).cloned().unwrap_or_default();
        let hover = t.hover_bg;
        let open = self.picker.as_ref().is_some_and(|(_, role, _)| *role == Some(ix));
        let chip_bg = if own { t.panel_bg } else { t.raised_bg };
        let (chip_label, chip_color): (String, Hsla) = match &info.model {
            Some(model) => (model.id.to_string(), if own { t.text } else { t.text_secondary }),
            None => ("no model".into(), t.text_muted),
        };
        // `API` on an Anthropic API model the Claude subscription also offers.
        let tag = info.model.as_ref().zip(self.loaded.as_ref()).and_then(|(model, loaded)| {
            model_picker::twin_tag(&model.provider, &model.id, |twin, id| {
                loaded.available.iter().any(|other| &*other.provider == twin && &*other.id == id)
            })
        });
        let chip = div()
            .relative()
            .flex_none()
            .child(
                h_flex()
                    .id(("models-chip", ix))
                    .gap(px(7.))
                    .pl(px(6.))
                    .pr(px(9.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .bg(if open { hover } else { chip_bg })
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_picker(Some(ix), window, cx)))
                    .children(info.model.as_ref().map(|model| provider_tile(&model.provider, &model.name, CHIP_LOGO, true, t)))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(chip_color)
                            .child(chip_label),
                    )
                    .children(tag.map(|tag| model_picker::tag_chip(tag, t)))
                    .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted)),
            )
            .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full());
        let reset = (pinned && hovered).then(|| {
            div()
                .id(("models-reset", ix))
                .flex_none()
                .cursor_pointer()
                .hover(|style| style.opacity(0.75))
                .text_size(px(11.5))
                .text_color(t.accent)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_role(ix, None, cx)))
                .child("Reset")
        });
        h_flex()
            .id(("models-role", ix))
            .w_full()
            .gap(px(12.))
            .py(px(9.))
            .px(px(16.))
            .when(!last, |row| row.border_b_1().border_color(t.border))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let now = hovered.then_some(ix);
                if this.hovered != now && (*hovered || this.hovered == Some(ix)) {
                    this.hovered = now;
                    cx.notify();
                }
            }))
            .when(pinned, |row| {
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| this.set_role(ix, None, cx)),
                )
            })
            .child(
                v_flex()
                    .flex_none()
                    .w(px(ROLE_WIDTH))
                    .gap(px(2.))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(t.ui_size)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(info.role),
                    )
                    .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(role_subtitle(info))),
            )
            .child(chip)
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(source_tag(info)))
            .children(reset)
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(price(info.model.as_ref())),
            )
            .into_any_element()
    }

    /// The frame's small segmented control: a hairline track, the
    /// selected segment on the hover tint.
    fn segmented(&self, which: Choice, labels: &[&'static str], selected: usize, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let hover_text = t.text_secondary;
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .border_1()
            .border_color(t.border)
            .children(labels.iter().enumerate().map(|(option, label)| {
                let active = option == selected;
                div()
                    .id(ElementId::NamedInteger(
                        match which {
                            Choice::Thinking => "models-thinking".into(),
                            Choice::Leading => "models-leading".into(),
                            Choice::Approval => "models-approval".into(),
                        },
                        option as u64,
                    ))
                    .px(px(9.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .text_size(px(11.5))
                    .map(|segment| {
                        if active {
                            segment.bg(t.hover_bg).font_weight(FontWeight::MEDIUM).text_color(t.text)
                        } else {
                            segment
                                .text_color(t.text_muted)
                                .cursor_pointer()
                                .hover(move |style| style.text_color(hover_text))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_default(which, option, cx)))
                        }
                    })
                    .child(*label)
            }))
    }

    /// The frame's toggle: the knob springs across, the track eases to the
    /// accent.
    fn toggle(
        &self,
        id: &'static str,
        on: bool,
        flip: fn(&mut Self, &mut Context<Self>),
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let track_off = t.text_muted.opacity(0.45);
        let track_on = t.accent;
        let knob = knob_color(t);
        let shadow = t.shadow;
        let travel = TOGGLE_WIDTH - TOGGLE_KNOB - 4.;
        div()
            .id(id)
            .relative()
            .flex_none()
            .w(px(TOGGLE_WIDTH))
            .h(px(TOGGLE_HEIGHT))
            .rounded(px(TOGGLE_HEIGHT / 2.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| flip(this, cx)))
            .with_spring(
                ElementId::Name(format!("{id}-knob").into()),
                SpringAnimation::new(motion::spring_move()).to(on),
                move |track, phase| {
                    track.bg(phase.interpolate_clamped(track_off, track_on)).child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(2. + travel * phase.0.clamp(0., 1.)))
                            .size(px(TOGGLE_KNOB))
                            .rounded_full()
                            .bg(knob)
                            .shadow(vec![small_shadow(shadow, 2.)]),
                    )
                },
            )
    }

    fn default_row(title: &'static str, description: &'static str, control: impl IntoElement, last: bool, t: &Tokens) -> Div {
        h_flex()
            .w_full()
            .gap(px(12.))
            .py(px(11.))
            .px(px(16.))
            .when(!last, |row| row.border_b_1().border_color(t.border))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(div().text_size(t.ui_size).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(description)),
            )
            .child(control)
    }

    /// The roles card's header: "Roles" or "Flows", and the Basic /
    /// Advanced toggle.
    fn card_header(&self, view: RolesView, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let hover_text = t.text_secondary;
        let toggle = h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border)
            .children(VIEWS.iter().enumerate().map(|(ix, (option, label))| {
                let option = *option;
                let active = option == view;
                div()
                    .id(("models-view", ix))
                    .w(px(TOGGLE_SEGMENT))
                    .py(px(4.))
                    .flex()
                    .justify_center()
                    .rounded(px(6.))
                    .text_size(px(12.5))
                    .map(|segment| {
                        if active {
                            segment.bg(t.hover_bg).font_weight(FontWeight::MEDIUM).text_color(t.text)
                        } else {
                            segment
                                .text_color(t.text_muted)
                                .cursor_pointer()
                                .hover(move |style| style.text_color(hover_text))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_view(option, cx)))
                        }
                    })
                    .child(*label)
            }));
        let (title, note) = match view {
            RolesView::Basic => ("Roles", Some("$ per M tokens in · out")),
            RolesView::Advanced => ("Flows", None),
        };
        h_flex()
            .w_full()
            .gap(px(12.))
            .px(px(if view == RolesView::Basic { 16. } else { 20. }))
            .py(px(10.))
            .when(view == RolesView::Basic, |header| header.border_b_1().border_color(t.border))
            .child(div().text_size(px(13.5)).text_color(t.text_muted).child(title))
            .child(div().flex_1())
            .children(note.map(|note| div().text_size(px(11.5)).text_color(t.text_muted).child(note)))
            .child(toggle)
    }
}

impl Render for ModelsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let page = v_flex().w_full().flex_1().gap(px(12.));
        if self.loading {
            return page.child(super::page_status("Reading Flock's roles…", true, &t));
        }
        let Some(loaded) = &self.loaded else {
            let error = self.error.clone().unwrap_or_default();
            return page.child(div().w_full().py(px(40.)).text_size(t.ui_size).text_color(t.danger).child(error));
        };
        let routing = loaded.routing;
        let defaults = loaded.defaults.clone();
        let roles = loaded.roles.clone();
        let config = loaded.agent_dir.join("config.json");
        let mut index = 0;

        let view = self.view(cx);
        let mut role_card = card(&t).flex_none().child(self.card_header(view, &t, cx));
        match view {
            RolesView::Basic => {
                let count = roles.len();
                for (ix, info) in roles.iter().enumerate() {
                    let row = self.render_role(ix, info, ix + 1 == count, &t, cx);
                    role_card = role_card.child(surface::enter(row, "models-enter", self.generation, &mut index, cx));
                }
            }
            RolesView::Advanced => {
                role_card = role_card.child(div().w_full().px(px(20.)).pt(px(4.)).pb(px(20.)).child(self.flows.clone()));
            }
        }
        let thinking = self.segmented(
            Choice::Thinking,
            &THINKING.map(|(_, label)| label),
            thinking_segment(defaults.thinking),
            &t,
            cx,
        );
        let leading =
            self.segmented(Choice::Leading, &LEADING.map(|(_, label)| label), leading_segment(defaults.flock_thinking), &t, cx);
        let approval_ix = APPROVALS.iter().position(|(mode, _)| *mode == defaults.approval).unwrap_or(1);
        let approval = self.segmented(Choice::Approval, &APPROVALS.map(|(_, label)| label), approval_ix, &t, cx);
        let compaction = self.toggle("models-compaction", defaults.compaction, Self::toggle_compaction, &t, cx);
        let heads_up = self.toggle("models-heads-up", defaults.computer_heads_up, Self::toggle_heads_up, &t, cx);
        let defaults_card = card(&t)
            .flex_none()
            .child(Self::default_row("Thinking", "How hard models reason before answering.", thinking, false, &t))
            .child(Self::default_row(
                "Leading agents",
                "How hard a lead thinks once it has handed work out. Its agents do the thinking then.",
                leading,
                false,
                &t,
            ))
            .child(Self::default_row("Ask before", "When Flock stops for your approval.", approval, false, &t))
            .child(Self::default_row(
                "Compact long sessions",
                "Summarize older turns when the context runs low.",
                compaction,
                false,
                &t,
            ))
            .child(Self::default_row(
                "Heads-up before using your computer",
                "Before Flock first clicks or types in a window, show what it will do and wait 3 seconds.",
                heads_up,
                true,
                &t,
            ));

        page.children(self.error.clone().map(|error| div().text_size(t.row_size).text_color(t.danger).child(error)))
            .child(Self::section_head("Routing", None, &t))
            .child(self.render_routing(routing, &t, cx))
            .child(role_card)
            .child(Self::section_head("Defaults", None, &t))
            .child(defaults_card)
            .child(div().flex_1())
            .child(foot_note(
                IconName::FileText,
                format!("Saved to {}. Running agents pick changes up on their next turn.", config_label(&config)),
                &t,
            ))
            .children(self.picker.as_ref().map(|(picker, ..)| picker.clone()))
    }
}

/// `%APPDATA%\dove\agent\config.json` on Windows, `~/…` elsewhere.
fn config_label(path: &std::path::Path) -> String {
    if cfg!(windows)
        && let Some(appdata) = std::env::var_os("APPDATA")
        && let Ok(rest) = path.strip_prefix(&appdata)
    {
        return format!("%APPDATA%\\{}", rest.display());
    }
    crate::panes::home_relative(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    fn model(provider: &str, id: &str, input: f64, output: f64) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            api: dove_llm::Api::AnthropicMessages,
            base_url: "".into(),
            context_window: 200_000,
            max_tokens: 64_000,
            images: true,
            thinking: None,
            pricing: dove_llm::Pricing { input, output, cache_read: 0., cache_write: 0. },
            compat: Default::default(),
            headers: Vec::new(),
        }
    }

    fn role(role: &'static str, source: RoleSource, configured: Option<&str>) -> RoleInfo {
        RoleInfo {
            role,
            description: "",
            configured: configured.map(str::to_owned),
            model: Some(model("anthropic", "claude-opus-5-5", 4., 20.)),
            source,
        }
    }

    #[test]
    fn roles_read_as_the_frame() {
        assert_eq!(price(Some(&model("anthropic", "claude-opus-5-5", 4., 20.))), "4 · 20");
        assert_eq!(price(Some(&model("ollama", "qwen3-coder:30b", 0., 0.))), "local");
        assert_eq!(price(None), "—");
        assert_eq!(source_tag(&role("lead", RoleSource::Derived, None)), "newest Opus");
        assert_eq!(source_tag(&role("worker", RoleSource::Inherited, None)), "same as lead");
        assert_eq!(source_tag(&role("runner", RoleSource::Derived, None)), "mixed by task");
        assert_eq!(source_tag(&role("reviewer", RoleSource::Configured, Some("anthropic/claude-opus-5-5"))), "config.json");
        assert_eq!(role_subtitle(&role("runner", RoleSource::Derived, None)), "fast lookups and chores");
    }

    #[test]
    fn pinned_efforts_survive_a_new_pick_and_segments_take_the_nearest_level() {
        assert_eq!(replacement(Some("anthropic/claude-opus-5-5:max"), "anthropic/claude-sonnet-5"), "anthropic/claude-sonnet-5:max");
        assert_eq!(replacement(Some("ollama/qwen3-coder:30b"), "ollama/llama4"), "ollama/llama4");
        assert_eq!(replacement(Some("a/x:high, b/y"), "c/z"), "c/z");
        assert_eq!(replacement(None, "c/z"), "c/z");
        assert_eq!(thinking_segment(Thinking::Off), 0);
        assert_eq!(thinking_segment(Thinking::Level(Effort::XHigh)), 3);
        assert_eq!(thinking_segment(Thinking::Level(Effort::Minimal)), 1);
        assert_eq!(thinking_segment(Thinking::Auto), 5);
        assert!(THINKING.iter().enumerate().all(|(at, (thinking, _))| thinking_segment(*thinking) == at));
        assert_eq!(config_label(std::path::Path::new("/nowhere/config.json")), "/nowhere/config.json");
    }
}
