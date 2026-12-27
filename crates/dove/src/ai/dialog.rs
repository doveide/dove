//! Add a provider ("AI and models · providers and picking models"): the
//! catalog (categories, a search over names and what they offer, which ones
//! are connected or have a key found), connecting one (its key in the
//! environment, the key saved before, signing in, or a pasted key checked as
//! you type), picking the model chats and new tasks run on while none was
//! chosen, its models with which ones show in pickers and stars (Manage
//! opens the same, a gateway's as a searchable list by maker), any
//! OpenAI-compatible server, and a provider's own monthly budget.

use std::sync::Arc;

use dove_llm::catalog::models_yml::add_endpoint;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    budget,
    login::{self, Bridge, LoginEvent, LoginView, PanelButtons, Step},
    models,
    picker::{ModelPicker, ModelPickerEvent},
    provider_roster::{flows, roster::Method},
    providers::{self, Check, KeyField, Provider, Providers, tile},
    ui,
};
use crate::{
    kit::{self, Control as _},
    tasks::{self, ModelChoice},
    theme::{Tokens, tokens, with_alpha},
};

/// Which step the dialog shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    Catalog,
    Connect(Arc<str>),
    /// Pick one of the models of the provider just added for chats and new
    /// tasks (see [`asks_for_model`]).
    Choose(Arc<str>),
    Models(Arc<str>),
    Compatible,
    Budget(Arc<str>),
}

impl Dialog {
    pub fn catalog() -> Self {
        Dialog::Catalog
    }

    pub fn connect(provider: Arc<str>) -> Self {
        Dialog::Connect(provider)
    }

    pub fn models(provider: Arc<str>) -> Self {
        Dialog::Models(provider)
    }

    pub fn budget(provider: Arc<str>) -> Self {
        Dialog::Budget(provider)
    }
}

/// The open dialog: the window it shows over, and what had focus there
/// before it opened (it gets focus back on close).
struct Open {
    window: AnyWindowHandle,
    view: Entity<ProviderDialog>,
    restore: Option<FocusHandle>,
}

#[derive(Default)]
struct OpenDialog(Option<Open>);

impl Global for OpenDialog {}

fn opened(cx: &App) -> Option<&Open> {
    cx.try_global::<OpenDialog>()?.0.as_ref()
}

/// Open the dialog on `step` over `window`, its first field focused. The
/// dialog is made here, never while a frame draws: a field taking focus in
/// the middle of a frame leaves the element focused before it reported to
/// accessibility as well, and GPUI aborts on two focused nodes in a frame.
pub fn open(step: Dialog, window: &mut Window, cx: &mut App) {
    open_from(step, false, window, cx);
}

/// [`open`] from the first launch's Connect step: the step after it picks
/// the models, so adding a provider there doesn't ask for one.
pub fn open_in_first_run(step: Dialog, window: &mut Window, cx: &mut App) {
    open_from(step, true, window, cx);
}

fn open_from(step: Dialog, first_run: bool, window: &mut Window, cx: &mut App) {
    let here = window.window_handle();
    let view = match opened(cx).filter(|open| open.window == here).map(|open| open.view.clone()) {
        Some(view) => {
            view.update(cx, |view, cx| view.show(step, window, cx));
            view
        }
        None => {
            close(cx);
            let restore = window.focused(cx);
            let view = cx.new(|cx| ProviderDialog::new(step, window, cx));
            cx.set_global(OpenDialog(Some(Open { window: here, view: view.clone(), restore })));
            view
        }
    };
    view.update(cx, |view, _| view.first_run = first_run);
    cx.refresh_windows();
}

/// Whether adding `provider` goes on to picking the model chats and new
/// tasks run on: while none was `chosen` (the `lead` role of the settings).
/// The model dove falls back to by itself isn't a choice: it comes from what
/// is connected, and another provider can change it. A web search key
/// (Tavily, Kagi) brings no models, and the first launch asks in a step of
/// its own.
fn asks_for_model(provider: &str, chosen: Option<&str>, first_run: bool) -> bool {
    let searches_only = dove_llm::catalog::spec::providers().get(provider).is_some_and(|spec| spec.api.as_deref() == Some("web-search"));
    !first_run && !searches_only && chosen.is_none_or(|model| model.trim().is_empty())
}

/// The provider `id`'s models are listed under: its own, or the one whose
/// credential it signs in to (Z.AI's coding plan: `zai`). `None` while it
/// has none.
fn lists_as(id: &Arc<str>, credential: Option<Arc<str>>, models: &[(ModelChoice, bool)]) -> Option<Arc<str>> {
    std::iter::once(id.clone()).chain(credential).find(|provider| models.iter().any(|(choice, _)| choice.provider == *provider))
}

/// Close the dialog. Safe from inside it: the login is cancelled and focus
/// goes back once nothing is being updated.
pub fn close(cx: &mut App) {
    let Some(Open { window, view, restore }) = cx.try_global::<OpenDialog>().and_then(|open| open.0.as_ref()).map(|open| Open {
        window: open.window,
        view: open.view.clone(),
        restore: open.restore.clone(),
    }) else {
        return;
    };
    cx.set_global(OpenDialog::default());
    cx.defer(move |cx| {
        view.update(cx, |view, _| view.cancel_login());
        if let Some(restore) = restore {
            let _ = window.update(cx, |_, window, cx| restore.focus(window, cx));
        }
    });
    cx.refresh_windows();
}

/// Esc from outside the dialog (the settings page's): back to the catalog
/// from a step opened from it, else close.
pub fn escape(cx: &mut App) -> bool {
    let Some(view) = opened(cx).map(|open| open.view.clone()) else { return false };
    let back = view.read(cx).from_catalog && view.read(cx).step != Dialog::Catalog;
    if back {
        view.update(cx, |view, cx| view.go(Dialog::Catalog, cx));
    } else {
        close(cx);
    }
    true
}

/// The dialog over `window` (122167: a backdrop under the top bar, the
/// dialog 40px down), when it is open there. The workspace draws it, once.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let open = opened(cx).filter(|open| open.window == window.window_handle())?;
    Some(window_modal("provider", px(40.), px(720.), open.view.clone().into(), close, cx))
}

/// A dialog over the window's panes: a dimming backdrop from under the top
/// bar (a click on it calls `close`) and `view` in a raised card, `top`
/// down and `width` wide.
pub(super) fn window_modal(name: &'static str, top: Pixels, width: Pixels, view: AnyView, close: fn(&mut App), cx: &App) -> AnyElement {
    let t = tokens(cx);
    let view_id = view.entity_id().as_u64();
    let card = div()
        .id(SharedString::from(format!("{name}-dialog")))
        .mt(top)
        .w(width)
        .h_auto()
        .rounded(px(14.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
        .overflow_hidden()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        // Esc in a field of the dialog (the provider dialog handles
        // its own first: back to the catalog).
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                cx.stop_propagation();
                close(cx);
            }
        })
        .child(view);
    let fade = crate::motion::duration(std::time::Duration::from_millis(160), cx);
    let backdrop = div()
        .id(SharedString::from(format!("{name}-backdrop")))
        .absolute()
        .top(crate::shell::top_bar::HEIGHT)
        .left_0()
        .right_0()
        .bottom_0()
        .bg(t.scrim)
        .flex()
        .justify_center()
        .items_start()
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| close(cx))
        .child(crate::motion::pop_in(SharedString::from(format!("{name}-dialog-in-{view_id}")), card, 14., cx));
    if fade.is_zero() {
        backdrop.into_any_element()
    } else {
        backdrop
            .with_animation(
                SharedString::from(format!("{name}-backdrop-in-{view_id}")),
                Animation::new(fade).with_easing(ease_out_quint()),
                |el, t| el.opacity(t),
            )
            .into_any_element()
    }
}

/// The catalog's categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Category {
    All,
    Popular,
    Subscriptions,
    Cloud,
    Gateways,
    Local,
    BigClouds,
}

const CATEGORIES: [(Category, &str); 7] = [
    (Category::All, "All"),
    (Category::Popular, "Popular"),
    (Category::Subscriptions, "Subscriptions"),
    (Category::Cloud, "Cloud APIs"),
    (Category::Gateways, "Gateways"),
    (Category::Local, "On this computer"),
    (Category::BigClouds, "Big clouds"),
];

/// Popular, in the order the catalog lists them: top subscriptions and APIs
/// both above the fold, then gateways and local servers.
const POPULAR: &[&str] = &[
    "anthropic",
    "openai-codex",
    "anthropic-api",
    "openai",
    "google",
    "google-gemini-cli",
    "github-copilot",
    "cursor",
    "openrouter",
    "groq",
    "mistral",
    "deepseek",
    "xai",
    "ollama",
    "lm-studio",
];

/// Paired API-key and subscription providers so Connect can switch directly
/// between them without going back to the catalog.
/// `(provider_id, target_id, question, action_label)`.
const PAIRED_PROVIDERS: [(&str, &str, &str, &str); 11] = [
    ("anthropic-api", "anthropic", "Have Claude Pro or Max?", "Sign in with your plan instead"),
    ("anthropic", "anthropic-api", "Using an Anthropic Console API key?", "Paste an API key instead"),
    ("openai", "openai-codex", "Have ChatGPT Plus or Pro?", "Sign in with your plan instead"),
    ("openai-codex", "openai", "Using an OpenAI API key?", "Paste an API key instead"),
    ("openai-codex-device", "openai", "Using an OpenAI API key?", "Paste an API key instead"),
    ("google", "google-gemini-cli", "Have a Google account?", "Sign in with Gemini CLI instead"),
    ("google-gemini-cli", "google", "Using a Gemini API key?", "Paste an API key instead"),
    ("xai", "xai-oauth", "Have SuperGrok or X Premium+?", "Sign in with your plan instead"),
    ("xai-oauth", "xai", "Using an xAI API key?", "Paste an API key instead"),
    ("zai", "zai-coding-plan", "Have a Z.AI Coding Plan?", "Sign in with your account instead"),
    ("zai-coding-plan", "zai", "Using a Z.AI API key?", "Paste an API key instead"),
];

fn paired_provider(id: &str) -> Option<(&'static str, &'static str, &'static str)> {
    PAIRED_PROVIDERS.iter().find(|(source, ..)| *source == id).map(|&(_, target, question, action)| (target, question, action))
}

/// Billing label shown beside a provider's description in Connect and Models.
fn price_label(info: &Provider) -> Option<&'static str> {
    if info.local {
        Some("free")
    } else if info.is_subscription_only() {
        Some("included in plan")
    } else if info.has_subscription() {
        Some("plan or pay per use")
    } else {
        dove_llm::catalog::spec::providers().get(info.id()).map(|_| "pay per use")
    }
}

/// How many models "Show the 20 most used instead" shows of a gateway.
const MOST_USED: usize = 20;

/// What a provider offers, in a few words.
fn description(provider: &Provider) -> String {
    let known = match &**provider.id() {
        "anthropic" => Some("Claude models with your Pro or Max plan"),
        "anthropic-api" => Some("Claude models · API key"),
        "openai" => Some("GPT and o-series models · API key"),
        "openai-codex" | "openai-codex-device" => Some("GPT models with your ChatGPT plan"),
        "google" => Some("Gemini models, with a free tier"),
        "google-gemini-cli" => Some("Gemini models with your Google account"),
        "openrouter" => Some("One key for 300+ models from many providers"),
        "groq" => Some("Very fast open models"),
        "mistral" => Some("Mistral and Codestral"),
        "deepseek" => Some("DeepSeek V3 and R1"),
        "xai" => Some("Grok models · API key"),
        "xai-oauth" => Some("Grok models with SuperGrok or X Premium+"),
        "github-copilot" => Some("Models with your Copilot plan"),
        "cursor" => Some("Claude, GPT and more with your Cursor plan"),
        "perplexity" => Some("Models with your Perplexity plan"),
        "kimi-code" => Some("Kimi models with your Kimi Code plan"),
        "zai-coding-plan" => Some("GLM models with your Z.AI coding plan"),
        "muse-code" => Some("Models with your Muse Code plan"),
        "cerebras" | "sambanova" => Some("Very fast open models"),
        "together" | "fireworks" | "deepinfra" | "novita" => Some("Open models, pay per use"),
        "amazon-bedrock" => Some("Claude, Llama and more on AWS"),
        "google-vertex" => Some("Gemini and Claude on Google Cloud"),
        "azure" => Some("OpenAI models on Azure"),
        _ => None,
    };
    match known {
        Some(text) => text.to_string(),
        None if provider.local => "Run open models on this computer".to_string(),
        None if provider.is_subscription_only() => "Sign in with your account".to_string(),
        None if provider.models == 1 => "1 model".to_string(),
        None if provider.models > 0 => format!("{} models", provider.models),
        None => "Models through an API key".to_string(),
    }
}

fn category_of(provider: &Provider) -> Category {
    let id = &**provider.id();
    if provider.local {
        Category::Local
    } else if ui::is_gateway(id) {
        Category::Gateways
    } else if ui::is_big_cloud(id) {
        Category::BigClouds
    } else if provider.is_subscription_only() {
        Category::Subscriptions
    } else {
        Category::Cloud
    }
}

fn in_category(provider: &Provider, category: Category) -> bool {
    let id = &**provider.id();
    match category {
        Category::All => true,
        Category::Popular => POPULAR.contains(&id),
        Category::Subscriptions => provider.has_subscription(),
        category => category_of(provider) == category,
    }
}

fn matches_query(provider: &Provider, query: &str) -> bool {
    let extra = if provider.has_subscription() {
        "subscription plan oauth sign in login"
    } else if provider.signs_in() {
        "sign in login"
    } else {
        ""
    };
    let haystack = format!("{} {} {} {extra}", provider.entry.name, provider.id(), description(provider)).to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// The search's "Any OpenAI-compatible server" row: what it says.
const COMPATIBLE_DESCRIPTION: &str = "vLLM, LM Studio, llama.cpp or your own: give its address";

/// Whether the search finds "Any OpenAI-compatible server": its name,
/// what it says, and what such servers are called.
fn matches_compatible(query: &str) -> bool {
    let haystack =
        format!("any openai-compatible openai compatible server {COMPATIBLE_DESCRIPTION} custom self-hosted endpoint url sglang litellm")
            .to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// What the way to add an unlisted provider says, here and in the first
/// run's list.
pub const UNLISTED: &str = "Can't find yours?";
pub const UNLISTED_HOW: &str = "Add it with a link and a key. Works with any OpenAI-compatible server";

/// The search as typed when it finds nothing in `list`, not even "Any
/// OpenAI-compatible server": the provider to add by hand. `None` while the
/// list is still being read.
fn unlisted(list: &[Provider], query: &str) -> Option<String> {
    let query = query.trim();
    let nothing =
        !query.is_empty() && !list.is_empty() && !list.iter().any(|provider| matches_query(provider, query)) && !matches_compatible(query);
    nothing.then(|| query.to_string())
}

/// Whether a search is a server's address ("https://api.acme.com/v1",
/// "localhost:8000") rather than a name; "together.ai" and "AI/ML" are
/// names.
fn is_address(query: &str) -> bool {
    if query.contains(char::is_whitespace) {
        return false;
    }
    if query.contains("://") {
        return true;
    }
    let (host, path) = query.split_once('/').map_or((query, None), |(host, path)| (host, Some(path)));
    let has_port = host.rsplit_once(':').is_some_and(|(name, port)| !name.is_empty() && port.parse::<u16>().is_ok());
    has_port || (path.is_some() && host.contains('.'))
}

/// A searched address with its scheme: one typed without is `http://` on
/// this machine or the local network (localhost, an IP address, a name with
/// no dot), else `https://`.
fn with_scheme(address: &str) -> String {
    if address.contains("://") {
        return address.to_string();
    }
    let host = address.split('/').next().unwrap_or_default();
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    let local = host.starts_with('[') || !name.contains('.') || name.parse::<std::net::Ipv4Addr>().is_ok();
    format!("{}://{address}", if local { "http" } else { "https" })
}

/// How a provider gets connected in the Connect step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Env,
    Saved,
    SignIn(usize),
    Paste,
    Machine,
}

/// A login in flight.
struct LoginRun {
    bridge: Arc<Bridge>,
    view: LoginView,
    _events: Task<()>,
}

/// A probe of an OpenAI-compatible server.
#[derive(Clone, Debug, PartialEq)]
enum Probe {
    None,
    Checking,
    /// The ids of the models it lists.
    Reached(Vec<String>),
    Failed(SharedString),
}

pub struct ProviderDialog {
    step: Dialog,
    from_catalog: bool,
    /// Opened from the first launch.
    first_run: bool,
    category: Category,
    search: Entity<InputState>,
    way: Option<Way>,
    key: Option<KeyField>,
    answer: Entity<InputState>,
    login: Option<LoginRun>,
    error: Option<SharedString>,
    busy: bool,
    /// The Connected step lists every model, not the first few.
    show_all: bool,
    /// A gateway's list shows only the shown models.
    only_shown: bool,
    model_search: Entity<InputState>,
    name: Entity<InputState>,
    url: Entity<InputState>,
    server_key: Entity<InputState>,
    probe: Probe,
    probe_task: Option<Task<()>>,
    /// The form's server was added: the next step empties the form, so its
    /// key can't go to another server.
    server_added: bool,
    budget: Entity<InputState>,
    /// The provider's models you used most (from the session store), most
    /// answers first, for "Show the 20 most used instead"; read when its
    /// Models step first shows.
    used: Option<(Arc<str>, Vec<String>)>,
    used_task: Option<Task<()>>,
    /// The Choose step's models, once the provider has some.
    picker: Option<(Entity<ModelPicker>, Subscription)>,
    /// The dialog's own focus, for steps with no field to focus: Esc always
    /// reaches the dialog.
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ProviderDialog {
    fn new(step: Dialog, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let count = dove_llm::catalog::spec::providers().login_roster().count();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {count} providers")));
        let answer = cx.new(|cx| InputState::new(window, cx).placeholder("Paste the URL the browser ended on, or the code"));
        let model_search = cx.new(|cx| InputState::new(window, cx));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Lab GPU box"));
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("http://10.0.0.4:8000/v1"));
        let server_key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Leave empty if the server doesn't need one"));
        let budget = cx.new(|cx| InputState::new(window, cx).placeholder("$20"));
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                // Nothing found: the lit "Add" row is what Enter takes.
                InputEvent::PressEnter { .. } if this.unlisted(cx).is_some() => this.add_unlisted(window, cx),
                _ => {}
            }),
            cx.subscribe(&model_search, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.subscribe(&url, |this, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.probe_later(cx);
                }
            }),
            cx.subscribe(&server_key, |this, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.probe_later(cx);
                }
            }),
            cx.subscribe_in(&answer, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_answer(window, cx);
                }
            }),
            cx.subscribe_in(&budget, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.save_budget(window, cx);
                }
            }),
        ];
        let mut this = Self {
            step: Dialog::Catalog,
            from_catalog: false,
            first_run: false,
            category: Category::Popular,
            search,
            way: None,
            key: None,
            answer,
            login: None,
            error: None,
            busy: false,
            show_all: false,
            only_shown: false,
            model_search,
            name,
            url,
            server_key,
            probe: Probe::None,
            probe_task: None,
            server_added: false,
            budget,
            used: None,
            used_task: None,
            picker: None,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.from_catalog = step == Dialog::Catalog;
        this.enter(step, window, cx);
        this
    }

    /// Show `step` (Esc from outside: no window at hand, the fields wait).
    fn go(&mut self, step: Dialog, cx: &mut Context<Self>) {
        self.cancel_login();
        if step == Dialog::Catalog {
            self.from_catalog = true;
        }
        self.reset(step);
        cx.notify();
    }

    /// Show `step` (the dialog opened again on it), focusing its field.
    fn show(&mut self, step: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        if step == Dialog::Catalog {
            self.from_catalog = true;
        }
        self.enter(step, window, cx);
    }

    /// Esc: back to the catalog from a step opened from it, else close.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.from_catalog && self.step != Dialog::Catalog {
            self.enter(Dialog::Catalog, window, cx);
        } else {
            close(cx);
        }
    }

    fn reset(&mut self, step: Dialog) {
        self.step = step;
        self.way = None;
        self.key = None;
        self.error = None;
        self.busy = false;
        self.show_all = false;
        self.only_shown = false;
        self.probe = Probe::None;
        self.probe_task = None;
        self.picker = None;
    }

    /// `provider` was added: go on to picking the model chats and new tasks
    /// run on while none was chosen ([`asks_for_model`]), else show its
    /// models.
    fn added(&mut self, provider: Arc<str>, cx: &mut Context<Self>) {
        let chosen = models::read_configured();
        if !asks_for_model(&provider, chosen.get("lead").map(String::as_str), self.first_run) {
            self.reset(Dialog::Models(provider));
            return;
        }
        self.reset(Dialog::Choose(provider));
        // The field typed in is gone: Esc must reach the dialog until the
        // picker's search takes the focus.
        let focus = self.focus_handle.clone();
        cx.defer(move |cx| {
            if let Some(window) = opened(cx).map(|open| open.window) {
                let _ = window.update(cx, |_, window, cx| focus.focus(window, cx));
            }
        });
    }

    /// Make the Choose step's picker once `provider` has models, after the
    /// frame: its search takes the focus.
    fn prepare_choice(&mut self, provider: &Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        let credential = providers::provider(provider, cx).map(|info| info.credential());
        let Some(listed) = lists_as(provider, credential, &models::picker_models(cx)) else { return };
        let step = self.step.clone();
        cx.defer_in(window, move |this, window, cx| {
            if this.picker.is_some() || this.step != step {
                return;
            }
            let picker = cx.new(|cx| ModelPicker::of_provider(listed, window, cx));
            let events = cx.subscribe_in(&picker, window, |this, _, event: &ModelPickerEvent, window, cx| match event {
                ModelPickerEvent::Picked(model) => {
                    models::set_roles(&["lead"], Some(model.clone()), cx);
                    close(cx);
                }
                ModelPickerEvent::Dismissed => this.escape(window, cx),
                // Not offered on one provider's models.
                ModelPickerEvent::Effort(_) | ModelPickerEvent::AddProvider | ModelPickerEvent::Connect(_) => {}
            });
            this.picker = Some((picker, events));
            cx.notify();
        });
    }

    /// Once per provider shown in the Models step: its search's placeholder
    /// ("Search 312 models"), and which of its models you used most.
    fn prepare_models(&mut self, provider: &Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.used.as_ref().is_some_and(|(known, _)| known == provider) || self.used_task.is_some() {
            return;
        }
        let count = models::picker_models(cx).iter().filter(|(choice, _)| choice.provider == *provider).count();
        self.model_search.update(cx, |field, cx| field.set_placeholder(format!("Search {count} models"), window, cx));
        let id = provider.clone();
        let read =
            cx.background_executor().spawn(async move { dove_agents::native::sessions().and_then(|sessions| sessions.models_used(&id)) });
        let provider = provider.clone();
        self.used_task = Some(cx.spawn(async move |this, cx| {
            let used = read.await.unwrap_or_else(|error| {
                log::warn!("reading the models used: {error:#}");
                Vec::new()
            });
            let _ = this.update(cx, |this, cx| {
                this.used = Some((provider, used));
                this.used_task = None;
                cx.notify();
            });
        }));
    }

    /// Up to [`MOST_USED`] of `all` (the provider's models), the ones you
    /// used most first; `None` when you used none of them yet.
    fn most_used(&self, provider: &str, all: &[ModelChoice]) -> Option<Vec<String>> {
        let (known, used) = self.used.as_ref().filter(|(known, _)| **known == *provider)?;
        let top: Vec<String> = used
            .iter()
            .map(|model| format!("{known}/{model}"))
            .filter(|id| all.iter().any(|choice| *choice.id == **id))
            .take(MOST_USED)
            .collect();
        (!top.is_empty()).then_some(top)
    }

    /// Show `step`, focusing its first field.
    fn enter(&mut self, step: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_login();
        self.reset(step.clone());
        if std::mem::take(&mut self.server_added) {
            self.clear_server(window, cx);
        }
        self.focus_handle.focus(window, cx);
        match step {
            Dialog::Catalog => self.search.update(cx, |field, cx| field.focus(window, cx)),
            Dialog::Connect(provider) => {
                let info = providers::provider(&provider, cx);
                self.way = info.as_ref().and_then(|info| ways(info).first().copied());
                if let Some(info) = info.filter(|info| info.key_help().is_some()) {
                    let placeholder = info.key_help().and_then(|help| help.placeholder.clone()).unwrap_or_else(|| "Paste a key".into());
                    let field = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(placeholder));
                    let base_url = info.base_url.clone();
                    let id = info.id().clone();
                    self._subscriptions.push(cx.subscribe(&field, move |this, field, event: &InputEvent, cx| match event {
                        InputEvent::Change => {
                            this.way = Some(Way::Paste);
                            let key = field.read(cx).value().trim().to_string();
                            this.check_key(id.clone(), base_url.clone(), key, cx);
                        }
                        InputEvent::PressEnter { .. } => this.connect_pending(cx),
                        _ => {}
                    }));
                    if self.way == Some(Way::Paste) {
                        field.update(cx, |field, cx| field.focus(window, cx));
                    }
                    self.key = Some(KeyField::new(field));
                }
            }
            Dialog::Choose(_) => {}
            Dialog::Models(_) => self.model_search.update(cx, |field, cx| {
                field.set_value("", window, cx);
            }),
            Dialog::Compatible => self.name.update(cx, |field, cx| field.focus(window, cx)),
            Dialog::Budget(provider) => {
                let shown = providers::provider_budget(&provider).map(|budget| format!("${}", budget::money(budget))).unwrap_or_default();
                self.budget.update(cx, |field, cx| {
                    field.set_value(shown, window, cx);
                    field.focus(window, cx);
                });
            }
        }
        cx.notify();
    }

    /// The search when it finds nothing (see [`unlisted`]).
    fn unlisted(&self, cx: &mut Context<Self>) -> Option<String> {
        let query = self.search.read(cx).value().to_string();
        unlisted(&providers::providers(cx), &query)
    }

    /// Go on to adding a server by hand. A search that found nothing comes
    /// along as its name, or as its address when it is one, with the other
    /// of the two focused.
    fn add_unlisted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let carried = self.unlisted(cx);
        self.enter(Dialog::Compatible, window, cx);
        let Some(query) = carried else { return };
        let (filled, next, value) = if is_address(&query) {
            (self.url.clone(), self.name.clone(), with_scheme(&query))
        } else {
            (self.name.clone(), self.url.clone(), query)
        };
        if *filled.read(cx).value() != *value {
            // Another server than the form was last filled in for: its key
            // must not go to this one.
            self.clear_server(window, cx);
            filled.update(cx, |field, cx| field.set_value(value, window, cx));
        }
        next.update(cx, |field, cx| field.focus(window, cx));
        self.probe_later(cx);
    }

    /// Empty the OpenAI-compatible server's form.
    fn clear_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for field in [&self.name, &self.url, &self.server_key] {
            field.update(cx, |field, cx| field.set_value("", window, cx));
        }
    }

    fn cancel_login(&mut self) {
        if let Some(login) = self.login.take() {
            login.bridge.close();
        }
    }

    fn check_key(&mut self, provider: Arc<str>, base_url: String, key: String, cx: &mut Context<Self>) {
        let Some(state) = &mut self.key else { return };
        if key.is_empty() {
            state.check = Check::Empty;
            state.task = None;
            cx.notify();
            return;
        }
        state.check = Check::Checking;
        state.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(providers::CHECK_DELAY).await;
            let result = cx
                .background_executor()
                .spawn(async move { flows::check(&provider, &base_url, &key).map_err(|error| format!("{error:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(state) = &mut this.key {
                    state.check = match result {
                        Ok(listed) => Check::Valid(listed.filter(|count| *count > 0)),
                        Err(error) => Check::Invalid(error.into()),
                    };
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Enter in the key field: connect once the key checked out.
    fn connect_pending(&mut self, cx: &mut Context<Self>) {
        if self.key.as_ref().is_some_and(|key| matches!(key.check, Check::Valid(_))) {
            self.way = Some(Way::Paste);
            self.connect(None, cx);
        }
    }

    /// Connect the Connect step's provider the chosen way.
    fn connect(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Dialog::Connect(id) = self.step.clone() else { return };
        let Some(info) = providers::provider(&id, cx) else { return };
        let Some(way) = self.way else { return };
        match way {
            Way::Env | Way::Saved | Way::Machine => {
                providers::connect(&id, cx);
                providers::changed(cx);
                self.added(id, cx);
                cx.notify();
            }
            Way::Paste => {
                let Some(state) = &self.key else { return };
                if !matches!(state.check, Check::Valid(_)) {
                    return;
                }
                let key = state.field.read(cx).value().trim().to_string();
                let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) else { return };
                let credential = info.credential();
                self.busy = true;
                let this = cx.entity().downgrade();
                let connected = id.clone();
                providers::save_api_key(
                    auth,
                    credential,
                    key,
                    true,
                    move |result, cx| {
                        providers::connect(&connected, cx);
                        let _ = this.update(cx, |this, cx| {
                            this.busy = false;
                            match result {
                                Ok(()) => this.added(connected.clone(), cx),
                                Err(error) => this.error = Some(format!("The key wasn't saved: {error}").into()),
                            }
                            cx.notify();
                        });
                    },
                    cx,
                );
            }
            Way::SignIn(index) => {
                let Some(window) = window else { return };
                self.sign_in(info, index, window, cx);
            }
        }
    }

    fn sign_in(&mut self, info: Provider, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) else { return };
        let Some(method) = info.entry.methods.get(index).cloned() else { return };
        let id = info.id().to_string();
        let (bridge, rx) = match login::spawn("provider-login", move |ui| flows::login(&auth, &id, index, &method, ui)) {
            Ok(login) => login,
            Err(error) => {
                self.error = Some(format!("Signing in didn't start: {error}").into());
                cx.notify();
                return;
            }
        };
        let provider = info.id().clone();
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let finished = matches!(event, LoginEvent::Finished(_));
                let alive = this.update_in(cx, |this, window, cx| this.on_login(&provider, event, window, cx));
                if finished || alive.is_err() {
                    break;
                }
            }
        });
        self.error = None;
        self.answer.update(cx, |field, cx| field.set_value("", window, cx));
        self.login = Some(LoginRun { bridge, view: LoginView::default(), _events: events });
        cx.notify();
    }

    fn on_login(&mut self, provider: &Arc<str>, event: LoginEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = &mut self.login else { return };
        match login.view.apply(event) {
            Step::Nothing => {}
            Step::OpenBrowser(url) => crate::automation::open_url(&url, cx),
            Step::Ask(prompt) => self.answer.update(cx, |field, cx| {
                let placeholder = prompt.placeholder.clone().filter(|placeholder| !placeholder.is_empty());
                field.set_masked(prompt.secret, window, cx);
                field.set_placeholder(placeholder.unwrap_or_else(|| "Paste the URL the browser ended on, or the code".into()), window, cx);
                field.set_value("", window, cx);
                field.focus(window, cx);
            }),
            Step::Finished(result) => {
                self.login = None;
                match result {
                    Ok(()) => {
                        providers::connect(provider, cx);
                        providers::changed(cx);
                        providers::refresh_catalog(cx);
                        self.added(provider.clone(), cx);
                    }
                    Err(error) => self.error = Some(format!("Signing in failed: {error}").into()),
                }
            }
        }
        cx.notify();
    }

    fn submit_answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.answer.read(cx).value().trim().to_string();
        let Some(login) = &mut self.login else { return };
        let Some(prompt) = login.view.field() else { return };
        if text.is_empty() && !prompt.allow_empty {
            return;
        }
        login.bridge.answer(text);
        login.view.answered();
        self.answer.update(cx, |field, cx| field.set_value("", window, cx));
        cx.notify();
    }

    fn copy_code(&mut self, cx: &mut Context<Self>) {
        let Some(login) = &mut self.login else { return };
        let Some(device) = &login.view.device else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(device.user_code.clone()));
        login.view.copied = true;
        cx.notify();
    }

    /// Probe the OpenAI-compatible server after a pause in typing.
    fn probe_later(&mut self, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().trim().to_string();
        if url.is_empty() {
            self.probe = Probe::None;
            self.probe_task = None;
            cx.notify();
            return;
        }
        let key = self.server_key.read(cx).value().trim().to_string();
        self.probe = Probe::Checking;
        self.probe_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(providers::CHECK_DELAY).await;
            let result = cx
                .background_executor()
                .spawn(async move { dove_llm::auth::server_models(&url, &key).map_err(|error| format!("{error:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.probe = match result {
                    Ok(models) => Probe::Reached(models),
                    Err(error) => Probe::Failed(error.into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Add the OpenAI-compatible server to `models.yml` (and its key to the
    /// keychain), then go on to its models.
    fn add_server(&mut self, cx: &mut Context<Self>) {
        // The name as written ("Lab GPU box") becomes the provider's id in
        // models.yml ("lab-gpu-box"), which takes no spaces.
        let name = provider_id(self.name.read(cx).value().trim());
        let url = self.url.read(cx).value().trim().to_string();
        let key = self.server_key.read(cx).value().trim().to_string();
        if name.is_empty() || url.is_empty() || !matches!(self.probe, Probe::Reached(_)) {
            return;
        }
        let Some((auth, catalog, dir)) = cx
            .try_global::<Providers>()
            .and_then(|providers| Some((providers.auth.clone()?, providers.catalog.clone()?, providers.agent_dir.clone()?)))
        else {
            return;
        };
        self.busy = true;
        let this = cx.entity().downgrade();
        let id: Arc<str> = name.as_str().into();
        providers::run(
            move || {
                add_endpoint(&dir, &name, &url, key.is_empty())?;
                if !key.is_empty() {
                    auth.set_api_key(&name, &key)?;
                }
                auth.reload_config();
                catalog.rescan();
                Ok(())
            },
            move |result, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    match result {
                        Ok(()) => {
                            this.server_added = true;
                            this.from_catalog = true;
                            this.added(id.clone(), cx);
                        }
                        Err(error) => this.error = Some(format!("The server wasn't added: {error}").into()),
                    }
                    cx.notify();
                });
            },
            cx,
        );
        cx.notify();
    }

    fn save_budget(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Dialog::Budget(provider) = self.step.clone() else { return };
        match ui::parse_budget(&self.budget.read(cx).value()) {
            Ok(value) => {
                providers::set_provider_budget(&provider, value, cx);
                close(cx);
            }
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    /// Show or hide `model` of `provider` in pickers.
    fn toggle_shown(provider: &str, model: &str, all: &[ModelChoice], cx: &mut App) {
        let mut shown: Vec<String> = match models::shown_models(provider) {
            Some(shown) => all.iter().filter(|choice| shown.contains(&*choice.id)).map(|choice| choice.id.to_string()).collect(),
            None => all.iter().map(|choice| choice.id.to_string()).collect(),
        };
        match shown.iter().position(|id| id == model) {
            Some(at) => {
                shown.remove(at);
            }
            None => shown.push(model.to_owned()),
        }
        let every = shown.len() == all.len();
        models::set_shown_models(provider, (!every).then_some(shown), cx);
    }

    // ----- Drawing -----

    fn head(&self, title: SharedString, back: bool, t: &Tokens, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .w_full()
            .h(px(50.))
            .pl(px(18.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .when(back, |this| {
                this.child(
                    div()
                        .id("dialog-back")
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .pl(px(6.))
                        .pr(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.border_strong)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .on_click(cx.listener(|this, _, window, cx| this.enter(Dialog::Catalog, window, cx)))
                        .child(Icon::new(IconName::ChevronLeft).size(px(15.)).text_color(t.text))
                        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child("All providers")),
                )
            })
            .child(div().text_size(px(15.)).line_height(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
            .child(div().flex_1())
            .child(
                div()
                    .id("dialog-close")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(|_, _, cx| close(cx))
                    .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_secondary)),
            )
    }

    fn render_catalog(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let list = providers::providers(cx);
        let connected: Vec<Arc<str>> = providers::connected(cx).into_iter().map(|(id, ..)| id).collect();
        let running: Vec<Arc<str>> = tasks::model_choices(cx).into_iter().map(|choice| choice.provider).collect();
        let query = self.search.read(cx).value().to_string();
        let searching = !query.trim().is_empty();
        let mut shown: Vec<&Provider> = list
            .iter()
            .filter(|provider| if searching { matches_query(provider, &query) } else { in_category(provider, self.category) })
            .collect();
        if searching {
            // Names first ("gro": Groq), then what they offer (xAI's Grok).
            let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
            shown.sort_by_key(|provider| {
                let name = provider.entry.name.to_lowercase();
                !words.iter().all(|word| name.contains(word.as_str()))
            });
        } else if self.category == Category::Popular {
            shown.sort_by_key(|provider| POPULAR.iter().position(|id| **id == **provider.id()));
        }
        let total = list.len();
        let is_connected = |provider: &Provider| connected.iter().any(|id| *id == *provider.id() || *id == provider.credential());
        let search = div().w_full().pt(px(12.)).pb(px(10.)).px(px(18.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .w_full()
                .h(px(32.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(t.surface_subtle)
                .border(px(if searching { 1.5 } else { 1. }))
                .border_color(if searching { t.blue } else { t.border_subtle })
                .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(13.))))
                .when(searching, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_muted)
                            .child(format!("{} of {total}", shown.len())),
                    )
                }),
        );
        let missing = unlisted(&list, &query);
        let title: SharedString = missing.as_ref().map_or_else(|| UNLISTED.into(), |name| format!("Add \"{name}\"").into());
        let add = div().w_full().pb(px(10.)).px(px(18.)).child(
            div()
                .id("add-compatible")
                .control(accesskit::Role::Button, format!("{title} {UNLISTED_HOW}"), t)
                .flex()
                .items_center()
                .gap(px(10.))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(8.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .map(|this| if missing.is_some() { this.bg(with_alpha(t.blue, 0x29)) } else { this.hover(|this| this.bg(t.surface_hover)) })
                .on_click(cx.listener(|this, _, window, cx| this.add_unlisted(window, cx)))
                .child(Icon::new(IconName::Braces).size(px(14.)).text_color(t.text_secondary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(16.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(title),
                        )
                        .child(div().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(UNLISTED_HOW)),
                )
                .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)),
        );
        let cats = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(1.))
            .w(px(190.))
            .pl(px(12.))
            .pr(px(8.))
            .pb(px(8.))
            .children(CATEGORIES.iter().map(|(category, label)| {
                let on = !searching && self.category == *category;
                let count = list.iter().filter(|provider| in_category(provider, *category)).count();
                let category = *category;
                div()
                    .id(*label)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(with_alpha(t.blue, 0x2e)))
                    .when(!on, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.category = category;
                        this.search.update(cx, |field, cx| field.set_value("", window, cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.5))
                            .line_height(px(15.))
                            .text_color(if searching { t.text_muted } else { t.text })
                            .child(*label),
                    )
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(count.to_string()))
            }))
            .child(
                div()
                    .id("cat-compatible")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(cx.listener(|this, _, window, cx| this.add_unlisted(window, cx)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.5))
                            .line_height(px(15.))
                            .text_color(if searching { t.text_muted } else { t.text })
                            .child("OpenAI-compatible"),
                    )
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("any")),
            );
        let mut rows: Vec<AnyElement> = shown
            .iter()
            .enumerate()
            .map(|(ix, provider)| {
                let id = provider.id().clone();
                let connected = is_connected(provider);
                let status = if connected {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
                        .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.green).child("Connected"))
                        .into_any_element()
                } else if provider.env_var.is_some() {
                    pill("Key found", t.blue, t)
                } else if provider.local && running.iter().any(|known| *known == *provider.id()) {
                    pill("Running here", t.green, t)
                } else {
                    Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted).into_any_element()
                };
                let selected = searching && ix == 0;
                div()
                    .id(SharedString::from(format!("pr-{id}")))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(with_alpha(t.blue, 0x29)))
                    .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let step = if connected { Dialog::Models(id.clone()) } else { Dialog::Connect(id.clone()) };
                        this.enter(step, window, cx);
                    }))
                    .child(tile(provider.id(), 30., t))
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
                                            .text_size(px(13.))
                                            .line_height(px(16.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .child(provider.entry.name.clone()),
                                    )
                                    .when(provider.has_subscription(), |this| this.child(providers::name_tag("subscription", t))),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.text_muted)
                                    .child(description(provider)),
                            ),
                    )
                    .child(status)
                    .into_any_element()
            })
            .collect();
        // Any server speaking OpenAI's API is one search away too ("compatible",
        // "vllm", "self-hosted"), after the providers by name.
        if searching && matches_compatible(&query) {
            let selected = rows.is_empty();
            rows.push(
                div()
                    .id("pr-openai-compatible")
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(with_alpha(t.blue, 0x29)))
                    .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .on_click(cx.listener(|this, _, window, cx| this.enter(Dialog::Compatible, window, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(30.))
                            .rounded(px(7.))
                            .bg(t.surface_active)
                            .border_1()
                            .border_color(t.border_subtle)
                            .child(Icon::new(IconName::Braces).size(px(14.)).text_color(t.text_secondary)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(16.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child("Any OpenAI-compatible server"),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.text_muted)
                                    .child(COMPATIBLE_DESCRIPTION),
                            ),
                    )
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .into_any_element(),
            );
        }
        let empty = rows.is_empty().then(|| {
            div().px(px(10.)).py(px(12.)).text_size(px(12.5)).text_color(t.text_muted).child(if missing.is_some() {
                "No provider matches. Add yours above with a link and a key."
            } else {
                "No provider matches."
            })
        });
        div()
            .flex()
            .flex_col()
            .w_full()
            .child(self.head("Add a provider".into(), false, t, cx))
            .child(search)
            .child(add)
            .child(
                div().flex().w_full().h(px(336.)).child(cats).child(
                    div()
                        .id("provider-list")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .gap(px(2.))
                        .h_full()
                        .pl(px(4.))
                        .pr(px(14.))
                        .pb(px(8.))
                        .overflow_y_scroll()
                        .children(rows)
                        .children(empty),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .w_full()
                    .pt(px(10.))
                    .pb(px(12.))
                    .px(px(18.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("providers-github")
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_faint)
                            .cursor_pointer()
                            .hover(|this| this.text_color(t.text_muted))
                            .on_click(|_, _, cx| {
                                cx.open_url("https://github.com/doveide/dove/blob/main/crates/dove-llm/src/catalog/providers.json")
                            })
                            .child("Providers are open source too: add one on GitHub"),
                    ),
            )
    }

    /// A provider's head in its own steps: its title, and where its keys
    /// come from.
    fn provider_head(info: &Provider, t: &Tokens) -> Div {
        let site = info.key_help().and_then(|help| help.url.clone());
        Self::provider_title(info, t).when_some(site, |this, site| {
            let label = format!("Get a key at {}", providers::host_of(&site).trim_start_matches("platform."));
            this.child(
                div()
                    .id("key-site")
                    .pl(px(12.))
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .on_click(move |_, _, cx| cx.open_url(&site))
                    .child(label),
            )
        })
    }

    /// A provider's tile, name and what it offers.
    fn provider_title(info: &Provider, t: &Tokens) -> Div {
        // A server you added yourself (models.yml, not the catalog) has no
        // price dove knows: its line only counts its models.
        let line = match price_label(info) {
            Some(price) => format!("{} · {price}", description(info)),
            None => description(info),
        };
        div().flex().items_center().gap(px(12.)).w_full().child(tile(info.id(), 40., t)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(15.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(info.entry.name.clone()),
                )
                .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_muted).child(line)),
        )
    }

    fn render_connect(&self, id: &Arc<str>, window: &mut Window, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let Some(info) = providers::provider(id, cx) else {
            return div()
                .flex()
                .flex_col()
                .child(self.head(format!("Connect {id}").into(), self.from_catalog, t, cx))
                .child(div().p(px(22.)).text_color(t.text_muted).child("Reading the provider…"));
        };
        let options: Vec<AnyElement> = ways(&info)
            .into_iter()
            .map(|way| {
                let on = self.way == Some(way);
                let (title, detail): (String, Option<AnyElement>) = match way {
                    Way::Env => (
                        "Use the key in your environment".into(),
                        Some(mono(format!("{} · set in your environment", info.env_var.clone().unwrap_or_default()), t)),
                    ),
                    Way::Saved => ("Use the key you saved".into(), Some(mono(info.key_hint.clone().unwrap_or_default(), t))),
                    Way::Machine => (
                        format!("Use {} on this computer", info.entry.name),
                        Some(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(if info.base_url.is_empty() {
                                    "Dove finds it while it runs.".to_string()
                                } else {
                                    format!("Dove looks for it at {}", info.base_url)
                                })
                                .into_any_element(),
                        ),
                    ),
                    Way::SignIn(index) => (
                        format!("Sign in with {}", info.entry.name),
                        Some(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(match (info.entry.methods.get(index), info.has_subscription()) {
                                    (Some(Method::Device), true) => "Enter a code on its page; your plan pays.",
                                    (Some(Method::Device), false) => "Enter a code on its page to connect your account.",
                                    (_, true) => "Opens its page in your browser; your plan pays.",
                                    (_, false) => "Follow the prompts to connect your account.",
                                })
                                .into_any_element(),
                        ),
                    ),
                    Way::Paste => (
                        "Paste a key".into(),
                        self.key.as_ref().map(|key| {
                            let invalid = matches!(key.check, Check::Invalid(_));
                            div()
                                .flex()
                                .items_center()
                                .w(px(520.))
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .bg(t.input_bg)
                                .border(px(if invalid { 1.5 } else { 1. }))
                                .border_color(if invalid { t.red } else { t.border_default })
                                .font_family(t.mono_font.clone())
                                .child(Input::new(&key.field).appearance(false).px_0().py_0().text_size(px(12.5)))
                                .into_any_element()
                        }),
                    ),
                };
                div()
                    .id(SharedString::from(format!("way-{way:?}")))
                    .flex()
                    .items_start()
                    .gap(px(9.))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if on { with_alpha(t.blue, 0x80) } else { t.border_subtle })
                    .when(on, |this| this.bg(with_alpha(t.blue, 0x14)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.way = Some(way);
                        if way == Way::Paste
                            && let Some(key) = &this.key
                        {
                            key.field.update(cx, |field, cx| field.focus(window, cx));
                        }
                        cx.notify();
                    }))
                    .child(radio(on, t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(title))
                            .children(detail),
                    )
                    .into_any_element()
            })
            .collect();
        let status: Option<AnyElement> = if let Some(login) = &self.login {
            let copy = div()
                .id("login-copy")
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(t.text)
                .on_click(cx.listener(|this, _, _, cx| this.copy_code(cx)))
                .child(
                    Icon::new(if login.view.copied { IconName::Check } else { IconName::Copy }).size(px(12.)).text_color(t.text_secondary),
                )
                .child(if login.view.copied { "Copied" } else { "Copy" });
            let submit = kit::primary_button("login-continue", "Continue", t, |_, _| {})
                .on_click(cx.listener(|this, _, window, cx| this.submit_answer(window, cx)));
            let cancel = ui::small_button("login-cancel", None, "Cancel", t).on_click(cx.listener(|this, _, _, cx| {
                this.cancel_login();
                cx.notify();
            }));
            Some(
                login::panel(
                    &login.view,
                    &self.answer,
                    0.,
                    PanelButtons { cancel: cancel.into_any_element(), submit: submit.into_any_element(), copy: copy.into_any_element() },
                    t,
                )
                .into_any_element(),
            )
        } else if let Some(error) = &self.error {
            Some(error_line(error.clone(), t))
        } else {
            match self.key.as_ref().map(|key| key.check.clone()).filter(|_| self.way == Some(Way::Paste)) {
                Some(Check::Checking) => {
                    Some(div().text_size(px(12.)).text_color(t.text_muted).child("Checking the key…").into_any_element())
                }
                Some(Check::Invalid(why)) => Some(error_line(why, t)),
                Some(Check::Valid(count)) => Some(ok_line(
                    match count {
                        Some(count) => format!("{} accepted this key · {count} models", info.entry.name),
                        None => format!("{} accepted this key", info.entry.name),
                    },
                    t,
                )),
                _ => None,
            }
        };
        let ready = match self.way {
            Some(Way::Paste) => self.key.as_ref().is_some_and(|key| matches!(key.check, Check::Valid(_))),
            Some(_) => self.login.is_none(),
            None => false,
        } && !self.busy;
        let warning = info.entry.warning.clone().map(|text| {
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .w_full()
                .px(px(12.))
                .py(px(9.))
                .rounded(px(8.))
                .bg(with_alpha(t.yellow, 0x18))
                .border_1()
                .border_color(with_alpha(t.yellow, 0x4d))
                .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.yellow).mt(px(1.)).flex_none())
                .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text).child(text))
        });
        let paired = (!self.busy && self.login.is_none())
            .then(|| paired_provider(info.id()).filter(|(target, ..)| providers::provider(target, cx).is_some()))
            .flatten()
            .map(|(target, question, action)| {
                let target: Arc<str> = target.into();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(question))
                    .child(
                        div()
                            .id("connect-switch-paired")
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .text_color(t.blue)
                            .cursor_pointer()
                            .hover(|this| this.underline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.busy && this.login.is_none() {
                                    this.enter(Dialog::Connect(target.clone()), window, cx);
                                }
                            }))
                            .child(action),
                    )
            });
        let _ = window;
        div().flex().flex_col().w_full().child(self.head(format!("Connect {}", info.entry.name).into(), self.from_catalog, t, cx)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .w_full()
                .pt(px(18.))
                .px(px(22.))
                .pb(px(16.))
                .child(Self::provider_head(&info, t))
                .children(warning)
                .children(options)
                .children(paired)
                .when(info.key_help().is_some(), |this| {
                    this.child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_muted)
                            .child(format!("Keys are stored in {}, never in settings.json.", dove_os::secrets::keychain_label())),
                    )
                })
                .children(status)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .pt(px(10.))
                        .child(div().flex_1())
                        .child(ui::small_button("connect-cancel", None, "Cancel", t).on_click(|_, _, cx| close(cx)))
                        .child(
                            kit::primary_button("connect-go", if self.busy { "Connecting…" } else { "Connect" }, t, |_, _| {})
                                .when(!ready, |this| this.opacity(0.5))
                                .on_click(cx.listener(|this, _, window, cx| this.connect(Some(window), cx))),
                        ),
                ),
        )
    }

    fn render_choose(&self, id: &Arc<str>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let info = providers::provider(id, cx);
        let looking = providers::refreshing(cx) || tasks::models_loading(cx);
        let line = |text: String| div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(text);
        let choice = match &self.picker {
            Some((picker, _)) => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .w_full()
                .child(line("Pick the model for chats and new tasks. You can change it any time in Settings › AI and models.".into()))
                .child(picker.clone()),
            None if looking => line("Looking for its models…".into()),
            None => line(match &info {
                Some(info) if info.local => format!("No models found yet. Start {}, then look again.", info.entry.name),
                _ => {
                    let name = info.as_ref().map_or(id.as_ref(), |info| info.entry.name.as_ref());
                    format!("No models found for {name} yet. Look again, or pick a model later in Settings › AI and models.")
                }
            }),
        };
        div().flex().flex_col().w_full().child(self.head("Pick a model".into(), self.from_catalog, t, cx)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .w_full()
                .pt(px(18.))
                .px(px(22.))
                .pb(px(16.))
                .children(info.as_ref().map(|info| Self::provider_title(info, t)))
                .child(choice)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .when(self.picker.is_none() && !looking, |this| {
                            this.child(ui::small_button("look-again", None, "Look again", t).on_click(cx.listener(|_, _, _, cx| {
                                providers::refresh_catalog(cx);
                                cx.notify();
                            })))
                        })
                        .child(div().flex_1())
                        .child(ui::small_button("choose-skip", None, "Skip", t).on_click(|_, _, cx| close(cx))),
                ),
        )
    }

    fn render_models(&self, id: &Arc<str>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let info = providers::provider(id, cx);
        let name = info.as_ref().map_or_else(|| id.to_string(), |info| info.entry.name.clone());
        let all: Vec<ModelChoice> =
            models::picker_models(cx).into_iter().map(|(choice, _)| choice).filter(|choice| *choice.provider == **id).collect();
        let shown_set = models::shown_models(id);
        let is_shown = |choice: &ModelChoice| shown_set.as_ref().is_none_or(|shown| shown.contains(&*choice.id));
        let shown_count = all.iter().filter(|choice| is_shown(choice)).count();
        let gateway = ui::is_gateway(id) || all.len() > 40;
        let row = |choice: &ModelChoice, with_maker: bool, cx: &mut Context<Self>| {
            let on = is_shown(choice);
            let starred = super::is_starred(&choice.id);
            let provider = id.to_string();
            let model = choice.id.to_string();
            let every = all.clone();
            let star_id = choice.id.clone();
            div()
                .id(SharedString::from(format!("m-{}", choice.id)))
                .flex()
                .items_center()
                .gap(px(9.))
                .flex_none()
                .w_full()
                .h(px(30.))
                .px(px(10.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(cx.listener(move |_, _, _, cx| {
                    Self::toggle_shown(&provider, &model, &every, cx);
                    cx.notify();
                }))
                .child(kit::checkbox(on, t))
                .child(div().flex_none().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(choice.name.clone()))
                .when(with_maker, |this| {
                    this.children(maker_of(choice).map(|maker| {
                        div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(ui::capitalized(&maker))
                    }))
                })
                .child(div().flex_1())
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(ui::context_label(choice.context)))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .w(px(56.))
                        .text_size(px(11.5))
                        .line_height(px(14.))
                        .text_color(t.text_muted)
                        .child(ui::price_label(choice.price)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("star-{}", choice.id)))
                        .flex_none()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            super::toggle_star(&star_id, cx);
                            cx.notify();
                        }))
                        .child(ui::star(starred, 14., t)),
                )
                .into_any_element()
        };
        if all.is_empty() {
            let waiting = if info.as_ref().is_some_and(|info| info.local) {
                format!("No models found. Start {name}, then refresh the model list (⋯).")
            } else {
                "Looking for its models…".to_string()
            };
            return div()
                .flex()
                .flex_col()
                .w_full()
                .child(self.head(name.clone().into(), self.from_catalog, t, cx))
                .child(div().px(px(22.)).py(px(24.)).text_size(px(12.5)).text_color(t.text_muted).child(waiting))
                .child(div().flex().w_full().px(px(22.)).pb(px(16.)).child(div().flex_1()).child(kit::primary_button(
                    "models-done",
                    "Done",
                    t,
                    |_, cx| close(cx),
                )));
        }
        if gateway {
            let query = self.model_search.read(cx).value().to_lowercase();
            let mut sections: Vec<(String, Vec<&ModelChoice>)> = Vec::new();
            for choice in all.iter().filter(|choice| {
                (!self.only_shown || is_shown(choice))
                    && (query.trim().is_empty() || format!("{} {}", choice.name, choice.id).to_lowercase().contains(query.trim()))
            }) {
                let maker = maker_of(choice).unwrap_or_else(|| "other".into());
                match sections.iter_mut().find(|(known, _)| *known == maker) {
                    Some((_, list)) => list.push(choice),
                    None => sections.push((maker, vec![choice])),
                }
            }
            let mut rows: Vec<AnyElement> = Vec::new();
            for (maker, list) in sections {
                rows.push(
                    div()
                        .flex_none()
                        .w_full()
                        .pt(px(8.))
                        .pb(px(3.))
                        .px(px(9.))
                        .text_size(px(10.5))
                        .line_height(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child(maker.to_uppercase())
                        .into_any_element(),
                );
                for choice in list {
                    rows.push(row(choice, true, cx));
                }
            }
            let seg = |label: String, on: bool, only: bool, cx: &mut Context<Self>| {
                div()
                    .id(SharedString::from(format!("seg-{only}")))
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(on, |this| this.bg(t.surface_active))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.only_shown = only;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                            .when(!on, |this| this.text_color(t.text_secondary))
                            .child(label),
                    )
            };
            let provider = id.to_string();
            return div().flex().flex_col().w_full().child(self.head(format!("{name} models").into(), false, t, cx)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .py(px(12.))
                    .px(px(18.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .w_full()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .flex_1()
                                    .h(px(30.))
                                    .px(px(10.))
                                    .rounded(px(7.))
                                    .bg(t.surface_subtle)
                                    .border_1()
                                    .border_color(t.border_subtle)
                                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Input::new(&self.model_search).appearance(false).px_0().py_0().text_size(px(12.5))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(2.))
                                    .p(px(2.))
                                    .rounded(px(7.))
                                    .bg(t.surface_subtle)
                                    .child(seg("All".into(), !self.only_shown, false, cx))
                                    .child(seg(format!("Shown · {shown_count}"), self.only_shown, true, cx)),
                            ),
                    )
                    .child(div().id("gateway-models").flex().flex_col().gap(px(1.)).w_full().h(px(260.)).overflow_y_scroll().children(rows))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .pt(px(8.))
                            .border_t_1()
                            .border_color(t.border_subtle)
                            .child(match self.most_used(id, &all) {
                                Some(top) => kit::link(
                                    "show-most-used",
                                    format!("Show the {} most used instead", top.len()),
                                    12.,
                                    t,
                                    move |_, cx| models::set_shown_models(&provider, Some(top.clone()), cx),
                                ),
                                None => kit::link("show-every", format!("Show all {} instead", all.len()), 12., t, move |_, cx| {
                                    models::set_shown_models(&provider, None, cx)
                                }),
                            })
                            .child(div().flex_1())
                            .child(kit::primary_button("models-done", "Done", t, |_, cx| close(cx))),
                    ),
            );
        }
        let limit = if self.show_all { all.len() } else { all.len().min(5) };
        let rows: Vec<AnyElement> = all.iter().take(limit).map(|choice| row(choice, false, cx)).collect();
        let count = all.len();
        div().flex().flex_col().w_full().child(self.head(name.clone().into(), self.from_catalog, t, cx)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .w_full()
                .pt(px(18.))
                .px(px(22.))
                .pb(px(16.))
                .children(info.as_ref().map(|info| Self::provider_head(info, t)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .px(px(12.))
                        .py(px(9.))
                        .rounded(px(8.))
                        .bg(with_alpha(t.green, 0x14))
                        .border_1()
                        .border_color(with_alpha(t.green, 0x4d))
                        .child(Icon::new(IconName::CircleCheck).size(px(15.)).text_color(t.green))
                        .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(
                            match count {
                                1 => "Connected · 1 model found".to_string(),
                                count => format!("Connected · {count} models found"),
                            },
                        ))
                        .child(div().flex_1())
                        .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("Show in pickers")),
                )
                .child(
                    div()
                        .id("connected-models")
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .w_full()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .children(rows)
                        .when(count > limit, |this| {
                            this.child(
                                div().pt(px(4.)).px(px(10.)).child(
                                    div()
                                        .id("show-all-models")
                                        .text_size(px(12.))
                                        .line_height(px(15.))
                                        .text_color(t.blue)
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_all = true;
                                            cx.notify();
                                        }))
                                        .child(format!("Show all {count}")),
                                ),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .pt(px(10.))
                        .child(div().flex_1())
                        .child(ui::small_button("star-later", None, "Star more later", t).on_click(|_, _, cx| close(cx)))
                        .child(kit::primary_button("models-done", "Done", t, |_, cx| close(cx))),
                ),
        )
    }

    fn render_compatible(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let field = |label: &'static str, extra: Option<&'static str>, input: &Entity<InputState>, mono_text: bool| {
            let focused = false;
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(label))
                        .children(extra.map(|extra| div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_faint).child(extra))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(px(6.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(if focused { t.blue } else { t.border_default })
                        .when(mono_text, |this| this.font_family(t.mono_font.clone()))
                        .child(Input::new(input).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
        };
        let found: Option<AnyElement> = match &self.probe {
            Probe::None => None,
            Probe::Checking => Some(div().text_size(px(12.)).text_color(t.text_muted).child("Reaching the server…").into_any_element()),
            Probe::Reached(models) => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .bg(with_alpha(t.green, 0x12))
                    .border_1()
                    .border_color(with_alpha(t.green, 0x4d))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                            .child(
                                div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(
                                    match models.len() {
                                        0 => "Reached the server · it lists no models".to_string(),
                                        1 => "Reached the server · 1 model".to_string(),
                                        count => format!("Reached the server · {count} models"),
                                    },
                                ),
                            ),
                    )
                    // A provider can list hundreds: they scroll, so Add stays
                    // in the window.
                    .child(
                        div().id("compatible-models").max_h(px(120.)).overflow_y_scroll().child(mono(
                            if models.is_empty() { self.url.read(cx).value().trim().to_string() } else { models.join(" · ") },
                            t,
                        )),
                    )
                    .into_any_element(),
            ),
            Probe::Failed(why) => Some(error_line(why.clone(), t)),
        };
        let ready = matches!(self.probe, Probe::Reached(_)) && !self.name.read(cx).value().trim().is_empty() && !self.busy;
        div().flex().flex_col().w_full().child(self.head("Add an OpenAI-compatible server".into(), true, t, cx)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .w_full()
                .pt(px(18.))
                .px(px(22.))
                .pb(px(16.))
                .child(field("Name", None, &self.name, false))
                .child(field("Base URL", None, &self.url, true))
                .child(field("API key", Some("optional"), &self.server_key, true))
                .children(found)
                .children(self.error.clone().map(|error| error_line(error, t)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .pt(px(12.))
                        .child(
                            ui::small_button("probe-again", None, "Check again", t)
                                .on_click(cx.listener(|this, _, _, cx| this.probe_later(cx))),
                        )
                        .child(div().flex_1())
                        .child(ui::small_button("compatible-cancel", None, "Cancel", t).on_click(|_, _, cx| close(cx)))
                        .child(
                            kit::primary_button("compatible-add", "Add", t, |_, _| {})
                                .when(!ready, |this| this.opacity(0.5))
                                .on_click(cx.listener(|this, _, _, cx| this.add_server(cx))),
                        ),
                ),
        )
    }

    fn render_budget(&self, id: &Arc<str>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let name = providers::provider(id, cx).map_or_else(|| id.to_string(), |info| info.entry.name.clone());
        let spent = budget::provider_spend(id, cx);
        div()
            .flex()
            .flex_col()
            .w_full()
            .child(self.head(format!("Budget for {name}").into(), false, t, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .w_full()
                    .pt(px(18.))
                    .px(px(22.))
                    .pb(px(16.))
                    .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(format!(
                        "What {name} may cost through Dove each calendar month, besides the monthly budget. ${} so far this month. When it is reached, Dove does what \"When the budget is reached\" says. Empty: none.",
                        budget::money(spent)
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .w(px(120.))
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(if self.error.is_some() { t.red } else { t.border_default })
                            .child(Input::new(&self.budget).appearance(false).px_0().py_0().text_size(px(12.5))),
                    )
                    .children(self.error.clone().map(|error| error_line(error, t)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .pt(px(10.))
                            .child(div().flex_1())
                            .child(ui::small_button("budget-cancel", None, "Cancel", t).on_click(|_, _, cx| close(cx)))
                            .child(kit::primary_button("budget-save", "Save", t, |_, _| {}).on_click(cx.listener(|this, _, window, cx| this.save_budget(window, cx)))),
                    ),
            )
    }
}

/// The ways `info` can be connected, the likeliest first.
fn ways(info: &Provider) -> Vec<Way> {
    let mut ways = Vec::new();
    if info.local {
        ways.push(Way::Machine);
    }
    if info.env_var.is_some() {
        ways.push(Way::Env);
    }
    if info.key_hint.is_some() || info.login {
        ways.push(Way::Saved);
    }
    for (index, method) in info.entry.methods.iter().enumerate() {
        if method.signs_in() {
            ways.push(Way::SignIn(index));
        }
    }
    if info.entry.methods.iter().any(|method| matches!(method, Method::Environment)) && !ways.contains(&Way::Env) {
        ways.push(Way::Machine);
    }
    if info.key_help().is_some() && !info.local {
        ways.push(Way::Paste);
    }
    ways.dedup();
    ways
}

/// Who made a gateway's model, by its id: "openrouter/google/gemini-3" →
/// "google".
fn maker_of(choice: &ModelChoice) -> Option<String> {
    let rest = choice.id.split_once('/')?.1;
    let (maker, _) = rest.split_once('/')?;
    Some(maker.to_string())
}

fn radio(on: bool, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .mt(px(1.))
        .size(px(15.))
        .rounded_full()
        .border(px(1.5))
        .border_color(if on { t.blue } else { t.surface_step(0.302) })
        .when(on, |this| this.child(div().size(px(7.)).rounded_full().bg(t.blue)))
}

fn pill(text: &'static str, color: Hsla, t: &Tokens) -> AnyElement {
    let _ = t;
    div()
        .flex_none()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(5.))
        .bg(with_alpha(color, 0x24))
        .text_size(px(11.5))
        .line_height(px(14.))
        .text_color(color)
        .child(text)
        .into_any_element()
}

fn mono(text: String, t: &Tokens) -> AnyElement {
    div().font_family(t.mono_font.clone()).text_size(px(11.5)).line_height(px(15.)).text_color(t.text_muted).child(text).into_any_element()
}

fn error_line(text: SharedString, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(text))
        .into_any_element()
}

fn ok_line(text: String, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(Icon::new(IconName::Check).size(px(12.)).text_color(t.green))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.green).child(text))
        .into_any_element()
}

impl Render for ProviderDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match self.step.clone() {
            Dialog::Catalog => self.render_catalog(&t, cx),
            Dialog::Connect(id) => self.render_connect(&id, window, &t, cx),
            Dialog::Choose(id) => {
                self.prepare_choice(&id, window, cx);
                self.render_choose(&id, &t, cx)
            }
            Dialog::Models(id) => {
                self.prepare_models(&id, window, cx);
                self.render_models(&id, &t, cx)
            }
            Dialog::Compatible => self.render_compatible(&t, cx),
            Dialog::Budget(id) => self.render_budget(&id, &t, cx),
        };
        div()
            .id("provider-dialog-body")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    this.escape(window, cx);
                }
            }))
            .w_full()
            .child(body)
    }
}

/// The provider id `models.yml` keeps for a server named `name`: lower
/// case, runs of anything but letters, digits, `.` and `_` as one `-`.
fn provider_id(name: &str) -> String {
    let mut id = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    id.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_server_named_with_spaces_gets_an_id_models_yml_takes() {
        assert_eq!(provider_id("Lab GPU box"), "lab-gpu-box");
        assert_eq!(provider_id("  vLLM @ home!  "), "vllm-home");
        assert_eq!(provider_id("gpu_box.2"), "gpu_box.2");
        assert_eq!(provider_id("!!!"), "");
    }

    #[test]
    fn the_search_finds_any_openai_compatible_server() {
        assert!(matches_compatible("compatible"));
        assert!(matches_compatible("OpenAI-compatible"));
        assert!(matches_compatible("vllm"));
        assert!(matches_compatible("self-hosted server"));
        assert!(!matches_compatible("groq"));
    }

    /// Every provider of the catalog, none connected.
    fn catalog() -> Vec<Provider> {
        dove_llm::catalog::spec::providers()
            .login_roster()
            .map(|spec| {
                let entry = crate::ai::provider_roster::roster::Entry::from_spec(spec);
                Provider {
                    local: crate::ai::is_local_provider(&entry.id),
                    entry,
                    models: 0,
                    base_url: String::new(),
                    key_hint: None,
                    login: false,
                    env_var: None,
                }
            })
            .collect()
    }

    #[test]
    fn a_search_that_finds_nothing_is_a_provider_to_add() {
        let list = catalog();
        assert_eq!(unlisted(&list, "  Acme Cloud ").as_deref(), Some("Acme Cloud"));
        assert_eq!(unlisted(&list, "groq"), None, "a listed provider");
        assert_eq!(unlisted(&list, "vllm"), None, "any OpenAI-compatible server's row");
        assert_eq!(unlisted(&list, "  "), None);
        assert_eq!(unlisted(&[], "groq"), None, "the list is still being read");
    }

    #[test]
    fn an_address_is_told_from_a_name() {
        for address in ["https://api.acme.com/v1", "http://acme", "api.acme.com/v1", "localhost:8000", "10.0.0.4:8000/v1"] {
            assert!(is_address(address), "{address}");
        }
        for name in ["Acme", "Acme Cloud", "together.ai", "AI/ML", "acme:", "see https://acme.com"] {
            assert!(!is_address(name), "{name}");
        }
    }

    #[test]
    fn an_address_without_a_scheme_gets_one() {
        for (typed, address) in [
            ("localhost:59999/v1", "http://localhost:59999/v1"),
            ("10.0.0.4:8000/v1", "http://10.0.0.4:8000/v1"),
            ("192.168.1.2/v1", "http://192.168.1.2/v1"),
            ("[::1]:8000/v1", "http://[::1]:8000/v1"),
            ("gpu-box:8000", "http://gpu-box:8000"),
            ("api.acme.com/v1", "https://api.acme.com/v1"),
            ("api.acme.com:8443/v1", "https://api.acme.com:8443/v1"),
            ("http://api.acme.com/v1", "http://api.acme.com/v1"),
        ] {
            assert_eq!(with_scheme(typed), address);
        }
    }

    /// The catalog in a window of its own, over the catalog's providers.
    fn catalog_window() -> (Entity<ProviderDialog>, gpui_test::VisualTestContext) {
        let cx = gpui_test::TestAppContext::single();
        let mut dialog = None;
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.set_global(Providers::of(catalog()));
            cx.open_window(WindowOptions::default(), |window, cx| {
                let view = cx.new(|cx| ProviderDialog::new(Dialog::Catalog, window, cx));
                dialog = Some(view.clone());
                cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
            })
            .expect("the test platform opens windows")
        });
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (dialog.expect("the window was built"), cx)
    }

    fn press_enter(cx: &mut gpui_test::VisualTestContext) {
        let keystroke = Keystroke::parse("enter").unwrap();
        cx.simulate_keystrokes("enter");
        cx.simulate_event(KeyUpEvent { keystroke });
        cx.run_until_parked();
    }

    #[test]
    fn an_unlisted_provider_is_one_tab_from_the_search() {
        let (dialog, mut cx) = catalog_window();
        press_enter(&mut cx);
        assert_eq!(cx.update(|_, cx| dialog.read(cx).step.clone()), Dialog::Catalog, "Enter with no search stays");
        cx.simulate_keystrokes("tab");
        press_enter(&mut cx);
        cx.update(|window, cx| {
            let dialog = dialog.read(cx);
            assert_eq!(dialog.step, Dialog::Compatible);
            assert_eq!(dialog.name.read(cx).value().as_ref(), "");
            assert!(dialog.name.read(cx).focus_handle(cx).is_focused(window));
        });
    }

    #[test]
    fn a_search_that_finds_nothing_fills_in_the_form() {
        let (dialog, mut cx) = catalog_window();
        cx.simulate_input("Acme Cloud");
        press_enter(&mut cx);
        cx.update(|window, cx| {
            dialog.update(cx, |dialog, cx| {
                assert_eq!(dialog.step, Dialog::Compatible);
                assert_eq!(dialog.name.read(cx).value().as_ref(), "Acme Cloud");
                assert!(dialog.url.read(cx).focus_handle(cx).is_focused(window), "the link is what is left to give");
                // Typed for Acme, then another server is searched for.
                dialog.server_key.update(cx, |field, cx| field.set_value("acme-key", window, cx));
                dialog.enter(Dialog::Catalog, window, cx);
                dialog.search.update(cx, |field, cx| field.set_value("localhost:1/v1", window, cx));
                dialog.add_unlisted(window, cx);
                assert_eq!(dialog.url.read(cx).value().as_ref(), "http://localhost:1/v1", "an address goes in as one");
                assert_eq!(dialog.name.read(cx).value().as_ref(), "");
                assert_eq!(dialog.server_key.read(cx).value().as_ref(), "", "Acme's key stays with Acme");
                assert!(dialog.name.read(cx).focus_handle(cx).is_focused(window));
                assert_eq!(dialog.probe, Probe::Checking);
                // Back to the search and on again: the same server, so the
                // form is as it was left.
                dialog.name.update(cx, |field, cx| field.set_value("Lab", window, cx));
                dialog.server_key.update(cx, |field, cx| field.set_value("lab-key", window, cx));
                dialog.enter(Dialog::Catalog, window, cx);
                dialog.add_unlisted(window, cx);
                assert_eq!(dialog.name.read(cx).value().as_ref(), "Lab");
                assert_eq!(dialog.server_key.read(cx).value().as_ref(), "lab-key");
                dialog.enter(Dialog::Catalog, window, cx);
                dialog.search.update(cx, |field, cx| field.set_value("api.acme.test/v1", window, cx));
                dialog.add_unlisted(window, cx);
                assert_eq!(dialog.url.read(cx).value().as_ref(), "https://api.acme.test/v1");
                assert_eq!(dialog.server_key.read(cx).value().as_ref(), "");
                // The timer would reach for the network.
                dialog.probe_task = None;
            });
        });
    }

    #[test]
    fn an_added_server_leaves_the_form_empty() {
        let (dialog, mut cx) = catalog_window();
        cx.update(|window, cx| {
            dialog.update(cx, |dialog, cx| {
                dialog.enter(Dialog::Compatible, window, cx);
                for field in [&dialog.name, &dialog.url, &dialog.server_key] {
                    field.update(cx, |field, cx| field.set_value("lab", window, cx));
                }
                dialog.server_added = true;
                dialog.enter(Dialog::Catalog, window, cx);
                dialog.enter(Dialog::Compatible, window, cx);
                for field in [&dialog.name, &dialog.url, &dialog.server_key] {
                    assert_eq!(field.read(cx).value().as_ref(), "");
                }
            });
        });
    }

    #[test]
    fn enter_leaves_a_search_that_finds_a_provider() {
        let (dialog, mut cx) = catalog_window();
        cx.simulate_input("groq");
        press_enter(&mut cx);
        assert_eq!(cx.update(|_, cx| dialog.read(cx).step.clone()), Dialog::Catalog);
    }

    #[test]
    fn a_gateways_model_is_grouped_by_its_maker() {
        let choice = |id: &str| ModelChoice {
            id: id.into(),
            name: "x".into(),
            provider: "openrouter".into(),
            note: SharedString::default(),
            group: "OpenRouter".into(),
            price: None,
            context: 0,
            images: false,
            efforts: Vec::new(),
        };
        assert_eq!(maker_of(&choice("openrouter/google/gemini-3-flash")).as_deref(), Some("google"));
        assert_eq!(maker_of(&choice("groq/llama-3.3-70b")), None);
    }

    #[test]
    fn adding_a_provider_asks_for_a_model_only_while_none_was_chosen() {
        assert!(asks_for_model("openai", None, false));
        assert!(asks_for_model("openai", Some(" "), false), "an empty setting is no choice");
        assert!(!asks_for_model("openai", Some("openai/gpt-5"), false));
        assert!(!asks_for_model("openai", Some("acp/antigravity"), false), "a CLI agent is a choice too");
        assert!(!asks_for_model("openai", None, true), "the first launch picks models in its next step");
    }

    #[test]
    fn a_web_search_key_asks_for_no_model() {
        for id in ["tavily", "kagi", "exa", "parallel"] {
            assert!(!asks_for_model(id, None, false), "{id} has no models to pick");
        }
        // Their models are only known once they answer, or come from
        // models.yml.
        for id in ["ollama", "vllm", "litellm", "my-server"] {
            assert!(asks_for_model(id, None, false), "{id}");
        }
    }

    fn listed(provider: &str, model: &str) -> ModelChoice {
        ModelChoice {
            id: format!("{provider}/{model}").into(),
            name: model.to_string().into(),
            provider: provider.into(),
            note: SharedString::default(),
            group: provider.to_string().into(),
            price: None,
            context: 128_000,
            images: false,
            efforts: Vec::new(),
        }
    }

    #[test]
    fn a_sign_in_that_shares_a_credential_finds_its_models_there() {
        let models = [(listed("zai", "glm"), true), (listed("lab", "qwen"), false)];
        let find = |id: &str, credential: &str| lists_as(&id.into(), Some(credential.into()), &models);
        assert_eq!(find("zai-coding-plan", "zai").as_deref(), Some("zai"));
        assert_eq!(find("lab", "lab").as_deref(), Some("lab"));
        assert_eq!(find("empty", "empty"), None);
    }

    /// A window with nothing but the dialog in it.
    struct Host;

    impl Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().children(overlay(window, cx))
        }
    }

    /// Runs in a child process with a `DOVE_HOME` of its own: it reads and
    /// writes the settings.
    #[test]
    fn the_model_picked_after_adding_a_provider_becomes_the_default() {
        const CHILD: &str = "DOVE_PROVIDER_DIALOG_TEST_CHILD";
        const NAME: &str = "ai::dialog::tests::the_model_picked_after_adding_a_provider_becomes_the_default";
        if std::env::var_os(CHILD).is_none() {
            let home = std::env::temp_dir().join(format!("dove-provider-dialog-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(CHILD, "1")
                .env(dove_home::OVERRIDE, &home)
                // Keys stay in a file under `home`, never the OS keyring.
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        }
        let app = gpui_test::TestAppContext::single();
        let window = app.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Host)).expect("the test platform opens windows")
        });
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &app);
        // Adds `lab` in a dialog opened as `open` does; the step it goes on to.
        let add = |cx: &mut gpui_test::VisualTestContext, open: fn(Dialog, &mut Window, &mut App)| {
            cx.update(|window, cx| {
                close(cx);
                open(Dialog::Compatible, window, cx);
                let view = opened(cx).expect("the dialog is open").view.clone();
                view.update(cx, |view, cx| view.added("lab".into(), cx));
                view.read(cx).step.clone()
            })
        };
        let lead = || models::read_configured().get("lead").cloned();
        let choose = Dialog::Choose("lab".into());

        assert_eq!(add(&mut cx, open_in_first_run), Dialog::Models("lab".into()), "the first launch asks in its next step");

        // No models yet: nothing to pick, and Esc still leaves.
        assert_eq!(add(&mut cx, open), choose);
        cx.run_until_parked();
        assert!(cx.update(|_, cx| opened(cx).unwrap().view.read(cx).picker.is_none()));
        // The step looks for models until a refresh of the catalog ends.
        cx.update(|_, cx| {
            cx.default_global::<Providers>().catalog = Some(Arc::new(dove_llm::Catalog::from_models(Vec::new())));
            providers::refresh_catalog(cx);
            assert!(providers::refreshing(cx));
        });
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| providers::refreshing(cx)));
        cx.simulate_keystrokes("escape");
        assert!(cx.update(|_, cx| opened(cx).is_none()), "the step can be left");
        assert_eq!(lead(), None, "and leaves no model chosen");

        // Its models come first in the list, and the keys pick one.
        assert_eq!(add(&mut cx, open), choose);
        cx.update(|_, cx| {
            tasks::set_model_choices(vec![listed("openai", "gpt"), listed("lab", "llama"), listed("lab", "qwen")], cx);
            cx.refresh_windows();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| opened(cx).is_none()), "picking closes the dialog");
        assert_eq!(lead().as_deref(), Some("lab/qwen"));

        assert_eq!(add(&mut cx, open), Dialog::Models("lab".into()), "a chosen default isn't asked for again");
        assert_eq!(lead().as_deref(), Some("lab/qwen"));
    }

    #[test]
    fn subscriptions_are_categorized_priced_and_paired() {
        let specs = dove_llm::catalog::spec::providers();
        let make = |id: &str| {
            let entry = crate::ai::provider_roster::roster::Entry::from_spec(specs.get(id).expect(id));
            Provider {
                local: crate::ai::is_local_provider(&entry.id),
                entry,
                models: 0,
                base_url: String::new(),
                key_hint: None,
                login: false,
                env_var: None,
            }
        };
        let codex = make("openai-codex");
        let claude = make("anthropic");
        let claude_api = make("anthropic-api");
        let openai = make("openai");
        let mistral = make("mistral");
        let ollama = make("ollama");
        let snowflake = make("snowflake");
        let cf_workers = make("cloudflare-workers-ai");
        let cf_gateway = make("cloudflare-ai-gateway");
        let kilo = make("kilo");
        let xiaomi = make("xiaomi");
        let openrouter = make("openrouter");

        assert_eq!(category_of(&codex), Category::Subscriptions);
        assert_eq!(category_of(&claude), Category::Subscriptions);
        assert_eq!(category_of(&claude_api), Category::Cloud);
        assert_eq!(category_of(&snowflake), Category::BigClouds);
        assert_eq!(category_of(&cf_workers), Category::BigClouds);
        assert_eq!(category_of(&cf_gateway), Category::Gateways);
        assert_eq!(category_of(&kilo), Category::Gateways);
        assert_eq!(category_of(&xiaomi), Category::Cloud);
        assert!(in_category(&codex, Category::Subscriptions));
        assert!(in_category(&claude, Category::Subscriptions));
        assert!(in_category(&mistral, Category::Subscriptions));
        assert!(in_category(&mistral, Category::Cloud));
        assert!(!in_category(&openai, Category::Subscriptions));
        assert!(!in_category(&ollama, Category::Subscriptions));
        assert!(!in_category(&snowflake, Category::Subscriptions));
        assert!(!in_category(&cf_workers, Category::Subscriptions));
        assert!(!in_category(&cf_gateway, Category::Subscriptions));
        assert!(!in_category(&kilo, Category::Subscriptions));
        assert!(!in_category(&xiaomi, Category::Subscriptions));
        assert!(!in_category(&openrouter, Category::Subscriptions));

        assert_eq!(price_label(&codex), Some("included in plan"));
        assert_eq!(price_label(&claude), Some("included in plan"));
        assert_eq!(price_label(&mistral), Some("plan or pay per use"));
        assert_eq!(price_label(&claude_api), Some("pay per use"));
        assert_eq!(price_label(&snowflake), Some("pay per use"));
        assert_eq!(price_label(&cf_workers), Some("pay per use"));
        assert_eq!(price_label(&cf_gateway), Some("pay per use"));
        assert_eq!(price_label(&kilo), Some("pay per use"));
        assert_eq!(price_label(&xiaomi), Some("pay per use"));
        assert_eq!(price_label(&ollama), Some("free"));

        assert_eq!(paired_provider("openai").map(|(target, ..)| target), Some("openai-codex"));
        assert_eq!(paired_provider("openai-codex").map(|(target, ..)| target), Some("openai"));
        assert_eq!(paired_provider("anthropic-api").map(|(target, ..)| target), Some("anthropic"));
        assert_eq!(paired_provider("anthropic").map(|(target, ..)| target), Some("anthropic-api"));
        assert_eq!(paired_provider("google").map(|(target, ..)| target), Some("google-gemini-cli"));

        assert!(matches_query(&codex, "subscription"));
        assert!(matches_query(&claude, "plan"));
        assert!(matches_query(&mistral, "subscription"));
        assert!(!matches_query(&snowflake, "subscription"));
        assert!(!matches_query(&xiaomi, "subscription"));
        assert!(!matches_query(&kilo, "subscription"));
        assert!(POPULAR.iter().take(4).any(|id| *id == "anthropic"));
        assert!(POPULAR.iter().take(4).any(|id| *id == "openai-codex"));
    }
}
