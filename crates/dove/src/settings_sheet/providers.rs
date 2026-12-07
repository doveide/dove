//! Settings › Providers (`design/code/frame-settings-providers-ivory.html`):
//! where Flock gets its models.
//!
//! Every provider the catalog can sign in to, in the catalog's sign-in order
//! ([`roster`]), under a search field (fuzzy over the name and the id) and
//! the count. **Signed in** holds the ones with a credential (a stored login
//! or key, a key from the environment or `models.yml`, a local server that
//! answers) with what they cost this week and which roles run on them;
//! hovering a stored one offers Sign out or Remove key. **All providers**
//! holds the rest, each with the line that says how it can be set up and its
//! actions:
//!
//! - Sign in runs the provider's catalog login ([`flows`]): a browser login
//!   waits with Open the page again, the paste field and Cancel; a device
//!   login shows its code big in mono with Copy and Open page; a login of its
//!   own asks its questions (an Enterprise domain, an account URL) in the
//!   field first. A login with an account risk (Google Antigravity) shows
//!   the risk and asks before it starts.
//! - Add key opens a masked key field with the provider's instructions and a
//!   link to where its keys come from, checked as you type and saved only
//!   once it checks out.
//! - Rescan probes a local server again; Add endpoint writes an
//!   OpenAI-compatible provider to `models.yml`.

mod flows;
pub(crate) mod roster;

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dove_agents::native;
use dove_llm::{
    AuthStore, Catalog, CredentialSource as _,
    auth::CredentialType,
    catalog::{
        discovery::{self, Kind},
        models_yml::{ModelsConfig, add_endpoint},
        spec,
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(crate) use self::flows::login as run_login;
use self::roster::{Action, Entry, LocalServer, Method, ProviderState, Remove, Row, Standing};
use super::{
    card,
    login::{self, Bridge, LoginEvent, LoginView, PanelButtons, Step},
    section_label,
    surface::{self, accent_button, foot_note, models_label, provider_tile, row_button},
};
use crate::{agents::AgentStore, theme::Tokens};

// Sizes from the frame that no token covers.
const TILE: f32 = 28.;
const NAME_SIZE: f32 = 13.5;
const DOT: f32 = 7.;
/// The key and endpoint fields sit under the name, past the tile.
const FIELD_INDENT: f32 = TILE + 12.;
const SEARCH_HEIGHT: f32 = 32.;
/// A key is checked this long after the last keystroke.
const CHECK_DELAY: Duration = Duration::from_millis(500);
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// What the page shows, as read off the catalog, the store, the session
/// store and the roles.
struct Loaded {
    auth: Arc<AuthStore>,
    catalog: Arc<Catalog>,
    agent_dir: PathBuf,
    entries: Vec<Entry>,
    states: Vec<ProviderState>,
    local: Vec<LocalServer>,
    role_count: usize,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

/// Read everything the page shows. Blocking (SQLite, the keyring on first
/// use, a localhost probe per local server): run off the UI thread.
fn load() -> anyhow::Result<Loaded> {
    let catalog = native::catalog()?;
    let auth = native::auth()?;
    let agent_dir = native::agent_dir().ok_or_else(|| anyhow::anyhow!("no configuration directory"))?;
    let roles = native::roles().unwrap_or_default();
    let spend = native::sessions()
        .and_then(|sessions| sessions.spend_since(now_ms() - WEEK_MS))
        .unwrap_or_else(|err| {
            log::warn!("reading this week's spend: {err:#}");
            Vec::new()
        });
    let stored = auth.stored()?;
    let specs = spec::providers();
    let mut entries: Vec<Entry> = specs.login_roster().map(Entry::from_spec).collect();

    // Every provider a row or a model names, with its model count.
    let mut states: Vec<ProviderState> = Vec::new();
    for entry in &entries {
        if !states.iter().any(|state| *state.id == **entry.credential()) {
            states.push(ProviderState { id: entry.credential().to_string(), ..ProviderState::default() });
        }
    }
    for model in catalog.all().iter() {
        match states.iter_mut().find(|state| *state.id == *model.provider) {
            Some(state) => {
                state.models += 1;
                if state.base_url.is_empty() {
                    state.base_url = model.base_url.to_string();
                }
            }
            None => states.push(ProviderState {
                id: model.provider.to_string(),
                models: 1,
                base_url: model.base_url.to_string(),
                ..ProviderState::default()
            }),
        }
    }
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
    for state in &mut states {
        let spec = specs.get(&state.id);
        state.custom = spec.is_none();
        state.stored_oauth = stored.iter().any(|(id, kind)| *id == state.id && *kind == CredentialType::OAuth);
        state.key_hint = auth.key_hint(&state.id).unwrap_or_default();
        state.revoked = auth.revoked_login(&state.id);
        state.env_var = spec.and_then(|spec| spec.env.iter().find(|name| env(name).is_some()).cloned());
        // A keyless provider (a local engine) "has" a credential without one:
        // it is signed in only with a login or a key of its own.
        let keyless = spec.is_some_and(|spec| spec.allows_missing_api_key);
        state.signed_in = auth.has_credential(&state.id)
            && (!keyless || state.stored_oauth || state.key_hint.is_some() || state.env_var.is_some());
        state.spend = spend.iter().filter(|(id, _)| *id == state.id).map(|(_, usd)| usd).sum();
        state.roles = roles
            .iter()
            .filter(|role| role.model.as_ref().is_some_and(|model| *model.provider == *state.id))
            .map(|role| role.role)
            .collect();
    }
    // Catalog providers outside the sign-in roster (an environment-only
    // provider such as Vertex AI) show once they have a credential.
    for state in states.iter().filter(|state| state.signed_in) {
        if !entries.iter().any(|entry| *entry.id == *state.id || **entry.credential() == *state.id)
            && let Some(spec) = specs.get(&state.id)
        {
            entries.push(Entry::from_spec(spec));
        }
    }

    let (config, _) = ModelsConfig::load(&agent_dir);
    let local = discovery::servers(&config, &env)
        .iter()
        .filter(|server| matches!(server.kind, Kind::Ollama | Kind::LmStudio | Kind::LlamaCpp))
        .map(|server| LocalServer {
            id: server.provider.clone(),
            host: surface::host(&server.api_root).to_string(),
            models: discovery::discover(server, &env).ok().map(|models| models.len()),
        })
        .collect();
    Ok(Loaded {
        role_count: roles.len(),
        auth,
        catalog,
        agent_dir,
        entries,
        states,
        local,
    })
}

/// A key being checked against the provider.
#[derive(Clone, Debug, PartialEq)]
enum Check {
    Empty,
    Checking,
    /// Works; how many models it lists, when the provider says.
    Valid(Option<usize>),
    Invalid(SharedString),
}

/// A login in flight.
struct Login {
    provider: Arc<str>,
    bridge: Arc<Bridge>,
    view: LoginView,
    _events: Task<()>,
}

/// The expanded row.
enum Open {
    /// The account risk of a login, before it starts.
    Warning { provider: Arc<str>, method: usize },
    Key { provider: Arc<str>, method: usize, check: Check, task: Option<Task<()>> },
    Login(Login),
    Endpoint { error: Option<SharedString> },
}

impl Open {
    fn provider(&self) -> &str {
        match self {
            Open::Warning { provider, .. } | Open::Key { provider, .. } | Open::Login(Login { provider, .. }) => provider,
            Open::Endpoint { .. } => "openai-compatible",
        }
    }
}

pub struct ProvidersPage {
    /// Focused while a login runs without a field (a device code, the
    /// wait for the browser), so Esc still reaches the sheet.
    focus_handle: FocusHandle,
    loaded: Option<Loaded>,
    rows: Vec<Row>,
    loading: bool,
    error: Option<SharedString>,
    open: Option<Open>,
    /// A save, sign-out or rescan running in the background.
    busy: Option<Arc<str>>,
    /// The last failure on a row: its provider and why.
    failure: Option<(Arc<str>, SharedString)>,
    hovered: Option<Arc<str>>,
    search_field: Entity<InputState>,
    query: String,
    key_field: Entity<InputState>,
    /// Answers a login's question or takes its pasted redirect URL.
    answer_field: Entity<InputState>,
    name_field: Entity<InputState>,
    url_field: Entity<InputState>,
    endpoint_key_field: Entity<InputState>,
    generation: u64,
    load_task: Option<Task<()>>,
    /// A provider to connect once the providers are read: its id, and
    /// whether by API key rather than signing in ([`Self::connect`]).
    connect: Option<(Arc<str>, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl ProvidersPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_field = cx.new(|cx| InputState::new(window, cx).placeholder("Search providers"));
        let key_field = cx.new(|cx| InputState::new(window, cx).masked(true));
        let answer_field =
            cx.new(|cx| InputState::new(window, cx).placeholder("Paste the URL the browser ended on, or the code"));
        let name_field = cx.new(|cx| InputState::new(window, cx).placeholder("Name, e.g. gpu-box"));
        let url_field = cx.new(|cx| InputState::new(window, cx).placeholder("Base URL, e.g. http://gpu-box:8000/v1"));
        let endpoint_key_field = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("API key (optional)"));
        let subscriptions = vec![
            cx.subscribe_in(&search_field, window, |this, field, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.query = field.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&key_field, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.key_changed(cx),
                InputEvent::PressEnter { .. } => this.save_key(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&answer_field, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_answer(window, cx);
                }
            }),
            cx.subscribe_in(&endpoint_key_field, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.add_endpoint(window, cx);
                }
            }),
        ];
        Self {
            focus_handle: cx.focus_handle(),
            loaded: None,
            rows: Vec::new(),
            loading: true,
            error: None,
            open: None,
            busy: None,
            failure: None,
            hovered: None,
            search_field,
            query: String::new(),
            key_field,
            answer_field,
            name_field,
            url_field,
            endpoint_key_field,
            generation: 0,
            load_task: None,
            connect: None,
            _subscriptions: subscriptions,
        }
    }

    /// Read the providers again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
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
                        this.rows = roster::rows(&loaded.entries, &loaded.states, &loaded.local, loaded.role_count);
                        this.loaded = Some(loaded);
                        this.error = None;
                    }
                    Err(err) => this.error = Some(format!("Flock's providers can't be read: {err}").into()),
                }
                cx.notify();
            });
        }));
    }

    /// Esc: collapse the open row (cancelling a login), else clear the
    /// search. `false` when there was neither.
    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.open.is_some() {
            self.collapse(cx);
            return true;
        }
        if !self.query.is_empty() {
            self.query.clear();
            self.search_field.update(cx, |field, cx| field.set_value("", window, cx));
            cx.notify();
            return true;
        }
        false
    }

    /// The sheet is closing or leaving the page.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.collapse(cx);
        self.failure = None;
    }

    /// Start connecting `provider` as soon as the providers are read: its
    /// sign-in, or with `key` its API key field ("Connect a model" ›
    /// Anthropic › Sign in, OpenAI › Add API key).
    pub fn connect(&mut self, provider: &str, key: bool, cx: &mut Context<Self>) {
        self.connect = Some((provider.into(), key));
        cx.notify();
    }

    fn connect_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((provider, key)) = self.connect.take() else { return };
        let Some(entry) = self.entry(&provider) else {
            self.failure = Some((provider, "This provider isn't in the catalog".into()));
            cx.notify();
            return;
        };
        let method = entry.methods.iter().position(|method| if key { matches!(method, Method::Key(_)) } else { method.signs_in() });
        let action = match method {
            Some(method) if key => Action::AddKey(method),
            Some(method) => Action::SignIn(method),
            // No sign-in: its key, the way it connects.
            None => match entry.methods.iter().position(|method| matches!(method, Method::Key(_))) {
                Some(method) => Action::AddKey(method),
                None => return,
            },
        };
        self.act(provider, action, window, cx);
    }

    fn collapse(&mut self, cx: &mut Context<Self>) {
        if let Some(Open::Login(login)) = self.open.take() {
            login.bridge.close();
        }
        cx.notify();
    }

    fn entry(&self, provider: &str) -> Option<&Entry> {
        self.loaded.as_ref()?.entries.iter().find(|entry| &*entry.id == provider)
    }

    fn name(&self, provider: &str) -> String {
        self.entry(provider).map_or_else(|| provider.to_string(), |entry| entry.name.clone())
    }

    fn base_url(&self, provider: &str) -> String {
        self.loaded
            .as_ref()
            .and_then(|loaded| loaded.states.iter().find(|state| state.id == provider))
            .map(|state| state.base_url.clone())
            .unwrap_or_default()
    }

    fn act(&mut self, provider: Arc<str>, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.collapse(cx);
        self.failure = None;
        match action {
            Action::SignIn(method) => {
                if self.entry(&provider).is_some_and(|entry| entry.warning.is_some()) {
                    self.open = Some(Open::Warning { provider, method });
                    self.focus_handle.focus(window, cx);
                } else {
                    self.sign_in(provider, method, window, cx);
                }
            }
            Action::AddKey(method) => {
                let help = match self.entry(&provider).and_then(|entry| entry.methods.get(method)) {
                    Some(Method::Key(help)) => help.clone(),
                    _ => Default::default(),
                };
                let name = self.name(&provider);
                let placeholder = help
                    .placeholder
                    .filter(|placeholder| !placeholder.is_empty())
                    .map_or_else(|| format!("Paste your {name} API key"), |example| format!("Paste your key, e.g. {example}"));
                self.key_field.update(cx, |field, cx| {
                    field.set_placeholder(placeholder, window, cx);
                    field.set_value("", window, cx);
                    field.focus(window, cx);
                });
                self.open = Some(Open::Key { provider, method, check: Check::Empty, task: None });
            }
            Action::Rescan => {
                let catalog = self.loaded.as_ref().map(|loaded| loaded.catalog.clone());
                self.run(provider, move || {
                    if let Some(catalog) = catalog {
                        catalog.rescan();
                    }
                    Ok(())
                }, cx);
            }
            Action::AddEndpoint => {
                for field in [&self.name_field, &self.url_field, &self.endpoint_key_field] {
                    field.update(cx, |field, cx| field.set_value("", window, cx));
                }
                self.name_field.update(cx, |field, cx| field.focus(window, cx));
                self.open = Some(Open::Endpoint { error: None });
            }
        }
        cx.notify();
    }

    /// The key changed: check it once typing pauses.
    fn key_changed(&mut self, cx: &mut Context<Self>) {
        let key = self.key_field.read(cx).value().trim().to_string();
        let Some(Open::Key { provider, check, task, .. }) = &mut self.open else { return };
        if key.is_empty() {
            *check = Check::Empty;
            *task = None;
            cx.notify();
            return;
        }
        *check = Check::Checking;
        let provider = provider.clone();
        let base_url = self.base_url(&provider);
        let catalog_count =
            self.loaded.as_ref().and_then(|loaded| loaded.states.iter().find(|state| *state.id == *provider)).map(|state| state.models);
        let checking = provider.clone();
        let new_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let result = cx
                .background_executor()
                .spawn(async move { flows::check(&checking, &base_url, &key).map_err(|err| format!("{err:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(Open::Key { provider: open, check, .. }) = &mut this.open
                    && *open == provider
                {
                    *check = match result {
                        // A provider without a per-key list counts the catalog's.
                        Ok(listed) => Check::Valid(listed.or(catalog_count).filter(|count| *count > 0)),
                        Err(err) => Check::Invalid(err.into()),
                    };
                    cx.notify();
                }
            });
        });
        if let Some(Open::Key { task, .. }) = &mut self.open {
            *task = Some(new_task);
        }
        cx.notify();
    }

    /// Save key (or ↵ in the field): only a key that checked out, stored
    /// where the provider's credentials live.
    fn save_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Open::Key { provider, check: Check::Valid(_), .. }) = &self.open else { return };
        let Some(auth) = self.loaded.as_ref().map(|loaded| loaded.auth.clone()) else { return };
        let provider = provider.clone();
        let credential = self.entry(&provider).map_or_else(|| provider.clone(), |entry| entry.credential().clone());
        let key = self.key_field.read(cx).value().trim().to_string();
        self.key_field.update(cx, |field, cx| field.set_value("", window, cx));
        self.open = None;
        self.run(provider, move || auth.set_api_key(&credential, &key), cx);
    }

    fn sign_in(&mut self, provider: Arc<str>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(auth) = self.loaded.as_ref().map(|loaded| loaded.auth.clone()) else { return };
        let Some(method) = self.entry(&provider).and_then(|entry| entry.methods.get(index)).cloned() else { return };
        let id = provider.to_string();
        let (bridge, rx) = match login::spawn("flock-login", move |ui| flows::login(&auth, &id, index, &method, ui)) {
            Ok(login) => login,
            Err(err) => {
                self.failure = Some((provider, format!("Sign-in failed: {err}").into()));
                return;
            }
        };
        let events = cx.spawn_in(window, {
            let provider = provider.clone();
            async move |this, cx| {
                while let Ok(event) = rx.recv().await {
                    let finished = matches!(event, LoginEvent::Finished(_));
                    let alive = this.update_in(cx, |this, window, cx| this.on_login(&provider, event, window, cx));
                    if finished || alive.is_err() {
                        break;
                    }
                }
            }
        });
        self.answer_field.update(cx, |field, cx| field.set_value("", window, cx));
        self.open = Some(Open::Login(Login { provider, bridge, view: LoginView::default(), _events: events }));
        self.focus_handle.focus(window, cx);
    }

    fn on_login(&mut self, provider: &Arc<str>, event: LoginEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Open::Login(login)) = &mut self.open else { return };
        if login.provider != *provider {
            return;
        }
        match login.view.apply(event) {
            Step::Nothing => {}
            Step::OpenBrowser(url) => crate::automation::open_url(&url, cx),
            Step::Ask(prompt) => self.answer_field.update(cx, |field, cx| {
                let placeholder = prompt.placeholder.clone().filter(|placeholder| !placeholder.is_empty());
                field.set_masked(prompt.secret, window, cx);
                field.set_placeholder(
                    placeholder.unwrap_or_else(|| "Paste the URL the browser ended on, or the code".into()),
                    window,
                    cx,
                );
                field.set_value("", window, cx);
                field.focus(window, cx);
            }),
            Step::Finished(result) => {
                self.open = None;
                if let Err(err) = result {
                    self.failure = Some((provider.clone(), format!("Sign-in failed: {err}").into()));
                }
                self.credentials_changed(cx);
            }
        }
        cx.notify();
    }

    /// Continue (or ↵ in the field): hand the answer to the login.
    fn submit_answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.answer_field.read(cx).value().trim().to_string();
        let Some(Open::Login(login)) = &mut self.open else { return };
        let Some(prompt) = login.view.field() else { return };
        if text.is_empty() && !prompt.allow_empty {
            return;
        }
        login.bridge.answer(text);
        login.view.answered();
        self.answer_field.update(cx, |field, cx| field.set_value("", window, cx));
        cx.notify();
    }

    fn copy_code(&mut self, cx: &mut Context<Self>) {
        let Some(Open::Login(login)) = &mut self.open else { return };
        let Some(device) = &login.view.device else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(device.user_code.clone()));
        login.view.copied = true;
        cx.notify();
    }

    /// Add endpoint: check the key (when there is one), write `models.yml`,
    /// store the key, then rescan so its models appear.
    fn add_endpoint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Open::Endpoint { error }) = &mut self.open else { return };
        let Some(loaded) = self.loaded.as_ref() else { return };
        let name = self.name_field.read(cx).value().trim().to_string();
        let url = self.url_field.read(cx).value().trim().to_string();
        let key = self.endpoint_key_field.read(cx).value().trim().to_string();
        if name.is_empty() || url.is_empty() {
            *error = Some("Give the endpoint a name and a base URL.".into());
            cx.notify();
            return;
        }
        let (auth, catalog, agent_dir) = (loaded.auth.clone(), loaded.catalog.clone(), loaded.agent_dir.clone());
        self.endpoint_key_field.update(cx, |field, cx| field.set_value("", window, cx));
        self.open = None;
        self.run("openai-compatible".into(), move || {
            if !key.is_empty() {
                flows::check(&name, &url, &key)?;
            }
            add_endpoint(&agent_dir, &name, &url, key.is_empty())?;
            if !key.is_empty() {
                auth.set_api_key(&name, &key)?;
            }
            auth.reload_config();
            catalog.rescan();
            Ok(())
        }, cx);
    }

    fn remove(&mut self, provider: Arc<str>, cx: &mut Context<Self>) {
        let Some(auth) = self.loaded.as_ref().map(|loaded| loaded.auth.clone()) else { return };
        let credential = self.entry(&provider).map_or_else(|| provider.clone(), |entry| entry.credential().clone());
        self.run(provider, move || auth.logout(&credential), cx);
    }

    /// Run a change off the UI thread, then read the page again; a failure
    /// shows on `provider`'s row.
    fn run(&mut self, provider: Arc<str>, work: impl FnOnce() -> anyhow::Result<()> + Send + 'static, cx: &mut Context<Self>) {
        self.busy = Some(provider.clone());
        self.failure = None;
        let work = cx.background_executor().spawn(async move { work().map_err(|err| format!("{err:#}")) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                if let Err(err) = result {
                    this.failure = Some((provider, err.into()));
                }
                this.credentials_changed(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Credentials changed: read the page again, and Flock's entry.
    fn credentials_changed(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        AgentStore::global(cx).update(cx, |store, cx| store.refresh_flock(cx));
        cx.notify();
    }

    // Drawing.

    fn section_head(label: &'static str, note: SharedString, t: &Tokens) -> Div {
        h_flex()
            .flex_none()
            .w_full()
            .gap(px(8.))
            .child(section_label(label, t))
            .child(div().flex_1())
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(note))
    }

    /// The search field and the count over the lists.
    fn render_search(&self, shown: usize, t: &Tokens) -> Div {
        // Providers, not the OpenAI-compatible endpoint row.
        let total = self.rows.iter().filter(|row| row.standing != Standing::Endpoint).count();
        let count = if self.query.trim().is_empty() {
            format!("{total} providers")
        } else {
            format!("{shown} of {total}")
        };
        h_flex()
            .flex_none()
            .w_full()
            .gap(px(12.))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(SEARCH_HEIGHT))
                    .gap(px(8.))
                    .px(px(10.))
                    .rounded(px(9.))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border_strong)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search_field).appearance(false).px_0().py_0().text_size(t.row_size)),
                    ),
            )
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(count))
    }

    /// A row's tile and name block: the name, its chips and the status line.
    fn identity(row: &Row, status: SharedString, status_color: Hsla, t: &Tokens) -> Div {
        let warning = row.warning.is_some().then(|| {
            h_flex()
                .flex_none()
                .gap(px(4.))
                .px(px(7.))
                .py(px(1.))
                .rounded(px(6.))
                .bg(t.warning.opacity(0.14))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.warning)
                .child(Icon::new(IconName::TriangleAlert).size(px(11.)).text_color(t.warning))
                .child("At your own risk")
        });
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(12.))
            .child(provider_tile(&row.id, &row.name, TILE, false, t))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(7.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(NAME_SIZE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(row.name.clone()),
                            )
                            .children(warning),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(status_color).child(status)),
            )
    }

    fn render_row(&self, ix: usize, last: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[ix];
        let open = self.open.as_ref().filter(|open| open.provider() == &*row.id);
        let hovered = self.hovered.as_deref() == Some(&*row.id);
        let busy = self.busy.as_deref() == Some(&*row.id);
        let (status, color): (SharedString, Hsla) = match &self.failure {
            Some((id, why)) if *id == row.id => (why.clone(), t.danger),
            _ if row.connected() => (row.status.clone().into(), t.text_secondary),
            _ if row.standing == Standing::Revoked => (row.status.clone().into(), t.warning),
            _ => (row.status.clone().into(), t.text_muted),
        };
        let mut head = h_flex().w_full().gap(px(12.)).child(Self::identity(row, status, color, t));
        if row.connected() {
            let trailing = if busy {
                Spinner::new().xsmall().color(t.text_muted).into_any_element()
            } else if let (true, Some(remove)) = (hovered, row.remove) {
                let label = match remove {
                    Remove::SignOut => "Sign out",
                    Remove::RemoveKey => "Remove key",
                };
                let id = row.id.clone();
                row_button(("providers-remove", ix), label, t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.remove(id.clone(), cx)))
                    .into_any_element()
            } else {
                div().flex_none().size(px(DOT)).rounded_full().bg(t.status_done).into_any_element()
            };
            head = head
                .child(
                    v_flex()
                        .flex_none()
                        .gap(px(3.))
                        .items_end()
                        .children(row.spend.clone().map(|spend| div().text_size(t.row_size).text_color(t.text).child(spend)))
                        .children(
                            row.used_by.clone().map(|used| div().text_size(px(11.5)).text_color(t.text_muted).child(used)),
                        ),
                )
                .child(div().flex_none().w(px(4.)))
                .child(trailing);
        } else if busy {
            head = head.child(Spinner::new().xsmall().color(t.text_muted));
        } else if open.is_none() {
            head = head.children(row.actions.iter().enumerate().map(|(n, action)| {
                let label = match action {
                    Action::SignIn(_) => "Sign in",
                    Action::AddKey(_) => "Add key",
                    Action::Rescan => "Rescan",
                    Action::AddEndpoint => "Add endpoint",
                };
                let (id, action) = (row.id.clone(), *action);
                row_button(ElementId::NamedInteger("providers-action".into(), (ix * 4 + n) as u64), label, t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.act(id.clone(), action, window, cx)))
            }));
        }
        let hover_id = row.id.clone();
        let body = open.map(|open| self.render_open(open, t, cx));
        v_flex()
            .id(("providers-row", ix))
            .w_full()
            .gap(px(10.))
            .pt(px(11.))
            .pb(px(if body.is_some() { 12. } else { 11. }))
            .px(px(16.))
            .when(body.is_some(), |item| item.bg(t.accent_tint))
            .when(!last, |item| item.border_b_1().border_color(t.border))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let now = hovered.then(|| hover_id.clone());
                if this.hovered != now && (*hovered || this.hovered.as_ref() == Some(&hover_id)) {
                    this.hovered = now;
                    cx.notify();
                }
            }))
            .child(head)
            .children(body)
            .into_any_element()
    }

    /// The expanded row: the risk before a login, the key field, the login
    /// or the endpoint.
    fn render_open(&self, open: &Open, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let solid = Hsla { a: 1., ..t.panel_bg };
        let field_box = |field: &Entity<InputState>, lock: bool, mono: bool| {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(solid)
                .border_1()
                .border_color(t.border_strong)
                .when(lock, |row| row.child(Icon::new(IconName::Lock).size(px(13.)).text_color(t.text_muted)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(mono, |cell| cell.font_family(t.mono_font.clone()))
                        .child(Input::new(field).appearance(false).px_0().py_0().text_size(px(12.))),
                )
        };
        let cancel = || {
            row_button("providers-cancel", "Cancel", t)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.collapse(cx)))
        };
        match open {
            Open::Warning { provider, method } => {
                let warning = self.entry(provider).and_then(|entry| entry.warning.clone()).unwrap_or_default();
                let (id, method) = (provider.clone(), *method);
                v_flex()
                    .w_full()
                    .gap(px(10.))
                    .pl(px(FIELD_INDENT))
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(8.))
                            .p(px(10.))
                            .rounded(px(8.))
                            .bg(t.warning.opacity(0.1))
                            .border_1()
                            .border_color(t.warning.opacity(0.35))
                            .child(
                                div()
                                    .flex_none()
                                    .pt(px(2.))
                                    .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.warning)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .line_height(px(18.))
                                    .text_color(t.text)
                                    .child(warning),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .child(div().flex_1())
                            .child(cancel())
                            .child(accent_button("providers-accept-risk", "Sign in anyway", true, t).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open = None;
                                    this.sign_in(id.clone(), method, window, cx);
                                    cx.notify();
                                }),
                            )),
                    )
                    .into_any_element()
            }
            Open::Key { provider, method, check, .. } => {
                let help = match self.entry(provider).and_then(|entry| entry.methods.get(*method)) {
                    Some(Method::Key(help)) => Some(help.clone()),
                    _ => None,
                };
                let status = match check {
                    Check::Empty => None,
                    Check::Checking => Some(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .child(Spinner::new().xsmall().color(t.text_muted))
                            .child(div().text_size(px(11.)).text_color(t.text_muted).child("checking"))
                            .into_any_element(),
                    ),
                    Check::Valid(count) => Some(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.status_done))
                            .child(div().text_size(px(11.)).text_color(t.status_done).child(match count {
                                Some(n) => format!("valid · {}", models_label(*n)),
                                None => "valid".to_string(),
                            }))
                            .into_any_element(),
                    ),
                    Check::Invalid(why) => Some(
                        h_flex()
                            .flex_none()
                            .max_w(px(260.))
                            .gap(px(4.))
                            .child(Icon::new(IconName::CircleX).size(px(12.)).text_color(t.danger))
                            .child(div().truncate().text_size(px(11.)).text_color(t.danger).child(why.clone()))
                            .into_any_element(),
                    ),
                };
                let valid = matches!(check, Check::Valid(_));
                let link = help.as_ref().and_then(|help| help.url.clone()).map(|url| {
                    let label = format!("Get a key at {}", surface::host(&url));
                    h_flex()
                        .id("providers-key-page")
                        .flex_none()
                        .gap(px(4.))
                        .cursor_pointer()
                        .hover(|style| style.opacity(0.75))
                        .text_size(px(12.))
                        .text_color(t.link)
                        .on_click(move |_, _, cx| crate::automation::open_url(&url, cx))
                        .child(label)
                        .child(Icon::new(IconName::ExternalLink).size(px(11.)).text_color(t.link))
                });
                let instructions = help.as_ref().and_then(|help| help.instructions.clone().or(help.prompt.clone()));
                let guide = (instructions.is_some() || link.is_some()).then(|| {
                    h_flex()
                        .w_full()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(t.text_secondary)
                                .children(instructions),
                        )
                        .children(link)
                });
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .pl(px(FIELD_INDENT))
                    .children(guide)
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .child(field_box(&self.key_field, true, true).children(status))
                            .child(cancel())
                            .child(accent_button("providers-save-key", "Save key", valid, t).when(valid, |button| {
                                button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save_key(window, cx)))
                            })),
                    )
                    .into_any_element()
            }
            Open::Login(login) => {
                let label = if login.view.copied { "Copied" } else { "Copy" };
                let copy = h_flex()
                    .id("providers-copy-code")
                    .flex_none()
                    .gap(px(5.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover({
                        let hover = t.hover_bg;
                        move |style| style.bg(hover)
                    })
                    .text_size(px(12.))
                    .text_color(t.text)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_code(cx)))
                    .child(
                        Icon::new(if login.view.copied { IconName::Check } else { IconName::Copy })
                            .size(px(12.))
                            .text_color(t.text_secondary),
                    )
                    .child(label);
                let enabled = login.view.field().is_some_and(|prompt| prompt.allow_empty)
                    || !self.answer_field.read(cx).value().trim().is_empty();
                let submit = accent_button("providers-answer", "Continue", enabled, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit_answer(window, cx)));
                let buttons = PanelButtons {
                    cancel: cancel().into_any_element(),
                    submit: submit.into_any_element(),
                    copy: copy.into_any_element(),
                };
                login::panel(&login.view, &self.answer_field, 0., buttons, t)
                    .pr_0()
                    .pb_0()
                    .pl(px(FIELD_INDENT))
                    .into_any_element()
            }
            Open::Endpoint { error } => v_flex()
                .w_full()
                .gap(px(8.))
                .pl(px(FIELD_INDENT))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(div().flex_none().w(px(180.)).child(field_box(&self.name_field, false, true)))
                        .child(field_box(&self.url_field, false, true)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(field_box(&self.endpoint_key_field, true, true))
                        .child(cancel())
                        .child(
                            accent_button("providers-add-endpoint", "Add endpoint", true, t).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| this.add_endpoint(window, cx),
                            )),
                        ),
                )
                .children(error.clone().map(|error| div().text_size(px(11.5)).text_color(t.danger).child(error)))
                .into_any_element(),
        }
    }

    /// One card of rows (the `shown` indexes), entering one after another.
    fn render_card(&self, shown: &[usize], index: &mut usize, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let mut body = card(t).flex_none();
        for (n, ix) in shown.iter().enumerate() {
            let row = self.render_row(*ix, n + 1 == shown.len(), t, cx);
            body = body.child(surface::enter(row, "providers-enter", self.generation, index, cx));
        }
        body
    }
}

impl Render for ProvidersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.loading && self.loaded.is_some() && self.connect.is_some() {
            cx.defer_in(window, |this, window, cx| this.connect_now(window, cx));
        }
        let t = crate::theme::tokens(cx);
        let page = v_flex().track_focus(&self.focus_handle).w_full().flex_1().gap(px(14.));
        if self.loading {
            return page.child(super::page_status("Reading your providers…", true, &t));
        }
        if let Some(error) = &self.error {
            return page.child(div().w_full().py(px(40.)).text_size(t.ui_size).text_color(t.danger).child(error.clone()));
        }
        let shown = roster::search(&self.rows, &self.query);
        let (signed, rest): (Vec<usize>, Vec<usize>) = shown.iter().copied().partition(|ix| self.rows[*ix].connected());
        let providers_shown = shown.iter().filter(|ix| self.rows[**ix].standing != Standing::Endpoint).count();
        let mut page = page.child(self.render_search(providers_shown, &t));
        if let Some(notice) = self.loaded.as_ref().and_then(|loaded| loaded.auth.recovery_notice()) {
            page = page.child(div().text_size(t.ui_size).text_color(t.warning).child(notice));
        }
        let mut index = 0;
        if !signed.is_empty() {
            let models: usize = self.loaded.as_ref().map_or(0, |loaded| {
                let catalog: usize = signed
                    .iter()
                    .filter_map(|ix| loaded.states.iter().find(|state| *state.id == *self.rows[*ix].id))
                    .map(|state| state.models)
                    .sum();
                let local: usize = loaded
                    .local
                    .iter()
                    .filter(|server| signed.iter().any(|ix| *self.rows[*ix].id == *server.id))
                    .filter_map(|server| server.models)
                    .sum();
                catalog + local
            });
            let providers = match signed.len() {
                1 => "1 provider".to_string(),
                n => format!("{n} providers"),
            };
            let counts: SharedString = format!("{providers} · {}", models_label(models)).into();
            page = page.child(Self::section_head("Signed in", counts, &t)).child(self.render_card(&signed, &mut index, &t, cx));
        }
        if !rest.is_empty() {
            page = page
                .child(Self::section_head("All providers", "Sign in with a plan you pay for, or add a key".into(), &t))
                .child(self.render_card(&rest, &mut index, &t, cx));
        }
        if shown.is_empty() {
            page = page.child(
                div()
                    .w_full()
                    .py(px(28.))
                    .flex()
                    .justify_center()
                    .text_size(t.ui_size)
                    .text_color(t.text_muted)
                    .child(format!("No provider matches “{}”", self.query.trim())),
            );
        }
        page.child(div().flex_1()).child(foot_note(IconName::Lock, key_note(), &t))
    }
}

/// Where logins live, as the foot says it.
fn key_note() -> &'static str {
    if cfg!(windows) {
        "Logins and keys are sealed in auth.db with a key held by Windows Credential Manager. Nothing leaves this \
         machine except calls to the provider."
    } else if cfg!(target_os = "linux") {
        "Logins and keys are sealed in auth.db with a private auth.key. Keep backups containing both files private."
    } else {
        "Logins and keys are sealed in auth.db with a key held by the system keyring. Nothing leaves this machine \
         except calls to the provider."
    }
}
