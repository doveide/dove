//! The pieces of Settings › AI and models, Agents and Tools and MCP servers
//! that the row kit doesn't have: model selects that open the
//! [`picker`], the starred models, the permission section's header,
//! and the team's rows (each role's model and its definition, roles of
//! your own, Add a role). Spending moved to Settings › Spending
//! ([`crate::spending`]).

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

use super::{budget::money, models, picker};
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
            div()
                .flex_none()
                .w(px(19.))
                .flex()
                .justify_center()
                .child(svg().path(path).size(px(size)).text_color(t.text))
                .into_any_element()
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
    matches!(
        provider,
        "openrouter"
            | "vercel-ai-gateway"
            | "cloudflare-ai-gateway"
            | "requesty"
            | "litellm"
            | "kilo"
            | "zenmux"
            | "aimlapi"
            | "nanogpt"
            | "opencode-zen"
    )
}

/// Major cloud platforms billed through enterprise/pay-per-use cloud accounts.
pub fn is_big_cloud(provider: &str) -> bool {
    matches!(
        provider,
        "amazon-bedrock" | "bedrock-mantle" | "google-vertex" | "azure" | "snowflake" | "coreweave" | "cloudflare-workers-ai" | "nvidia"
    )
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
    if tokens >= base * base { format!("{}M", (tokens / (base * base)).round()) } else { format!("{}K", (tokens / base).round()) }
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
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_secondary)
                .child(title.into()),
        )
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
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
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
            Job::Role(role) => models::role_model(role, cx).or_else(|| models::configured_role(role, cx).map(Arc::from)),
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
                    "ask" => &["ask"],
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

impl Job {
    /// Whether its model runs agents (the Tools filter starts on).
    fn runs_agents(&self) -> bool {
        !matches!(self, Job::Setting(_))
    }
}

/// A model select: the model's logo, name and provider, and a chevron;
/// a click opens the picker under it.
pub fn model_select(key: impl Into<SharedString>, job: Job, window: &mut Window, cx: &mut App) -> AnyElement {
    let _ = window;
    let key: SharedString = key.into();
    let t = tokens(cx);
    let current = job.current(cx);
    let choice = current.as_deref().and_then(|id| models::choice(id, cx));
    let open = picker::is_open(&format!("model-{key}"), cx);
    let face_key = key.clone();
    let label: SharedString = match &choice {
        Some(choice) => format!("Model: {}, {}", choice.name, choice.group).into(),
        None => "Model: choose one".into(),
    };
    div()
        .id(ElementId::Name(format!("model-{key}").into()))
        .role(accesskit::Role::ComboBox)
        .aria_label(label)
        .relative()
        .flex()
        // Narrower than its words (a popover's row): the provider gives way
        // first, then the name, both ending in "…".
        .min_w_0()
        .items_center()
        .gap(px(6.))
        .pl(px(10.))
        .pr(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(if open { t.blue } else { t.border_default })
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .map(|this| match &choice {
            Some(choice) => this
                .child(div().flex_none().child(model_brand(choice, &t)))
                .child(div().min_w_0().truncate().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(choice.name.clone()))
                .when(shows_provider(choice), |this| {
                    this.child(
                        div()
                            .min_w_0()
                            .flex_shrink(1000.)
                            .truncate()
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_muted)
                            .child(choice.group.clone()),
                    )
                }),
            None => this.child(div().min_w_0().truncate().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_muted).child(
                match current.clone() {
                    Some(selector) => SharedString::from(selector.to_string()),
                    None => "Choose a model".into(),
                },
            )),
        })
        .child(div().flex_none().child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted)))
        .child(picker::anchor(format!("model-{key}")))
        .on_click(move |_, window, cx| {
            let request = picker::Request::new(format!("model-{face_key}"), job.current(cx));
            let request = if job.runs_agents() { request.tools() } else { request };
            let job = job.clone();
            request.open(window, cx, move |model, _, _, cx| job.apply(model, cx));
        })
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
                .bg(t.surface_active)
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

/// "The team", and a shortcut to Agents › Flows so users can inspect or build
/// custom team flows directly from Settings.
pub fn team_header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    section_header(
        "The team",
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("roles for Default team"))
            .child(
                div()
                    .id("agents-manage-flows")
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .cursor_pointer()
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.blue))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.blue).child("Manage flows"))
                    .on_click(|_, window, cx| crate::pages::flows::open(window, cx)),
            ),
        &t,
    )
    .into_any_element()
}

/// Next enabled row for keyboard navigation in Settings › Agents › Default flow.
fn next_enabled_choice(key: &str, highlight: Option<usize>, disabled: &[bool]) -> Option<usize> {
    let first = || disabled.iter().position(|&off| !off);
    let last = || disabled.iter().rposition(|&off| !off);
    match key {
        "down" => match highlight {
            Some(ix) => ((ix + 1)..disabled.len()).find(|&i| !disabled[i]).or(Some(ix).filter(|&i| !disabled[i])),
            None => first(),
        },
        "up" => match highlight {
            Some(ix) => (0..ix).rev().find(|&i| !disabled[i]).or(Some(ix).filter(|&i| !disabled[i])),
            None => last(),
        },
        "home" | "pageup" => first(),
        "end" | "pagedown" => last(),
        _ => None,
    }
}

/// Settings › Agents › The team › Default flow: choose which flow new tasks
/// start on (globally in `All projects` scope, or overridden for the open
/// project in `<project> only` scope).
pub fn team_default_flow(row: &RowCx, _window: &mut Window, cx: &mut App) -> AnyElement {
    use crate::kit::{self, Color, Control as _, DynamicSpacing, Popup, RadiusScale, TextScale};
    use crate::pages::{flows::default_team, settings::rows};
    use dove_flow::{BUILTIN_ID, FlowId, OFF_ID, store::project_key};

    let t = tokens(cx);
    let project_scope = matches!(row.scope, Scope::Project(_));
    let root = row.root.clone();
    let project_name = root.as_deref().map(rows::project_name);
    let (index, own, flows) = default_team::library_snapshot(root.as_deref(), cx);

    let global_id = index.effective_default();
    let global_name = default_team::resolve_name(&global_id, &own, &flows, root.as_deref());
    let project_override = root.as_deref().and_then(|r| index.project_override(&project_key(r))).cloned();
    let project_override_name = project_override.as_ref().map(|id| default_team::resolve_name(id, &own, &flows, root.as_deref()));

    let flow_icon = |id: &FlowId, project_only: bool| {
        if id.as_str() == OFF_ID {
            IconName::CircleSlash
        } else if id.as_str() == BUILTIN_ID {
            IconName::Bot
        } else if project_only {
            IconName::GitFork
        } else {
            IconName::Workflow
        }
    };
    let changed = if project_scope { project_override.is_some() } else { index.default.is_some() };
    let (face_icon, face_label, face_detail): (IconName, String, Option<String>) = if project_scope {
        match (&project_override, &project_override_name) {
            (Some(id), Some(name)) => (flow_icon(id, false), name.clone(), None),
            _ => (IconName::Workflow, default_team::DEFAULT_ALL.into(), Some(global_name.clone())),
        }
    } else {
        (flow_icon(&global_id, false), global_name.clone(), None)
    };

    enum ChoiceAction {
        FollowGlobal(PathBuf),
        SetProject(PathBuf, FlowId),
        SetGlobal(FlowId),
        ManageFlows,
    }
    struct ChoiceItem {
        section_before: Option<SharedString>,
        divider_before: bool,
        icon: IconName,
        label: SharedString,
        description: Option<SharedString>,
        detail: Option<SharedString>,
        selected: bool,
        disabled: bool,
        action: ChoiceAction,
    }

    let mut choices: Vec<ChoiceItem> = Vec::new();
    if let Scope::Project(proj_root) = &row.scope {
        choices.push(ChoiceItem {
            section_before: None,
            divider_before: false,
            icon: IconName::Workflow,
            label: default_team::FOLLOW_ALL.into(),
            description: Some(global_name.clone().into()),
            detail: None,
            selected: project_override.is_none(),
            disabled: false,
            action: ChoiceAction::FollowGlobal(proj_root.clone()),
        });
        for (ix, opt) in default_team::options(&own, &flows, true).into_iter().enumerate() {
            let is_off = opt.id.as_str() == OFF_ID;
            let is_builtin = opt.id.as_str() == BUILTIN_ID;
            let selected = project_override.as_ref() == Some(&opt.id);
            let description = if is_off {
                Some(SharedString::from("Single agent: no flow, subagents, or automatic review"))
            } else if is_builtin {
                Some(SharedString::from("Built-in: Lead, Worker, Reviewer, and Tester"))
            } else {
                None
            };
            let detail = opt.refused.clone().or_else(|| opt.project_only.then(|| "this project".to_owned())).map(SharedString::from);
            let icon = flow_icon(&opt.id, opt.project_only);
            choices.push(ChoiceItem {
                section_before: None,
                divider_before: ix == 0,
                icon,
                label: opt.name.into(),
                description,
                detail,
                selected,
                disabled: opt.refused.is_some(),
                action: ChoiceAction::SetProject(proj_root.clone(), opt.id),
            });
        }
    } else {
        for opt in default_team::options(&own, &flows, false) {
            let is_off = opt.id.as_str() == OFF_ID;
            let is_builtin = opt.id.as_str() == BUILTIN_ID;
            let selected = global_id == opt.id;
            let description = if is_off {
                Some(SharedString::from("Single agent: no flow, subagents, or automatic review"))
            } else if is_builtin {
                Some(SharedString::from("Built-in: Lead, Worker, Reviewer, and Tester"))
            } else {
                None
            };
            let detail = opt.refused.clone().map(SharedString::from);
            choices.push(ChoiceItem {
                section_before: None,
                divider_before: false,
                icon: flow_icon(&opt.id, false),
                label: opt.name.into(),
                description,
                detail,
                selected,
                disabled: opt.refused.is_some(),
                action: ChoiceAction::SetGlobal(opt.id),
            });
        }
        if let (Some(proj_root), Some(proj_label)) = (root.clone(), project_name.clone())
            && !own.is_empty()
        {
            for (ix, saved) in own.iter().enumerate() {
                let refusal = default_team::library_refusal(saved);
                let is_proj_override = project_override.as_ref() == Some(&saved.id);
                let detail = refusal
                    .clone()
                    .unwrap_or_else(|| if is_proj_override { format!("default for {proj_label}") } else { format!("{proj_label} only") });
                choices.push(ChoiceItem {
                    section_before: (ix == 0).then(|| SharedString::from(format!("{proj_label} only (.dove/flows)"))),
                    divider_before: ix == 0,
                    icon: IconName::GitFork,
                    label: saved.name.clone().into(),
                    description: None,
                    detail: Some(detail.into()),
                    // In All projects scope, only the global default row carries the checkmark.
                    selected: false,
                    disabled: refusal.is_some(),
                    action: ChoiceAction::SetProject(proj_root.clone(), saved.id.clone()),
                });
            }
        }
    }
    choices.push(ChoiceItem {
        section_before: None,
        divider_before: true,
        icon: IconName::ExternalLink,
        label: "Manage flows…".into(),
        description: None,
        detail: None,
        selected: false,
        disabled: false,
        action: ChoiceAction::ManageFlows,
    });

    let apply_choice = |action: &ChoiceAction, window: &mut Window, cx: &mut App| {
        Popup::close(cx);
        match action {
            ChoiceAction::FollowGlobal(root) => {
                default_team::clear_project_override(root, window, cx);
            }
            ChoiceAction::SetProject(root, id) => {
                default_team::set_project_default(Some(root), id, window, cx);
            }
            ChoiceAction::SetGlobal(id) => {
                default_team::set_global_default(id, window, cx);
            }
            ChoiceAction::ManageFlows => crate::pages::flows::open(window, cx),
        }
    };

    let key: SharedString = if project_scope { "agents.team.default_flow@project".into() } else { "agents.team.default_flow@user".into() };
    let is_open = Popup::open_key(cx).as_ref() == Some(&key);
    let highlight = is_open.then(|| Popup::highlight(cx)).flatten();
    let selected_ix = choices.iter().position(|choice| choice.selected && !choice.disabled);
    let disabled_mask: Vec<bool> = choices.iter().map(|choice| choice.disabled).collect();
    let choices = std::rc::Rc::new(choices);

    let face_key = key.clone();
    let key_down_key = key.clone();
    let key_choices = choices.clone();
    let face = div()
        .id("select-agents.team.default_flow")
        .control(accesskit::Role::ComboBox, format!("Default flow: {face_label}"), &t)
        .aria_expanded(is_open)
        .flex()
        .flex_none()
        .items_center()
        .gap(DynamicSpacing::Base06.of(&t))
        .pl(px(10.))
        .pr(px(8.))
        .py(px(4.))
        .rounded(RadiusScale::Md.of(&t))
        .bg(Color::Subtle.resolve(&t))
        .border_1()
        .border_color(if is_open { Color::Info.resolve(&t) } else { Color::BorderDefault.resolve(&t) })
        .cursor_pointer()
        .hover(|this| this.bg(Color::Hover.resolve(&t)))
        .child(Icon::new(face_icon).size(px(14.)).text_color(if face_icon == IconName::Bot { t.blue } else { t.git_conflict }))
        .child(div().text_size(TextScale::Base.of(&t)).line_height(px(15.)).text_color(Color::Default.resolve(&t)).child(face_label))
        .when_some(face_detail, |this, detail| {
            this.child(div().text_size(TextScale::Sm.of(&t)).line_height(px(14.)).text_color(Color::Muted.resolve(&t)).child(detail))
        })
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(Color::Muted.resolve(&t)))
        .on_key_down(move |event, _, cx| {
            let open = Popup::open_key(cx).as_ref() == Some(&key_down_key);
            let k = event.keystroke.key.as_str();
            match k {
                "escape" if open => {
                    cx.stop_propagation();
                    Popup::close(cx);
                }
                "tab" if open => Popup::close(cx),
                _ if open && !event.keystroke.modifiers.modified() => {
                    if let Some(ix) = next_enabled_choice(k, Popup::highlight(cx), &disabled_mask) {
                        cx.stop_propagation();
                        Popup::set_highlight(ix, cx);
                    }
                }
                _ => {}
            }
        })
        .on_click(move |event, window, cx| {
            let open = Popup::open_key(cx).as_ref() == Some(&face_key);
            if matches!(event, ClickEvent::Keyboard(_))
                && open
                && let Some(ix) = Popup::highlight(cx)
                && let Some(choice) = key_choices.get(ix)
                && !choice.disabled
            {
                apply_choice(&choice.action, window, cx);
                return;
            }
            if open {
                Popup::close(cx);
            } else {
                Popup::open_list(face_key.clone(), selected_ix, cx);
            }
        });

    let popup = is_open.then(|| {
        let mut list_children: Vec<AnyElement> = Vec::new();
        let mut footer_children: Vec<AnyElement> = Vec::new();
        let last_ix = choices.len().saturating_sub(1);
        for (ix, choice) in choices.iter().enumerate() {
            let target = if ix == last_ix { &mut footer_children } else { &mut list_children };
            if choice.divider_before {
                target.push(div().w_full().my(px(3.)).h(px(1.)).bg(t.border_subtle).into_any_element());
            }
            if let Some(section) = &choice.section_before {
                target.push(
                    div()
                        .w_full()
                        .px(px(10.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child(section.clone())
                        .into_any_element(),
                );
            }
            let disabled = choice.disabled;
            let picked = choice.selected;
            let click_choices = choices.clone();
            let icon_color = if disabled {
                t.text_faint
            } else if choice.icon == IconName::Bot {
                t.blue
            } else if choice.icon == IconName::GitFork {
                t.git_conflict
            } else {
                t.text_secondary
            };
            target.push(
                div()
                    .id(("default-team-choice", ix))
                    .role(accesskit::Role::ListBoxOption)
                    .aria_label(choice.label.clone())
                    .aria_selected(picked)
                    .flex()
                    .items_start()
                    .gap(px(9.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(RadiusScale::Md.of(&t))
                    .when(disabled, |this| this.opacity(0.5))
                    .when(!disabled, |this| {
                        this.cursor_pointer()
                            .when(highlight == Some(ix), |this| this.bg(Color::Active.resolve(&t)))
                            .on_hover(move |hovered, _, cx| {
                                if *hovered {
                                    Popup::set_highlight(ix, cx);
                                }
                            })
                            .on_click(move |_, window, cx| {
                                if let Some(choice) = click_choices.get(ix) {
                                    apply_choice(&choice.action, window, cx);
                                }
                            })
                    })
                    .child(div().pt(px(1.)).child(Icon::new(choice.icon).size(px(14.)).text_color(icon_color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(TextScale::Base.of(&t))
                                            .line_height(px(15.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if disabled { t.text_muted } else { t.text })
                                            .child(choice.label.clone()),
                                    )
                                    .when_some(choice.detail.clone(), |this, detail| {
                                        this.child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(detail))
                                    }),
                            )
                            .when_some(choice.description.clone(), |this, desc| {
                                this.child(div().text_size(TextScale::Sm.of(&t)).line_height(px(15.)).text_color(t.text_muted).child(desc))
                            }),
                    )
                    .when(picked, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(Color::Info.resolve(&t))))
                    .into_any_element(),
            );
        }
        kit::popup_card(&t)
            .id("default-team-choices")
            .w(px(320.))
            .p(px(5.))
            .gap(px(2.))
            .on_mouse_down_out(|_, _, cx| Popup::close(cx))
            .child(
                div()
                    .id("default-team-choices-scroll")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .w_full()
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .children(list_children),
            )
            .children(footer_children)
    });

    let select = div().relative().flex_none().child(face).when_some(popup, |this, popup| {
        this.child(kit::drop_down(crate::motion::pop_in(SharedString::from(format!("settings-popup-{key}")), popup, -5., cx)))
    });

    let marker = (!project_scope)
        .then(|| {
            let proj = project_name.as_ref()?;
            let over = project_override_name.as_ref()?;
            Some(rows::project_tag(format!("{proj}: {over}"), &t))
        })
        .flatten();

    let group: SharedString = "row-agents.team.default_flow".into();
    let reset = changed.then(|| {
        let scope_root = match &row.scope {
            Scope::Project(r) => Some(r.clone()),
            Scope::User => None,
        };
        let back_to = if project_scope {
            format!("{}: {global_name}", default_team::DEFAULT_ALL)
        } else {
            format!("the built-in {}", crate::pages::flows::data::DEFAULT_TEAM)
        };
        kit::link("reset-agents.team.default_flow", "Reset", 11.5, &t, move |window, cx| match &scope_root {
            Some(r) => {
                default_team::clear_project_override(r, window, cx);
            }
            None => {
                default_team::set_global_default(&FlowId::new(BUILTIN_ID), window, cx);
            }
        })
        .invisible()
        .group_hover(group.clone(), |this| this.visible())
        .tooltip(move |window, cx| Tooltip::new(format!("Back to {back_to}")).build(window, cx))
    });

    let label_line = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(DynamicSpacing::Base06.of(&t))
        .when(changed, |this| this.child(rows::changed_dot(&t)))
        .child(Icon::new(IconName::Workflow).size(px(13.)).text_color(t.text_secondary))
        .child(kit::label("Default flow", &t))
        .children(marker)
        .children(reset);

    let under: AnyElement = if let Scope::Project(proj_root) = &row.scope {
        if changed {
            let proj_root = proj_root.clone();
            div()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.of(&t))
                .child(
                    div()
                        .text_size(TextScale::Base.of(&t))
                        .line_height(px(15.))
                        .text_color(t.text_muted)
                        .child(format!("{}: {global_name}. Saved on this computer.", default_team::DEFAULT_ALL)),
                )
                .child(kit::link("use-that-agents.team.default_flow", "Use that", 12., &t, move |window, cx| {
                    default_team::clear_project_override(&proj_root, window, cx);
                }))
                .into_any_element()
        } else {
            let proj = project_name.as_deref().unwrap_or("this project");
            kit::description(
                format!(
                    "Follows the default for all projects: {global_name}. Pick a flow to override for {proj} only (saved on this computer)."
                ),
                &t,
            )
            .into_any_element()
        }
    } else if global_id.as_str() == OFF_ID {
        kit::description(
            "The default for all projects: new tasks run as a single solo agent without a flow unless the project has its own.",
            &t,
        )
        .into_any_element()
    } else if global_id.as_str() == BUILTIN_ID {
        kit::description("The default for all projects: new tasks start on it. Uses the roles below.", &t).into_any_element()
    } else {
        kit::description(
            "The default for all projects: new tasks start on it unless the project has its own. Roles below are used by the built-in Default team and @role models.",
            &t,
        )
        .into_any_element()
    };

    div()
        .id("row-agents.team.default_flow")
        .group(group)
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(16.))
        .w_full()
        .px(px(14.))
        .py(px(11.))
        .child(div().flex_1().min_w(px(140.)).flex().flex_col().gap(px(3.)).child(label_line).child(under))
        .child(select)
        .into_any_element()
}

// ----- Providers' names -----

/// Catalog provider names by id.
pub fn provider_names() -> Vec<(String, String)> {
    dove_llm::catalog::spec::providers().providers.iter().map(|spec| (spec.id.to_string(), spec.name.to_string())).collect()
}

/// A provider's name, short: "Anthropic", not "Anthropic (API key)".
pub fn name_of(names: &[(String, String)], provider: &str) -> String {
    let name = names.iter().find(|(id, _)| id == provider).map_or(provider, |(_, name)| name.as_str());
    name.split(" (").next().unwrap_or(name).to_string()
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
    RoleRow {
        role: "lead",
        label: "Lead",
        description: "Splits your request into steps and hands them to the roles below.",
        icon: IconName::Bot,
        icon_size: 19.,
    },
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
            div().flex().flex_none().items_center().gap(px(8.)).child(select).child(
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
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
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(def) = std::fs::read_to_string(&path).ok().and_then(|text| dove_agent::subagent::defs::parse_agent(&text)) else {
                continue;
            };
            if TEAM.iter().any(|spec| spec.role == def.name) || roles.iter().any(|role| role.name == def.name) {
                continue;
            }
            roles.push(CustomRole {
                model: def.model.first().map(|model| Arc::from(model.trim())),
                name: def.name,
                description: def.description,
                path,
            });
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
            div().w_full().when(ix + 1 < count, |this| this.border_b_1().border_color(t.border_subtle)).child(team_row(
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
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(t.text_muted)
                    .child("e.g. a security reviewer on Opus, or a researcher with web search"),
            )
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
                .child(crate::kit::primary_button("add-role-create", "Create", &t, create_role))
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
    let made = std::fs::create_dir_all(dir.join("agents")).and_then(|_| if path.exists() { Ok(()) } else { std::fs::write(&path, text) });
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

    #[test]
    fn default_team_keyboard_navigation_skips_disabled_choices() {
        let disabled = [false, true, true, false, true];
        assert_eq!(next_enabled_choice("down", None, &disabled), Some(0));
        assert_eq!(next_enabled_choice("down", Some(0), &disabled), Some(3));
        assert_eq!(next_enabled_choice("down", Some(3), &disabled), Some(3));
        assert_eq!(next_enabled_choice("up", Some(3), &disabled), Some(0));
        assert_eq!(next_enabled_choice("up", None, &disabled), Some(3));
        assert_eq!(next_enabled_choice("end", Some(0), &disabled), Some(3));
        assert_eq!(next_enabled_choice("home", Some(3), &[true, false, true]), Some(1));
        assert_eq!(next_enabled_choice("down", None, &[true, true]), None);
    }
}
