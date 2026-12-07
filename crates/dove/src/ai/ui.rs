//! The pieces of Settings › AI and models, Agents and Tools and MCP servers
//! that the row kit doesn't have: model selects that open the
//! [`ModelPicker`], the starred models, the permission section's header,
//! "Always asks", the month's spend and the budget field, and the team's
//! rows (each role's model and its definition, roles of your own, Add a
//! role).

use std::{path::PathBuf, sync::Arc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{
    budget::{self, money},
    dialog::{self, Dialog},
    models,
    picker::{ModelPicker, ModelPickerEvent},
};
use crate::{
    actions::ShowCodeView,
    panes::PaneDeps,
    settings::store::{self, RowCx, Scope},
    tasks::{self, ModelChoice},
    theme::{Tokens, tokens, with_alpha},
};

// ----- Small shared pieces -----

/// The logo for a provider: its brand where dove has one, a grid for a
/// gateway, a bot for a model on this computer, else a globe.
pub fn brand(provider: &str, t: &Tokens) -> AnyElement {
    match crate::chrome::provider_logo::logo("", Some(provider)) {
        Some(path) if provider != "openrouter" && !provider.starts_with("ollama") => {
            let size = if provider.starts_with("anthropic") { 12. } else { 14. };
            div().flex_none().w(px(19.)).flex().justify_center().child(svg().path(path).size(px(size)).text_color(t.text)).into_any_element()
        }
        _ => {
            let (icon, size) = if is_gateway(provider) {
                (IconName::LayoutGrid, 19.)
            } else if super::is_local_provider(provider) {
                (IconName::Bot, 19.)
            } else {
                (IconName::Globe, 15.)
            };
            div().flex_none().w(px(19.)).flex().justify_center().child(Icon::new(icon).size(px(size)).text_color(t.text)).into_any_element()
        }
    }
}

/// A model's logo: its maker's (Gemini through OpenRouter shows Gemini's),
/// else its provider's.
pub fn model_brand(choice: &ModelChoice, t: &Tokens) -> AnyElement {
    match maker(&choice.name) {
        Some(maker) => brand(maker, t),
        None => brand(&choice.provider, t),
    }
}

/// The provider a model comes from by its name, when it is one of the big
/// three.
fn maker(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase();
    if ["claude", "opus", "sonnet", "haiku"].iter().any(|word| name.starts_with(word)) {
        Some("anthropic")
    } else if name.starts_with("gpt") || name.starts_with("o3") || name.starts_with("o4") || name.starts_with("codex") {
        Some("openai")
    } else if name.starts_with("gemini") {
        Some("google")
    } else {
        None
    }
}

/// A gateway serves many makers' models through one key.
pub fn is_gateway(provider: &str) -> bool {
    matches!(provider, "openrouter" | "vercel-ai-gateway" | "cloudflare-ai-gateway" | "requesty" | "litellm" | "kilo" | "zenmux" | "aimlapi" | "nanogpt" | "opencode-zen")
}

/// Whether a row names the model's provider after it: not when the model
/// comes from its own maker (Opus from Anthropic).
pub fn shows_provider(choice: &ModelChoice) -> bool {
    maker(&choice.name).is_none_or(|maker| !choice.provider.starts_with(maker))
}

/// A context window as the design writes it: 200K, 128K, 1M.
pub fn context_label(tokens: u32) -> String {
    if tokens == 0 {
        return String::new();
    }
    let base = if tokens.is_multiple_of(1024) { 1024. } else { 1000. };
    let tokens = f64::from(tokens);
    if tokens >= base * base {
        format!("{}M", (tokens / (base * base)).round())
    } else {
        format!("{}K", (tokens / base).round())
    }
}

/// A price per million tokens: $15, $0.30, free.
pub fn price_label(price: Option<f64>) -> String {
    match price {
        Some(price) if price > 0. => format!("${}", money(price)),
        _ => "free".into(),
    }
}

/// A star: yellow and filled when on.
pub fn star(on: bool, size: f32, t: &Tokens) -> AnyElement {
    if on {
        svg().path("icons/brand/star.svg").size(px(size)).text_color(t.yellow).into_any_element()
    } else {
        Icon::new(IconName::Star).size(px(size)).text_color(t.text_faint).into_any_element()
    }
}

/// "low" → "Low".
pub fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A section's title row with something at its right (the design's "t"
/// rows: 12.5 semibold title, then a spacer).
pub fn section_header(title: impl Into<SharedString>, right: impl IntoElement, t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .w_full()
        .px(px(4.))
        .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_secondary).child(title.into()))
        .child(div().flex_1())
        .child(right)
}

/// An outlined small button with an optional leading icon ("+ Add a
/// provider", "Manage").
pub fn small_button(id: impl Into<ElementId>, icon: Option<IconName>, text: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .pl(px(if icon.is_some() { 8. } else { 9. }))
        .pr(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.veil(0x24))
        .cursor_pointer()
        .hover(|this| this.bg(t.veil(0x0a)))
        .when_some(icon, |this, icon| this.child(Icon::new(icon).size(px(15.)).text_color(t.text)))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child(text.into()))
}

/// Open `path` in the editor and show the Code view.
pub fn open_file(path: PathBuf, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx)).ok();
        window.dispatch_action(Box::new(ShowCodeView), cx);
    });
}

// ----- Model selects -----

/// What a model select sets.
#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    /// Chat and new tasks: the lead.
    Lead,
    /// Worker, Reviewer and Tester at once.
    Agents,
    /// A registry setting holding a selector (suggestions, titles).
    Setting(&'static str),
    /// One role of the team.
    Role(&'static str),
    /// A role of the user's own: its definition file.
    Custom(PathBuf),
}

const AGENT_ROLES: &[&str] = &["worker", "reviewer", "runner"];

impl Job {
    fn current(&self, cx: &mut App) -> Option<Arc<str>> {
        match self {
            Job::Lead => models::role_model("lead", cx),
            Job::Agents => models::role_model("worker", cx),
            Job::Setting(id) => Some(store::get::<String>(id, None)).filter(|id| !id.is_empty()).map(Arc::from),
            Job::Role(role) => models::role_model(role, cx),
            Job::Custom(path) => custom_roles(cx).into_iter().find(|role| role.path == *path).and_then(|role| role.model),
        }
    }

    fn apply(&self, model: Arc<str>, cx: &mut App) {
        match self {
            Job::Lead => models::set_roles(&["lead"], Some(model), cx),
            Job::Agents => models::set_roles(AGENT_ROLES, Some(model), cx),
            Job::Setting(id) => store::set(id, &Scope::User, Some(Value::from(&*model)), cx),
            Job::Role(role) => {
                let roles: &'static [&'static str] = match *role {
                    "lead" => &["lead"],
                    "worker" => &["worker"],
                    "reviewer" => &["reviewer"],
                    _ => &["runner"],
                };
                models::set_roles(roles, Some(model), cx)
            }
            Job::Custom(path) => set_custom_model(path.clone(), model, cx),
        }
    }
}

/// The open model picker: which select opened it.
#[derive(Default)]
struct OpenPicker {
    key: Option<SharedString>,
    picker: Option<Entity<ModelPicker>>,
    _events: Option<Subscription>,
}

impl Global for OpenPicker {}

/// Close the open model picker; `false` when none was.
pub fn close_open_picker(cx: &mut App) -> bool {
    let open = cx.try_global::<OpenPicker>().is_some_and(|open| open.key.is_some());
    if open {
        close_picker(cx);
    }
    open
}

fn close_picker(cx: &mut App) {
    cx.set_global(OpenPicker::default());
    cx.refresh_windows();
}

fn open_picker(key: SharedString, job: Job, window: &mut Window, cx: &mut App) {
    if cx.try_global::<OpenPicker>().is_some_and(|open| open.key.as_ref() == Some(&key)) {
        close_picker(cx);
        return;
    }
    let current = job.current(cx);
    let picker = cx.new(|cx| ModelPicker::new(current, None, window, cx));
    let here = window.window_handle();
    // The dialog opens over the picker's window, once this event is done.
    let open_dialog = move |step: Dialog, cx: &mut App| {
        cx.defer(move |cx| {
            let _ = here.update(cx, |_, window, cx| dialog::open(step, window, cx));
        })
    };
    let events = cx.subscribe(&picker, move |_, event: &ModelPickerEvent, cx| match event {
        ModelPickerEvent::Picked(model) => {
            job.apply(model.clone(), cx);
            close_picker(cx);
        }
        ModelPickerEvent::AddProvider => {
            close_picker(cx);
            open_dialog(Dialog::catalog(), cx);
        }
        ModelPickerEvent::Connect(provider) => {
            close_picker(cx);
            open_dialog(Dialog::connect(provider.clone()), cx);
        }
        ModelPickerEvent::Dismissed => close_picker(cx),
        ModelPickerEvent::Effort(_) => {}
    });
    cx.set_global(OpenPicker { key: Some(key), picker: Some(picker), _events: Some(events) });
    cx.refresh_windows();
}

/// A model select: the model's logo, name and provider, and a chevron;
/// a click opens the picker under it.
pub fn model_select(key: impl Into<SharedString>, job: Job, window: &mut Window, cx: &mut App) -> AnyElement {
    let _ = window;
    let key: SharedString = key.into();
    let t = tokens(cx);
    let current = job.current(cx);
    let choice = current.as_deref().and_then(|id| models::choice(id, cx));
    let open = cx.try_global::<OpenPicker>().filter(|open| open.key.as_ref() == Some(&key)).and_then(|open| open.picker.clone());
    let face_key = key.clone();
    let face = div()
        .id(ElementId::Name(format!("model-{key}").into()))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .pl(px(10.))
        .pr(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(t.veil(0x0f))
        .border_1()
        .border_color(if open.is_some() { t.blue } else { t.veil(0x1a) })
        .cursor_pointer()
        .hover(|this| this.bg(t.veil(0x14)))
        .map(|this| match &choice {
            Some(choice) => this
                .child(model_brand(choice, &t))
                .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(choice.name.clone()))
                .when(shows_provider(choice), |this| {
                    this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(choice.group.clone()))
                }),
            None => this.child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_muted).child(match current {
                Some(selector) => SharedString::from(selector.to_string()),
                None => "Choose a model".into(),
            })),
        })
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
        .on_click(move |_, window, cx| open_picker(face_key.clone(), job.clone(), window, cx));
    div()
        .relative()
        .flex_none()
        .child(face)
        .when_some(open, |this, picker| this.child(crate::pages::settings::kit::drop_down(picker)))
        .into_any_element()
}

/// Settings › AI and models › Which model does what: Chat and new tasks.
pub fn chat_model(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    model_select(row.setting.id, Job::Lead, window, cx)
}

/// … Agents: Worker, Reviewer and Tester together.
pub fn agents_model(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    model_select(row.setting.id, Job::Agents, window, cx)
}

/// … Suggestions while typing, Titles and summaries.
pub fn setting_model(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    model_select(row.setting.id, Job::Setting(row.setting.id), window, cx)
}

// ----- Starred models -----

/// The starred models as chips, right-aligned and wrapping, each with ×.
pub fn starred_chips(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let starred = super::starred(cx);
    let chips: Vec<AnyElement> = starred
        .iter()
        .map(|id| {
            let choice = models::choice(id, cx);
            let remove = id.clone();
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .pl(px(7.))
                .pr(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(t.veil(0x12))
                .map(|this| match &choice {
                    Some(choice) => this
                        .child(model_brand(choice, &t))
                        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child(choice.name.clone()))
                        .when(shows_provider(choice), |this| {
                            this.child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.text_muted).child(choice.group.clone()))
                        }),
                    // Starred, but its provider isn't connected now.
                    None => this.child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(id.clone())),
                })
                .child(
                    div()
                        .id(SharedString::from(format!("unstar-{id}")))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| super::toggle_star(&remove, cx))
                        .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)),
                )
                .into_any_element()
        })
        .collect();
    div()
        .flex()
        .flex_wrap()
        .justify_end()
        .items_center()
        .gap(px(6.))
        .w(px(330.))
        .flex_none()
        .when(chips.is_empty(), |this| this.child(div().text_size(px(12.)).text_color(t.text_muted).child("None yet")))
        .children(chips)
        .into_any_element()
}

// ----- Agents › What agents may do -----

/// "What agents may do … New tasks start in: Ask": a click switches how new
/// tasks start between Ask and Always allow.
pub fn permissions_header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let permission = tasks::default_permission(cx);
    let next = match permission {
        tasks::Permission::Ask => tasks::Permission::AlwaysAllow,
        tasks::Permission::AlwaysAllow => tasks::Permission::Ask,
    };
    section_header(
        "What agents may do",
        div()
            .id("new-tasks-start")
            .text_size(px(11.5))
            .line_height(px(14.))
            .text_color(t.text_muted)
            .cursor_pointer()
            .hover(|this| this.text_color(t.text_secondary))
            .tooltip(move |window, cx| Tooltip::new(format!("Click to start new tasks in {}", next.label())).build(window, cx))
            .on_click(move |_, _, cx| super::set_new_task_permission(next, cx))
            .child(format!("New tasks start in: {}", permission.label())),
        &t,
    )
    .into_any_element()
}

/// "The team", and the flow whose roles these are: the built-in "Default
/// team" flow runs its tasks with the lead, worker, reviewer and tester.
pub fn team_header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    section_header("The team", div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("used by the Default team flow"), &t).into_any_element()
}

/// "Push or publish: Always asks", which no setting changes.
pub fn always_asks(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .px(px(4.))
        .py(px(4.))
        .child(Icon::new(IconName::Eye).size(px(15.)).text_color(t.yellow))
        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_secondary).child("Always asks"))
        .into_any_element()
}

// ----- AI and models › Spending -----

/// "This month": the spend, the budget, a bar of each provider's share and
/// the providers' amounts.
pub fn spend_meter(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    if cx.try_global::<budget::MonthSpend>().is_none() {
        cx.set_global(budget::MonthSpend::default());
        budget::refresh_spend(cx);
    }
    let total = budget::month_spend(cx);
    let limit = budget::budget(cx);
    let spend = cx.try_global::<budget::MonthSpend>().map(|spend| spend.by_provider.clone()).unwrap_or_default();
    let names = provider_names();
    let colours = [t.blue, t.purple, t.teal, t.pink, t.indigo, t.green];
    let scale = limit.unwrap_or_else(|| total.unwrap_or(0.)).max(f64::EPSILON);
    let parts: Vec<AnyElement> = spend
        .iter()
        .filter(|(_, usd)| *usd > 0.)
        .enumerate()
        .map(|(ix, (_, usd))| {
            div().h_full().w(relative((usd / scale).min(1.) as f32)).bg(colours[ix % colours.len()]).into_any_element()
        })
        .collect();
    let mut by_provider: Vec<String> = spend
        .iter()
        .map(|(provider, usd)| format!("{} ${}", name_of(&names, provider), money(*usd)))
        .collect();
    // "free" only for a provider none of whose models cost anything and
    // that nothing was spent on (a gateway's free models don't make it free).
    let choices = tasks::model_choices(cx);
    for choice in &choices {
        let provider = &*choice.provider;
        let free = choices.iter().filter(|other| &*other.provider == provider).all(|other| other.price.is_none());
        if !free || spend.iter().any(|(spent, _)| spent == provider) {
            continue;
        }
        let line = format!("{} free", name_of(&names, &choice.provider));
        if !by_provider.contains(&line) {
            by_provider.push(line);
        }
    }
    div()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(5.))
        .w(px(260.))
        .flex_none()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(total.map_or_else(|| "…".to_string(), |total| format!("${}", money_cents(total)))),
                )
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(match limit {
                    Some(limit) => format!("of ${} budget", money(limit)),
                    None => "no budget".into(),
                })),
        )
        .child(div().flex().w_full().h(px(4.)).rounded(px(2.)).overflow_hidden().bg(t.veil(0x1a)).children(parts))
        .when(!by_provider.is_empty(), |this| {
            this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(by_provider.join(" · ")))
        })
        .into_any_element()
}

/// Dollars with cents: "12.40".
fn money_cents(usd: f64) -> String {
    format!("{usd:.2}")
}

/// Catalog provider names by id.
pub fn provider_names() -> Vec<(String, String)> {
    dove_llm::catalog::spec::providers().providers.iter().map(|spec| (spec.id.to_string(), spec.name.to_string())).collect()
}

/// A provider's name, short: "Anthropic", not "Anthropic (API key)".
pub fn name_of(names: &[(String, String)], provider: &str) -> String {
    let name = names.iter().find(|(id, _)| id == provider).map_or(provider, |(_, name)| name.as_str());
    name.split(" (").next().unwrap_or(name).to_string()
}

/// The monthly budget's field: "$50"; empty for none. A value that isn't
/// a number is refused and the old one stays.
pub fn budget_field(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let field = budget_input(window, cx);
    let error = cx.try_global::<BudgetInput>().and_then(|input| input.error.clone());
    div()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(4.))
        .flex_none()
        .child(
            div()
                .flex()
                .items_center()
                .w(px(90.))
                .h(px(28.))
                .px(px(10.))
                .rounded(px(6.))
                .bg(t.input_bg)
                .border_1()
                .border_color(if error.is_some() { t.red } else { t.veil(0x1a) })
                .child(Input::new(&field).appearance(false).px_0().py_0().text_size(px(12.5))),
        )
        .when_some(error, |this, error| this.child(div().text_size(px(11.5)).text_color(t.red).child(error)))
        .into_any_element()
}

/// The budget field's state.
struct BudgetInput {
    field: Entity<InputState>,
    error: Option<SharedString>,
    _events: Subscription,
}

impl Global for BudgetInput {}

fn budget_input(window: &mut Window, cx: &mut App) -> Entity<InputState> {
    if let Some(input) = cx.try_global::<BudgetInput>() {
        let field = input.field.clone();
        // Follow the stored value while the field isn't being typed in.
        if !field.read(cx).focus_handle(cx).is_focused(window) && input.error.is_none() {
            let shown = budget::budget(cx).map(|budget| format!("${}", money(budget))).unwrap_or_default();
            if field.read(cx).value() != shown.as_str() {
                field.update(cx, |field, cx| field.set_value(shown, window, cx));
            }
        }
        return field;
    }
    let field = cx.new(|cx| InputState::new(window, cx).placeholder("None"));
    let shown = budget::budget(cx).map(|budget| format!("${}", money(budget))).unwrap_or_default();
    field.update(cx, |field, cx| field.set_value(shown, window, cx));
    let events = cx.subscribe(&field, |field, event: &InputEvent, cx| {
        if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
            let text = field.read(cx).value().to_string();
            let error = match parse_budget(&text) {
                Ok(value) => {
                    budget::set_budget(value, cx);
                    None
                }
                Err(error) => Some(SharedString::from(error)),
            };
            cx.update_global::<BudgetInput, _>(|input, _| input.error = error);
            cx.refresh_windows();
        }
    });
    cx.set_global(BudgetInput { field: field.clone(), error: None, _events: events });
    field
}

/// "$50", "50", "1,200.50" → the amount; "" → no budget.
pub fn parse_budget(text: &str) -> Result<Option<f64>, String> {
    let cleaned: String = text.trim().trim_start_matches('$').chars().filter(|c| *c != ',' && !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Ok(None);
    }
    match cleaned.parse::<f64>() {
        Ok(value) if value.is_finite() && value > 0. => Ok(Some(value)),
        Ok(_) => Err("A budget is more than $0. Clear it for no budget.".into()),
        Err(_) => Err("Type an amount in dollars, like $50.".into()),
    }
}

// ----- Agents › The team -----

/// One role of the team as the design draws it.
struct RoleRow {
    role: &'static str,
    label: &'static str,
    description: &'static str,
    icon: IconName,
    icon_size: f32,
}

const TEAM: [RoleRow; 4] = [
    RoleRow { role: "lead", label: "Lead", description: "Splits your request into steps and hands them to the roles below.", icon: IconName::Bot, icon_size: 19. },
    RoleRow { role: "worker", label: "Worker", description: "Writes the code.", icon: IconName::Pencil, icon_size: 13. },
    RoleRow { role: "reviewer", label: "Reviewer", description: "Reads changes and runs checks.", icon: IconName::Eye, icon_size: 15. },
    RoleRow { role: "runner", label: "Tester", description: "Writes and runs tests.", icon: IconName::FlaskConical, icon_size: 15. },
];

fn role_hue(role: &str, t: &Tokens) -> Hsla {
    match role {
        "lead" => t.blue,
        "worker" => t.pink,
        "reviewer" => t.teal,
        "runner" => t.indigo,
        _ => t.purple,
    }
}

/// A team row: its icon, name (the lead's "plans" tag), what it does, its
/// model and the pencil that opens what it is told.
pub fn team_role(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let role = row.setting.id.rsplit('.').next().unwrap_or("worker");
    let Some(spec) = TEAM.iter().find(|spec| spec.role == role) else { return div().into_any_element() };
    let select = model_select(row.setting.id, Job::Role(spec.role), window, cx);
    let edit_role = spec.role;
    team_row(
        ElementId::Name(format!("team-{role}").into()),
        Icon::new(spec.icon).size(px(spec.icon_size)).text_color(role_hue(spec.role, &t)).into_any_element(),
        spec.label.into(),
        (spec.role == "lead").then_some("plans"),
        spec.description.into(),
        select,
        if spec.role == "lead" { "Edit what every task is told (your AGENTS.md)" } else { "Edit what this role is told" },
        move |window, cx| edit_definition(edit_role, window, cx),
        &t,
    )
}

#[allow(clippy::too_many_arguments)] // Why: one row of the design's team card; each part is drawn as given.
fn team_row(
    id: ElementId,
    icon: AnyElement,
    label: SharedString,
    tag: Option<&'static str>,
    description: SharedString,
    select: AnyElement,
    edit_tip: &'static str,
    edit: impl Fn(&mut Window, &mut App) + 'static,
    t: &Tokens,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .w_full()
        .px(px(14.))
        .py(px(11.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon)
                        .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child(label))
                        .when_some(tag, |this, tag| {
                            this.child(
                                div()
                                    .px(px(6.))
                                    .rounded(px(4.))
                                    .bg(with_alpha(t.blue, 0x29))
                                    .text_size(px(10.5))
                                    .line_height(px(13.))
                                    .text_color(t.blue)
                                    .child(tag),
                            )
                        }),
                )
                .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(description)),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .child(select)
                .child(
                    div()
                        .id(id)
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.veil(0x14)))
                        .tooltip(move |window, cx| Tooltip::new(edit_tip).build(window, cx))
                        .on_click(move |_, window, cx| edit(window, cx))
                        .child(Icon::new(IconName::Pencil).size(px(13.)).text_color(t.text_secondary)),
                ),
        )
        .into_any_element()
}

/// Open what `role` is told: the lead's is the user's own `AGENTS.md`
/// (every task reads it); a built-in role's is `agents/<role>.md`, made from
/// the one dove ships the first time.
fn edit_definition(role: &'static str, window: &mut Window, cx: &mut App) {
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let path = if role == "lead" { dir.join("AGENTS.md") } else { dir.join("agents").join(format!("{role}.md")) };
    let made = std::fs::create_dir_all(path.parent().unwrap_or(&dir)).and_then(|_| {
        if path.exists() {
            return Ok(());
        }
        let text = if role == "lead" {
            "# What every task is told\n\nWrite here what agents should always know about how you work: \
             conventions, commands, what to avoid.\n"
        } else {
            dove_agent::bundled_definition(role).unwrap_or("")
        };
        std::fs::write(&path, text)
    });
    match made {
        Ok(()) => open_file(path, window, cx),
        Err(error) => log::warn!("making {}: {error}", path.display()),
    }
}

/// A role of the user's own (`agents/*.md` in dove's agent folder or the
/// project's `.flock/agents`).
#[derive(Clone, Debug, PartialEq)]
pub struct CustomRole {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    /// Its first model, when its definition names one.
    pub model: Option<Arc<str>>,
}

#[derive(Default)]
struct CustomRoles {
    list: Vec<CustomRole>,
    read: bool,
}

impl Global for CustomRoles {}

/// The roles of the user's own, as last read.
pub fn custom_roles(cx: &mut App) -> Vec<CustomRole> {
    if !cx.try_global::<CustomRoles>().is_some_and(|roles| roles.read) {
        cx.default_global::<CustomRoles>().read = true;
        reload_custom_roles(cx);
    }
    cx.global::<CustomRoles>().list.clone()
}

pub fn has_custom_roles(cx: &App) -> bool {
    cx.try_global::<CustomRoles>().is_some_and(|roles| !roles.list.is_empty())
}

fn project_root(cx: &App) -> Option<PathBuf> {
    let project = cx.try_global::<PaneDeps>()?.project.read(cx);
    (!project.is_none()).then(|| project.root().to_path_buf())
}

/// Read the roles of the user's own again.
pub fn reload_custom_roles(cx: &mut App) {
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let root = project_root(cx);
    let read = cx.background_executor().spawn(async move { read_custom_roles(&dir, root.as_deref()) });
    cx.spawn(async move |cx| {
        let list = read.await;
        cx.update(|cx| {
            cx.default_global::<CustomRoles>().list = list;
            cx.refresh_windows();
        });
    })
    .detach();
}

fn read_custom_roles(agent_dir: &std::path::Path, root: Option<&std::path::Path>) -> Vec<CustomRole> {
    let mut dirs = vec![agent_dir.join("agents")];
    if let Some(root) = root {
        dirs.insert(0, root.join(".flock").join("agents"));
    }
    let mut roles: Vec<CustomRole> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == "md")).collect();
        paths.sort();
        for path in paths {
            let Some(def) = std::fs::read_to_string(&path).ok().and_then(|text| dove_agent::subagent::defs::parse_agent(&text)) else { continue };
            if TEAM.iter().any(|spec| spec.role == def.name) || roles.iter().any(|role| role.name == def.name) {
                continue;
            }
            roles.push(CustomRole { model: def.model.first().map(|model| Arc::from(model.trim())), name: def.name, description: def.description, path });
        }
    }
    roles
}

/// Roles of the user's own, a row each.
pub fn team_custom(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let roles = custom_roles(cx);
    let count = roles.len();
    div()
        .flex()
        .flex_col()
        .w_full()
        .children(roles.into_iter().enumerate().map(|(ix, role)| {
            let select = model_select(format!("custom-{}", role.path.display()), Job::Custom(role.path.clone()), window, cx);
            let path = role.path.clone();
            div()
                .w_full()
                .when(ix + 1 < count, |this| this.border_b_1().border_color(t.veil(0x0f)))
                .child(team_row(
                    ElementId::Name(format!("custom-edit-{}", role.path.display()).into()),
                    Icon::new(IconName::Sparkles).size(px(15.)).text_color(t.purple).into_any_element(),
                    role.name.into(),
                    None,
                    role.description.into(),
                    select,
                    "Edit this role",
                    move |window, cx| open_file(path.clone(), window, cx),
                    &t,
                ))
        }))
        .into_any_element()
}

/// Run the role defined in `path` on `model`: its definition's `model:`.
fn set_custom_model(path: PathBuf, model: Arc<str>, cx: &mut App) {
    let written = cx.background_executor().spawn(async move {
        let text = std::fs::read_to_string(&path)?;
        std::fs::write(&path, with_model(&text, &model))
    });
    cx.spawn(async move |cx| {
        if let Err(error) = written.await {
            log::warn!("setting the role's model: {error}");
        }
        cx.update(reload_custom_roles);
    })
    .detach();
}

/// `text` (a definition with front matter) with `model: <model>`.
fn with_model(text: &str, model: &str) -> String {
    let Some(rest) = text.strip_prefix("---") else { return format!("---\nmodel: {model}\n---\n{text}") };
    let Some(end) = rest.find("\n---") else { return text.to_string() };
    let (front, body) = rest.split_at(end);
    let mut lines: Vec<String> = front.lines().filter(|line| !line.trim_start().starts_with("model:")).map(str::to_owned).collect();
    lines.push(format!("model: {model}"));
    format!("---{}{body}", lines.join("\n"))
}

/// The "Add a role" row, and its name field once clicked.
#[derive(Default)]
struct AddRole {
    field: Option<Entity<InputState>>,
    _events: Option<Subscription>,
}

impl Global for AddRole {}

pub fn team_add(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let field = cx.try_global::<AddRole>().and_then(|add| add.field.clone());
    let row = div().flex().items_center().gap(px(8.)).w_full().px(px(14.)).py(px(11.));
    match field {
        None => row
            .id("add-role")
            .cursor_pointer()
            .on_click(|_, window, cx| start_add_role(window, cx))
            .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.blue))
            .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.blue).child("Add a role"))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("e.g. a security reviewer on Opus, or a researcher with web search"))
            .into_any_element(),
        Some(field) => {
            let _ = window;
            row.child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.blue))
                .child(
                    div()
                        .flex_1()
                        .h(px(28.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(t.blue)
                        .child(Input::new(&field).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
                .child(small_button("add-role-cancel", None, "Cancel", &t).on_click(|_, _, cx| {
                    cx.set_global(AddRole::default());
                    cx.refresh_windows();
                }))
                .child(crate::pages::settings::kit::primary_button("add-role-create", "Create", &t, create_role))
                .into_any_element()
        }
    }
}

fn start_add_role(window: &mut Window, cx: &mut App) {
    let field = cx.new(|cx| InputState::new(window, cx).placeholder("Name the role, e.g. Security reviewer"));
    field.update(cx, |field, cx| field.focus(window, cx));
    let events = window.subscribe(&field, cx, |_, event: &InputEvent, window, cx| {
        if let InputEvent::PressEnter { .. } = event {
            create_role(window, cx);
        }
    });
    cx.set_global(AddRole { field: Some(field), _events: Some(events) });
    cx.refresh_windows();
}

/// Make `agents/<name>.md` from the typed name and open it to describe the
/// role.
fn create_role(window: &mut Window, cx: &mut App) {
    let Some(field) = cx.try_global::<AddRole>().and_then(|add| add.field.clone()) else { return };
    let title = field.read(cx).value().trim().to_string();
    let slug = slug(&title);
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    if slug.is_empty() {
        return;
    }
    let path = dir.join("agents").join(format!("{slug}.md"));
    let text = format!(
        "---\nname: {slug}\ndescription: \"{title}: say what it does, so the lead knows when to hand it work.\"\nrole: worker\n---\n\
         You are the {title}. Describe what you do, what you check, and how you hand your work in.\n"
    );
    let made = std::fs::create_dir_all(dir.join("agents")).and_then(|_| {
        if path.exists() { Ok(()) } else { std::fs::write(&path, text) }
    });
    cx.set_global(AddRole::default());
    match made {
        Ok(()) => {
            reload_custom_roles(cx);
            open_file(path, window, cx);
        }
        Err(error) => log::warn!("making the role {}: {error}", path.display()),
    }
}

/// "Security reviewer" → "security-reviewer".
fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn sizes_and_prices_read_as_the_design_writes_them() {
        assert_eq!(context_label(200_000), "200K");
        assert_eq!(context_label(131_072), "128K");
        assert_eq!(context_label(1_048_576), "1M");
        assert_eq!(context_label(400_000), "400K");
        assert_eq!(price_label(Some(15.)), "$15");
        assert_eq!(price_label(Some(0.3)), "$0.30");
        assert_eq!(price_label(None), "free");
    }

    #[test]
    fn a_budget_takes_dollars_and_refuses_the_rest() {
        assert_eq!(parse_budget("$50"), Ok(Some(50.)));
        assert_eq!(parse_budget(" 1,200.50 "), Ok(Some(1200.5)));
        assert_eq!(parse_budget(""), Ok(None));
        assert!(parse_budget("fifty").is_err());
        assert!(parse_budget("-5").is_err());
    }

    #[test]
    fn a_roles_model_goes_into_its_front_matter() {
        let text = "---\nname: sec\nmodel: old/one\nrole: reviewer\n---\nBody\n";
        assert_eq!(with_model(text, "anthropic/opus"), "---\nname: sec\nrole: reviewer\nmodel: anthropic/opus\n---\nBody\n");
        assert_eq!(slug("Security reviewer!"), "security-reviewer");
    }
}
