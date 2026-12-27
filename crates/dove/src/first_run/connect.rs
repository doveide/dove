//! Step 2, "Connect a model" (frame 144228, and 145946's "Checking a key",
//! "A key that doesn't work", "Local models: Ollama not installed",
//! "Offline" and "Searching 94 providers"): a key found in the environment
//! offered first, the popular providers as tiles (or the ones on this
//! computer, or all of them as a list), and the chosen one's panel: its key
//! checked as it is typed and saved in the system's keychain, or for Ollama
//! and LM Studio whether they are installed and running. Built on Settings ›
//! AI and models' providers ([`crate::ai::providers`]); signing in and any
//! OpenAI-compatible server open its provider dialog.

use std::{
    io::{Read as _, Write as _},
    net::{TcpStream, ToSocketAddrs as _},
    sync::Arc,
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, input::Input};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::FirstRun;
use crate::{
    ai::{
        dialog::{self, Dialog},
        models,
        providers::{self, Check, Provider, Providers},
    },
    projects::ui,
    theme::{Tokens, tokens, with_alpha},
};

/// Which providers the tiles show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Filter {
    Popular,
    Subscriptions,
    Local,
    All,
}

/// Ollama's or LM Studio's state on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Local {
    Unknown,
    /// Running, with this many models.
    Running(usize),
    NotRunning,
    NotInstalled,
}

/// The popular tiles: id, the name the design gives it, what it offers.
const POPULAR: [(&str, &str, &str); 8] = [
    ("anthropic-api", "Anthropic", "Opus, Sonnet, Haiku"),
    ("openai", "OpenAI", "GPT-5, o-series"),
    ("google", "Google", "Gemini 3"),
    ("openrouter", "OpenRouter", "One key, 300+ models"),
    ("deepseek", "DeepSeek", "V4, R2"),
    ("mistral", "Mistral", "Codestral, Large"),
    ("ollama", "Ollama", "On this computer · free"),
    ("lm-studio", "LM Studio", "On this computer · free"),
];

/// A key provider whose plan signs in instead: its id, the login's id, the
/// plan's name (the old first run's Flock sign-in).
const PLANS: [(&str, &str, &str); 5] = [
    ("anthropic-api", "anthropic", "Claude Pro or Max"),
    ("openai", "openai-codex", "ChatGPT Plus or Pro"),
    ("google", "google-gemini-cli", "a Google account (Gemini CLI)"),
    ("xai", "xai-oauth", "SuperGrok or X Premium+"),
    ("zai", "zai-coding-plan", "a Z.AI Coding Plan"),
];

/// The step's state, kept in [`FirstRun`].
pub(super) struct Connect {
    pub filter: Filter,
    pub selected: Option<Arc<str>>,
    /// The provider the key field is for.
    pub key_for: Option<Arc<str>>,
    pub check: Check,
    pub check_task: Option<Task<()>>,
    pub busy: bool,
    pub error: Option<SharedString>,
    pub reveal: bool,
    /// A saved key shown in full (Show), with its provider.
    pub saved_key: Option<(Arc<str>, String)>,
    pub env_dismissed: bool,
    /// Whether the internet can be reached (`None` until probed).
    pub online: Option<bool>,
    pub ollama: Local,
    pub lm_studio: Local,
    /// Keys saved while offline, checked once back online.
    pub unchecked: Vec<(Arc<str>, String)>,
    pub probe: Option<Task<()>>,
}

impl Default for Connect {
    fn default() -> Self {
        Self {
            filter: Filter::Popular,
            selected: None,
            key_for: None,
            check: Check::Empty,
            check_task: None,
            busy: false,
            error: None,
            reveal: false,
            saved_key: None,
            env_dismissed: false,
            online: None,
            ollama: Local::Unknown,
            lm_studio: Local::Unknown,
            unchecked: Vec::new(),
            probe: None,
        }
    }
}

/// A plain HTTP GET to a server on this computer; its body.
fn local_get(port: u16, path: &str) -> Option<String> {
    let address = ("127.0.0.1", port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(600)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(stream, "GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    answer.split_once("\r\n\r\n").map(|(_, body)| body.to_string())
}

/// How many models a model list names: Ollama's `models`, OpenAI's `data`.
pub fn count_models(body: &str) -> Option<usize> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value.get("models").or_else(|| value.get("data")).and_then(|list| list.as_array()).map(Vec::len)
}

fn installed(program: &str, folders: &[&str]) -> bool {
    dove_os::paths::find_program(program).is_some()
        || dove_os::paths::app_roots().iter().any(|root| folders.iter().any(|folder| root.join(folder).is_dir()))
        || dove_home::home_dir().is_some_and(|home| home.join(format!(".{program}")).is_dir())
}

/// Ollama's and LM Studio's state.
fn probe_local() -> (Local, Local) {
    let ollama = match local_get(11434, "/api/tags").and_then(|body| count_models(&body)) {
        Some(models) => Local::Running(models),
        None if installed("ollama", &["Ollama", "Ollama.app"]) => Local::NotRunning,
        None => Local::NotInstalled,
    };
    let lm_studio = match local_get(1234, "/v1/models").and_then(|body| count_models(&body)) {
        Some(models) => Local::Running(models),
        None if installed("lms", &["LM Studio", "LM Studio.app", "lm-studio"])
            || dove_home::home_dir().is_some_and(|home| home.join(".lmstudio").is_dir()) =>
        {
            Local::NotRunning
        }
        None => Local::NotInstalled,
    };
    (ollama, lm_studio)
}

/// Whether the internet answers: a TLS port of two well-known hosts.
fn online() -> bool {
    ["api.anthropic.com:443", "github.com:443"].iter().any(|host| {
        host.to_socket_addrs()
            .ok()
            .and_then(|mut addresses| addresses.next())
            .is_some_and(|address| TcpStream::connect_timeout(&address, Duration::from_millis(2500)).is_ok())
    })
}

fn is_local(id: &str) -> bool {
    matches!(id, "ollama" | "lm-studio")
}

impl FirstRun {
    /// The step shows: read the models (a key saved before, or a provider
    /// of `models.yml`, is connected already), probe the local servers and
    /// the internet, again every few seconds while it shows.
    pub(super) fn start_probing(&mut self, cx: &mut Context<Self>) {
        if self.connect.probe.is_some() {
            return;
        }
        crate::tasks::load_models(cx);
        self.connect.probe = Some(cx.spawn(async move |this, cx| {
            loop {
                let (local, online) = cx.background_executor().spawn(async { (probe_local(), online()) }).await;
                let showing = this.update(cx, |this, cx| this.probed(local, online, cx));
                if !matches!(showing, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(3)).await;
            }
            let _ = this.update(cx, |this, _| this.connect.probe = None);
        }));
    }

    /// What the probe found; whether to go on probing.
    fn probed(&mut self, (ollama, lm_studio): (Local, Local), online: bool, cx: &mut Context<Self>) -> bool {
        let state = &mut self.connect;
        let back_online = state.online == Some(false) && online;
        state.online = Some(online);
        for (id, now, before) in [("ollama", ollama, state.ollama), ("lm-studio", lm_studio, state.lm_studio)] {
            // A local server that just started connects by itself.
            if matches!(now, Local::Running(_)) && !matches!(before, Local::Running(_)) && !has_models(id, cx) {
                providers::connect(id, cx);
                providers::changed(cx);
            }
        }
        state.ollama = ollama;
        state.lm_studio = lm_studio;
        if back_online {
            for (id, key) in self.connect.unchecked.clone() {
                self.check_saved(id, key, cx);
            }
        }
        cx.notify();
        self.step == super::Step::Connect
    }

    fn local_state(&self, id: &str) -> Local {
        match id {
            "ollama" => self.connect.ollama,
            "lm-studio" => self.connect.lm_studio,
            _ => Local::Unknown,
        }
    }

    pub(super) fn select(&mut self, id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        self.connect.selected = Some(id.clone());
        self.connect.error = None;
        self.connect.reveal = false;
        if self.connect.key_for.as_ref() != Some(&id) {
            self.connect.key_for = Some(id.clone());
            self.connect.check = Check::Empty;
            self.connect.check_task = None;
            let placeholder =
                providers::provider(&id, cx).and_then(|info| info.key_help()?.placeholder.clone()).unwrap_or_else(|| "Paste a key".into());
            self.key.update(cx, |field, cx| {
                field.set_value("", window, cx);
                field.set_masked(true, window, cx);
                field.set_placeholder(placeholder, window, cx);
            });
        }
        if !is_local(&id) && !has_models(&id, cx) {
            self.key.update(cx, |field, cx| field.focus(window, cx));
        }
        cx.notify();
    }

    /// The key field changed: check it after a pause, unless offline.
    pub(super) fn key_changed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.connect.key_for.clone() else { return };
        let key = self.key.read(cx).value().trim().to_string();
        self.connect.error = None;
        if key.is_empty() {
            self.connect.check = Check::Empty;
            self.connect.check_task = None;
            cx.notify();
            return;
        }
        if self.connect.online == Some(false) {
            self.connect.check = Check::Empty;
            cx.notify();
            return;
        }
        let base_url = providers::provider(&id, cx).map(|info| info.base_url).unwrap_or_default();
        self.connect.check = Check::Checking;
        self.connect.check_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(providers::CHECK_DELAY).await;
            let result = cx
                .background_executor()
                .spawn(async move { crate::ai::provider_roster::flows::check(&id, &base_url, &key).map_err(|error| format!("{error:#}")) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.connect.check = match result {
                    Ok(listed) => Check::Valid(listed.filter(|count| *count > 0)),
                    Err(error) => Check::Invalid(error.into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Save the typed key once it checked out (or, offline, unchecked).
    pub(super) fn connect_key(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.connect.key_for.clone() else { return };
        let offline = self.connect.online == Some(false);
        if !offline && !matches!(self.connect.check, Check::Valid(_)) {
            return;
        }
        let key = self.key.read(cx).value().trim().to_string();
        let kept = key.clone();
        if key.is_empty() {
            return;
        }
        let Some(info) = providers::provider(&id, cx) else { return };
        let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) else { return };
        let credential = info.credential();
        self.connect.busy = true;
        let this = cx.entity().downgrade();
        let saved = id.clone();
        providers::save_api_key(
            auth,
            credential,
            key,
            !offline,
            move |result, cx| {
                providers::connect(&saved, cx);
                let _ = this.update(cx, |this, cx| {
                    this.connect.busy = false;
                    match result {
                        Ok(()) => {
                            if offline {
                                this.connect.unchecked.push((saved.clone(), kept.clone()));
                            }
                            this.connect.check = Check::Empty;
                            this.connect.key_for = None;
                        }
                        Err(error) => this.connect.error = Some(format!("The key wasn't saved: {error}").into()),
                    }
                    cx.notify();
                });
            },
            cx,
        );
        cx.notify();
    }

    /// A key saved offline, checked now that the internet is back: kept when
    /// it works, taken out with the provider's answer shown when the
    /// provider refused it (401, 403), else (still offline, busy, down)
    /// kept and checked again in a minute.
    fn check_saved(&mut self, id: Arc<str>, key: String, cx: &mut Context<Self>) {
        let base_url = providers::provider(&id, cx).map(|info| info.base_url).unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let (check_id, check_key) = (id.clone(), key.clone());
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::ai::provider_roster::flows::check(&check_id, &base_url, &check_key)
                        .map_err(|error| (format!("{error:#}"), dove_llm::auth::key_refused(&error)))
                })
                .await;
            let again = matches!(result, Err((_, false)));
            let _ = this.update(cx, |this, cx| {
                if again {
                    return;
                }
                this.connect.unchecked.retain(|(known, _)| *known != id);
                if let Err((error, _)) = result {
                    this.connect.selected = Some(id.clone());
                    this.connect.error = Some(format!("The key saved while offline didn't work: {error}").into());
                    this.remove_key(id.clone(), cx);
                } else {
                    providers::refresh_catalog(cx);
                }
                providers::changed(cx);
                cx.notify();
            });
            if again {
                cx.background_executor().timer(std::time::Duration::from_secs(60)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.connect.unchecked.iter().any(|(known, saved)| *known == id && *saved == key) {
                        this.check_saved(id, key, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Remove: the key goes from the keychain (the provider's other
    /// credentials stay), the provider from the pickers.
    fn remove_key(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        let Some(info) = providers::provider(&id, cx) else { return };
        providers::disconnect(&id, cx);
        if let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) {
            let credential = info.credential();
            providers::run(move || auth.remove_api_key(&credential), |_, _| {}, cx);
        }
        self.connect.key_for = None;
        self.connect.saved_key = None;
        cx.notify();
    }

    /// "2 connected: Anthropic, Ollama".
    pub(super) fn connected_line(cx: &App) -> Option<String> {
        let connected = providers::connected(cx);
        (!connected.is_empty()).then(|| {
            let names: Vec<String> = connected.iter().map(|(_, name, ..)| name.to_string()).collect();
            format!("{} connected: {}", connected.len(), names.join(", "))
        })
    }

    pub(super) fn render_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let list = providers::providers(cx);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let env = (!self.connect.env_dismissed).then(|| providers::env_found(cx).into_iter().next()).flatten();
        let search_focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let offline = self.connect.online == Some(false);
        let filters = [
            (Filter::Popular, "Popular"),
            (Filter::Subscriptions, "Subscriptions"),
            (Filter::Local, "On this computer"),
            (Filter::All, "All"),
        ];
        let segmented = filters.iter().fold(
            div().flex().flex_none().items_center().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle),
            |row, (filter, label)| {
                let on = self.connect.filter == *filter;
                let filter = *filter;
                row.child(
                    div()
                        .id(SharedString::from(format!("connect-filter-{label}")))
                        .py(px(3.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(on, |this| this.bg(t.surface_active))
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(if on { t.text } else { t.text_secondary })
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.connect.filter = filter;
                            cx.notify();
                        }))
                        .child(*label),
                )
            },
        );
        let searching = !query.is_empty() || matches!(self.connect.filter, Filter::All | Filter::Subscriptions);
        let found: Vec<&Provider> = list.iter().filter(|info| matches_connect_filter(info, self.connect.filter, &query)).collect();
        let search = ui::field_frame(search_focused, false, &t)
            .flex_1()
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
            .when(!query.is_empty(), |this| {
                this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(match found.len() {
                    1 => "1 result".to_string(),
                    n => format!("{n} results"),
                }))
            });
        let mut column = div().flex().flex_col().w(px(758.));
        if let Some((id, var)) = env {
            let name = list
                .iter()
                .find(|info| *info.id() == id || info.credential() == id)
                .map_or_else(|| id.to_string(), |info| tile_name(&info.entry.name, info.id()));
            let use_id = id.clone();
            column = column.child(
                ui::tinted(t.blue, 9.)
                    .items_center()
                    .gap(px(10.))
                    .pt(px(9.))
                    .pb(px(9.))
                    .pl(px(14.))
                    .pr(px(10.))
                    .child(Icon::new(IconName::Key).size(px(15.)).text_color(t.blue))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(format!("Found {var} on this computer.")))
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child(format!("Use it for {name}?")))
                    .child(div().flex_1())
                    .child(ui::outline_btn("connect-env-no", "Not now", None, &t).on_click(cx.listener(|this, _, _, cx| {
                        this.connect.env_dismissed = true;
                        cx.notify();
                    })))
                    .child(ui::blue_btn("connect-env-use", "Use it", None, &t).on_click(cx.listener(move |this, _, window, cx| {
                        providers::connect(&use_id, cx);
                        providers::changed(cx);
                        this.select(use_id.clone(), window, cx);
                    }))),
            );
            column = column.child(div().h(px(14.)));
        }
        if offline {
            column = column
                .child(
                    ui::tinted(t.yellow, 9.)
                        .items_center()
                        .gap(px(9.))
                        .py(px(9.))
                        .px(px(12.))
                        .child(Icon::new(IconName::WifiOff).size(px(15.)).text_color(t.yellow))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("You're offline"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(17.))
                                        .text_color(t.text_secondary)
                                        .child("Cloud keys can't be checked right now. Dove saves them and checks when you're back."),
                                ),
                        ),
                )
                .child(div().h(px(14.)));
        }
        column = column.child(div().flex().items_center().gap(px(10.)).child(search).child(segmented)).child(div().h(px(12.)));
        column = if searching {
            column.child(self.render_list(&found, &t, cx))
        } else {
            column.child(self.render_tiles(&list, offline, &t, cx))
        };
        if let Some(selected) = self.connect.selected.clone() {
            column = column.child(div().h(px(14.))).child(self.render_detail(&selected, &list, offline, window, cx));
        }
        if offline && let Local::Running(count) = self.connect.ollama {
            column = column.child(div().h(px(12.))).child(
                div().text_size(px(12.)).text_color(t.text_muted).child(format!("Ollama keeps working offline: {count} models ready.")),
            );
        }
        column.into_any_element()
    }

    /// Show (`show`) or hide a saved key in full, read from where keys are
    /// kept.
    fn show_saved_key(&mut self, id: Arc<str>, credential: Arc<str>, show: bool, cx: &mut Context<Self>) {
        if !show {
            self.connect.saved_key = None;
            cx.notify();
            return;
        }
        let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) else { return };
        cx.spawn(async move |this, cx| {
            let key = cx.background_executor().spawn(async move { auth.api_key(&credential) }).await;
            let _ = this.update(cx, |this, cx| {
                match key {
                    Ok(Some(key)) => this.connect.saved_key = Some((id, key)),
                    Ok(None) => {}
                    Err(err) => this.connect.error = Some(format!("Couldn't read the saved key: {err}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Check Ollama and LM Studio again now.
    fn probe_now(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (local, online) = cx.background_executor().spawn(async { (probe_local(), online()) }).await;
            let _ = this.update(cx, |this, cx| this.probed(local, online, cx));
        })
        .detach();
    }

    /// What a tile says under what it offers, and in which ink.
    fn tile_status(&self, info: Option<&Provider>, id: &str, connected: bool, t: &Tokens) -> Option<(&'static str, Hsla)> {
        if self.connect.unchecked.iter().any(|(known, _)| &**known == id) {
            return Some(("Saved · not checked", t.text_secondary));
        }
        if connected {
            return None;
        }
        if is_local(id) {
            return match self.local_state(id) {
                Local::NotRunning => Some(("Not running", t.text_muted)),
                Local::NotInstalled => Some(("Not installed", t.yellow)),
                _ => None,
            };
        }
        if info.is_some_and(Provider::is_subscription_only) {
            return Some(("Sign in", t.text_secondary));
        }
        if info.is_some_and(|info| info.env_var.is_some()) {
            return Some(("Key found", t.blue));
        }
        if PLANS.iter().any(|(key, ..)| *key == id) || info.is_some_and(Provider::has_subscription) {
            return Some(("Plan or API key", t.text_secondary));
        }
        Some(("Add key", t.text_secondary))
    }

    fn render_tiles(&self, list: &[Provider], offline: bool, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let shown: Vec<&(&str, &str, &str)> =
            POPULAR.iter().filter(|(id, ..)| self.connect.filter != Filter::Local || is_local(id)).collect();
        let live = live(cx);
        let mut grid = div().flex().flex_col().gap(px(10.));
        for chunk in shown.chunks(4) {
            let mut row = div().flex().gap(px(10.));
            for (id, name, offers) in chunk.iter().copied().copied() {
                let info = list.iter().find(|info| &**info.id() == id);
                let connected = live.iter().any(|known| &**known == id);
                let on = self.connect.selected.as_deref() == Some(id);
                let status = self.tile_status(info, id, connected, t);
                let dim = offline && !is_local(id) && !connected;
                let select: Arc<str> = Arc::from(id);
                row = row.child(
                    div()
                        .id(SharedString::from(format!("connect-tile-{id}")))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .w(px(182.))
                        .h(px(84.))
                        .pt(px(11.))
                        .pb(px(10.))
                        .px(px(12.))
                        .rounded(px(10.))
                        .cursor_pointer()
                        .map(|this| {
                            if on {
                                this.bg(with_alpha(t.blue, 0x14)).border(px(1.5)).border_color(t.blue)
                            } else {
                                this.bg(t.raised_bg)
                                    .border_1()
                                    .border_color(t.border_subtle)
                                    .hover(|this| this.border_color(t.border_strong))
                            }
                        })
                        .when(dim, |this| this.opacity(0.45))
                        .on_click(cx.listener(move |this, _, window, cx| this.select(select.clone(), window, cx)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(providers::tile(id, 26., t))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(13.))
                                        .line_height(px(16.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(name),
                                )
                                .when(connected, |this| this.child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))),
                        )
                        .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(offers))
                        .when_some(status, |this, (text, color)| {
                            this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(color).child(text))
                        }),
                );
            }
            grid = grid.child(row);
        }
        grid
    }

    fn render_list(&self, found: &[&Provider], t: &Tokens, cx: &mut Context<Self>) -> Div {
        let live = live(cx);
        let rows = found.iter().take(60).enumerate().map(|(ix, info)| {
            let id = info.id().clone();
            let connected = live.contains(&id);
            let offers = POPULAR.iter().find(|(known, ..)| **known == *id).map(|(_, _, offers)| offers.to_string()).unwrap_or_else(|| {
                match info.models {
                    _ if info.local => "On this computer · free".to_string(),
                    _ if info.is_subscription_only() => "Sign in with your account".to_string(),
                    _ if info.has_subscription() => "Plan sign-in or API key".to_string(),
                    0 => "Models through an API key".to_string(),
                    1 => "1 model".to_string(),
                    n => format!("{n} models"),
                }
            });
            let select = id.clone();
            div()
                .id(("connect-row", ix))
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(10.))
                .px(px(12.))
                .when(ix > 0, |this| this.border_t_1().border_color(t.border_subtle))
                .when(self.connect.selected.as_ref() == Some(&id), |this| this.bg(t.surface_subtle))
                .child(providers::tile(&id, 26., t))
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
                                .child(tile_name(&info.entry.name, &id)),
                        )
                        .child(div().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(offers)),
                )
                .child(if connected {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Connected"))
                        .into_any_element()
                } else {
                    ui::outline_btn(("connect-add", ix), list_action_label(info), None, t)
                        .on_click(cx.listener(move |this, _, window, cx| this.select(select.clone(), window, cx)))
                        .into_any_element()
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .id("connect-list")
                    .flex()
                    .flex_col()
                    .max_h(px(318.))
                    .overflow_y_scroll()
                    .rounded(px(10.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(10.))
                    .px(px(12.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.border_strong)
                    .child(Icon::new(IconName::Braces).size(px(12.)).text_color(t.text_secondary))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child("Can't find yours?"))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.text_muted)
                                    .child("Add any OpenAI-compatible server with a link and a key"),
                            ),
                    )
                    .child(
                        ui::outline_btn("connect-by-hand", "Add by hand", None, t)
                            .on_click(|_, window, cx| dialog::open_in_first_run(Dialog::Compatible, window, cx)),
                    ),
            )
    }

    fn render_detail(&self, id: &Arc<str>, list: &[Provider], offline: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let info = list.iter().find(|info| info.id() == id || info.credential() == *id);
        let name = POPULAR
            .iter()
            .find(|(known, ..)| *known == &**id)
            .map_or_else(|| info.map_or_else(|| id.to_string(), |info| tile_name(&info.entry.name, id)), |(_, name, _)| name.to_string());
        let connected = has_models(id, cx);
        let key_url = info.and_then(|info| info.key_help()?.url.clone()).or_else(|| info.and_then(Provider::site));
        let pill = |text: &'static str, hue: Hsla| {
            div()
                .px(px(7.))
                .py(px(1.))
                .rounded(px(5.))
                .bg(with_alpha(hue, 0x24))
                .text_size(px(11.))
                .line_height(px(13.))
                .text_color(hue)
                .child(text)
        };
        let local = is_local(id).then(|| self.local_state(id));
        let header = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(providers::tile(id, 24., &t))
            .child(div().text_size(px(13.5)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name.clone()))
            .map(|this| match local {
                Some(Local::NotInstalled) => this.child(pill("Not installed", t.yellow)),
                Some(Local::NotRunning) => this.child(pill("Not running", t.text_muted)),
                _ if connected => this.child(pill("Connected", t.green)),
                _ => this,
            })
            .child(div().flex_1())
            .when_some(key_url.clone().filter(|_| local.is_none()), |this, url| {
                let host = providers::host_of(&url);
                this.child(
                    div()
                        .id("connect-get-key")
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .cursor_pointer()
                        .hover(|this| this.opacity(0.8))
                        .on_click(move |_, _, cx| cx.open_url(&url))
                        .child(Icon::new(IconName::ExternalLink).size(px(13.)).text_color(t.text_muted))
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("Get a key at {host}"))),
                )
            });
        let line = |icon: IconName, color: Hsla, text: String, ink: Hsla| {
            div()
                .flex()
                .items_start()
                .gap(px(7.))
                .child(div().pt(px(1.5)).child(crate::kit::icon_or_spinner(icon, 12., color)))
                .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(ink).child(text))
        };
        let safe = line(
            IconName::Lock,
            t.text_muted,
            format!("Saved in {}. Never written into your project, and only ever sent to {name}.", dove_os::secrets::keychain_label()),
            t.text_muted,
        );
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(14.))
            .pb(px(14.))
            .px(px(16.))
            .rounded(px(10.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_subtle)
            .child(header);
        let models_line = |count: usize| {
            let names: Vec<String> = models::picker_models(cx)
                .into_iter()
                .filter(|(choice, _)| *choice.provider == **id)
                .map(|(choice, _)| choice.name.to_string())
                .collect();
            let count = count.max(names.len());
            match names.as_slice() {
                [] => "Works.".to_string(),
                [a] => format!("Works. 1 model: {a}."),
                [a, b] => format!("Works. {count} models: {a} and {b}."),
                [a, b, c] if count == 3 => format!("Works. 3 models: {a}, {b} and {c}."),
                [a, b, c, ..] => format!("Works. {count} models: {a}, {b}, {c} and {} more.", count - 3),
            }
        };
        if let Some(state) = local {
            let (get_url, get_label, about) = match &**id {
                "ollama" => (
                    "https://ollama.com/download",
                    "Get Ollama",
                    "Runs open models like qwen3-coder on this computer. Free and private: nothing leaves your machine. Needs about 20 GB of disk for a good coding model.",
                ),
                _ => (
                    "https://lmstudio.ai",
                    "Get LM Studio",
                    "Runs open models on this computer, with a window to find and download them. Free and private: nothing leaves your machine.",
                ),
            };
            panel = match state {
                Local::Running(count) => panel.child(line(
                    IconName::CircleCheck,
                    t.green,
                    format!("Works. {count} models on this computer, free."),
                    t.text_secondary,
                )),
                Local::Unknown => panel.child(line(
                    IconName::LoaderCircle,
                    t.text_muted,
                    format!("Looking for {name} on this computer…"),
                    t.text_secondary,
                )),
                Local::NotRunning | Local::NotInstalled => panel
                    .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(
                        if state == Local::NotRunning {
                            format!("{name} is installed but not running. Start it and Dove finds its models.")
                        } else {
                            about.to_string()
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .when(state == Local::NotInstalled, |this| {
                                this.child(
                                    ui::light_btn("connect-get-local", get_label, Some(IconName::ExternalLink), &t)
                                        .on_click(move |_, _, cx| cx.open_url(get_url)),
                                )
                            })
                            .child(
                                ui::outline_btn("connect-local-again", "Check again", Some(IconName::RefreshCw), &t)
                                    .on_click(cx.listener(|this, _, _, cx| this.probe_now(cx))),
                            )
                            .child(div().flex_1())
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Dove finds it as soon as it's running")),
                    ),
            };
            return panel.into_any_element();
        }
        if connected && self.connect.key_for.as_ref() != Some(id) {
            let shown = self.connect.saved_key.as_ref().filter(|(known, _)| known == id).map(|(_, key)| key.clone());
            let hint = shown.clone().unwrap_or_else(|| {
                info.map_or_else(String::new, |info| match (&info.key_hint, &info.env_var, info.login) {
                    (_, _, true) => "Signed in".to_string(),
                    (Some(hint), ..) => hint.clone(),
                    (None, Some(var), _) => format!("from {var}"),
                    _ => "Connected".to_string(),
                })
            });
            // A saved key can be shown in full; a sign-in or a variable can't.
            let credential = info.filter(|info| info.key_hint.is_some() && !info.login).map(Provider::credential);
            let remove = id.clone();
            let count = info.map_or(0, |info| info.models);
            let reveal_for = id.clone();
            return panel
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            ui::field_frame(false, false, &t)
                                .flex_1()
                                .child(Icon::new(IconName::Key).size(px(15.)).text_color(t.text_muted))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(12.5))
                                        .text_color(t.text)
                                        .child(hint),
                                )
                                .when_some(credential, |this, credential| {
                                    let showing = shown.is_some();
                                    this.child(
                                        div()
                                            .id("connect-show-saved")
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(t.blue)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.show_saved_key(reveal_for.clone(), credential.clone(), !showing, cx)
                                            }))
                                            .child(if showing { "Hide" } else { "Show" }),
                                    )
                                }),
                        )
                        .child(
                            ui::outline_btn("connect-remove", "Remove", None, &t)
                                .on_click(cx.listener(move |this, _, _, cx| this.remove_key(remove.clone(), cx))),
                        ),
                )
                .child(line(IconName::CircleCheck, t.green, models_line(count), t.text_secondary))
                .child(safe)
                .into_any_element();
        }
        if info.is_none_or(|info| info.key_help().is_none()) {
            let open = id.clone();
            let (blurb, cta) = if info.is_some_and(Provider::has_subscription) {
                (format!("{name} connects by signing in with your account in the browser."), "Sign in…")
            } else {
                (format!("{name} uses a guided setup to connect your account."), "Set up…")
            };
            return panel
                .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(blurb))
                .child(
                    div().flex().child(
                        ui::blue_btn("connect-sign-in", cta, None, &t)
                            .on_click(move |_, window, cx| dialog::open_in_first_run(Dialog::connect(open.clone()), window, cx)),
                    ),
                )
                .into_any_element();
        }
        if info.is_some_and(Provider::has_subscription) {
            let open = id.clone();
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        ui::blue_btn("connect-sign-in", "Sign in…", None, &t)
                            .on_click(move |_, window, cx| dialog::open_in_first_run(Dialog::connect(open.clone()), window, cx)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(format!("Sign in with your {name} plan, or paste an API key below.")),
                    ),
            );
        }
        let focused = self.key.read(cx).focus_handle(cx).is_focused(window);
        let check = self.connect.check.clone();
        let refused = matches!(check, Check::Invalid(_));
        let ready = matches!(check, Check::Valid(_)) || (offline && !self.key.read(cx).value().trim().is_empty());
        let button = if check == Check::Checking {
            ui::outline_btn("connect-cancel", "Cancel", None, &t)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.key.update(cx, |field, cx| field.set_value("", window, cx));
                    this.connect.check = Check::Empty;
                    this.connect.check_task = None;
                    cx.notify();
                }))
                .into_any_element()
        } else {
            ui::blue_btn("connect-key", if self.connect.busy { "Saving…" } else { "Connect" }, None, &t)
                .when(!ready, |this| this.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.connect_key(cx)))
                .into_any_element()
        };
        let reveal = self.connect.reveal;
        // A hidden key shows its start and end ("sk-proj-•••…7HcB") so the
        // one pasted can be told apart; clicks and keys go through to the
        // field under it, and Show puts the field itself on top.
        let value = self.key.read(cx).value().trim().to_string();
        let masked = (!reveal && !value.is_empty()).then(|| shown_key(&value));
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    ui::field_frame(focused, refused, &t)
                        .flex_1()
                        .child(Icon::new(IconName::Key).size(px(15.)).text_color(t.text_muted))
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .font_family(t.mono_font.clone())
                                .child(
                                    div()
                                        .when(masked.is_some(), |this| this.opacity(0.))
                                        .child(Input::new(&self.key).appearance(false).px_0().py_0().text_size(px(12.5))),
                                )
                                .when_some(masked, |this, masked| {
                                    this.child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .truncate()
                                            .text_size(px(12.5))
                                            .text_color(t.text)
                                            .child(masked),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id("connect-show")
                                .cursor_pointer()
                                .text_size(px(12.))
                                .text_color(t.blue)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.connect.reveal = !reveal;
                                    this.key.update(cx, |field, cx| field.set_masked(reveal, window, cx));
                                    cx.notify();
                                }))
                                .child(if reveal { "Hide" } else { "Show" }),
                        ),
                )
                .child(button),
        );
        panel = match check {
            Check::Checking => panel.child(line(IconName::LoaderCircle, t.blue, format!("Checking with {name}…"), t.text_secondary)).child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(14.))
                    .text_color(t.text_muted)
                    .child("One tiny request to list models. It costs nothing."),
            ),
            Check::Invalid(error) => {
                let error = refusal(&error);
                panel
                    .child(line(
                        IconName::TriangleAlert,
                        t.red,
                        format!(
                            "{name} says this key isn't valid ({error}). It may have been deleted, or a character got cut off when copying."
                        ),
                        t.text,
                    ))
                    .when_some(key_url, |this, url| {
                        let shown = url.split("://").nth(1).unwrap_or(&url).trim_end_matches('/').to_string();
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().text_size(px(12.)).text_color(t.text_muted).child("Copy it again from"))
                                .child(
                                    div()
                                        .id("connect-copy-again")
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| cx.open_url(&url))
                                        .child(Icon::new(IconName::ExternalLink).size(px(13.)).text_color(t.blue))
                                        .child(div().text_size(px(12.)).text_color(t.blue).child(shown)),
                                ),
                        )
                    })
            }
            Check::Valid(count) => {
                panel.child(line(IconName::CircleCheck, t.green, models_line(count.unwrap_or(0)), t.text_secondary)).child(safe)
            }
            Check::Empty if offline => panel.child(line(
                IconName::WifiOff,
                t.yellow,
                "Offline: Connect saves the key, and Dove checks it when you're back.".to_string(),
                t.text_secondary,
            )),
            Check::Empty => {
                let plan =
                    PLANS.iter().find(|(key, ..)| *key == &**id).filter(|(_, login, _)| list.iter().any(|info| &**info.id() == *login));
                panel.child(safe).when_some(plan, |this, &(_, login, plan)| {
                    let login: Arc<str> = login.into();
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("Have {plan}?")))
                            .child(
                                div()
                                    .id("connect-sign-in-plan")
                                    .cursor_pointer()
                                    .hover(|this| this.opacity(0.8))
                                    .text_size(px(12.))
                                    .text_color(t.blue)
                                    .on_click(move |_, window, cx| dialog::open_in_first_run(Dialog::connect(login.clone()), window, cx))
                                    .child("Sign in with it instead"),
                            ),
                    )
                })
            }
        };
        if let Some(error) = &self.connect.error {
            panel = panel.child(line(IconName::TriangleAlert, t.red, error.to_string(), t.text));
        }
        panel.into_any_element()
    }
}

/// Whether `info` passes First Run's Connect filter and search query.
fn matches_connect_filter(info: &Provider, filter: Filter, query: &str) -> bool {
    if query.is_empty() && filter == Filter::Subscriptions && !info.has_subscription() {
        return false;
    }
    let extra = if info.has_subscription() {
        "subscription plan oauth sign in"
    } else if info.signs_in() {
        "sign in"
    } else {
        ""
    };
    let haystack = format!("{} {} {extra}", info.entry.name, info.id()).to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
}

/// Action button label for a row in the Connect list.
fn list_action_label(info: &Provider) -> &'static str {
    if info.local {
        "Set up"
    } else if info.has_subscription() {
        "Sign in"
    } else if info.key_help().is_none() {
        "Set up"
    } else {
        "Add key"
    }
}

/// A provider's name on its tile: "Anthropic API" reads "Anthropic".
fn tile_name(name: &str, id: &str) -> String {
    POPULAR
        .iter()
        .find(|(known, ..)| *known == id)
        .map_or_else(|| name.trim_end_matches(" API").to_string(), |(_, name, _)| name.to_string())
}

/// Why a provider refused a key, as the bad-key line says it: the HTTP
/// status when the error has one ("401"), else the error itself.
fn refusal(error: &str) -> String {
    let status = error.match_indices('(').find_map(|(at, _)| {
        let code = error.get(at + 1..at + 4)?;
        (code.bytes().all(|byte| byte.is_ascii_digit()) && error[at + 4..].starts_with(')')).then(|| code.to_owned())
    });
    status.unwrap_or_else(|| error.trim_end_matches('.').to_owned())
}

/// A key as the hidden field shows it: its `prefix-` segments (within the
/// first 12 characters, and leaving at least one hidden), a dot for each
/// character between, up to 22, and its last 4. Keys of 8 characters or
/// fewer are only dots.
fn shown_key(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len());
    }
    let tail = chars.len() - 4;
    let head = chars.iter().take(12.min(tail - 1)).rposition(|c| *c == '-').map_or(0, |ix| ix + 1);
    let mut shown: String = chars[..head].iter().collect();
    shown.push_str(&"•".repeat((tail - head).min(22)));
    shown.extend(&chars[tail..]);
    shown
}

/// Whether the AI runtime has any model: the footer's count and Continue.
pub(super) fn any_connected(cx: &App) -> bool {
    !providers::connected(cx).is_empty()
}

/// The providers that have models now: a key, a login or a running server.
fn live(cx: &App) -> Vec<Arc<str>> {
    providers::connected(cx).into_iter().map(|(id, ..)| id).collect()
}

/// Whether `id` has models now ([`models::is_connected`] only says it wasn't
/// disconnected).
fn has_models(id: &str, cx: &App) -> bool {
    live(cx).iter().any(|known| &**known == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn model_lists_count_their_models() {
        assert_eq!(count_models(r#"{"models":[{"name":"qwen3-coder:30b"},{"name":"llama3"}]}"#), Some(2));
        assert_eq!(count_models(r#"{"object":"list","data":[{"id":"a"}]}"#), Some(1));
        assert_eq!(count_models("<html>"), None);
        assert_eq!(tile_name("Anthropic API", "anthropic-api"), "Anthropic");
        assert_eq!(tile_name("Groq API", "groq"), "Groq");
    }

    #[test]
    fn a_refused_key_says_the_status() {
        assert_eq!(refusal("the Anthropic key was refused (401): authentication_error: invalid x-api-key"), "401");
        assert_eq!(refusal("connection reset (os error 10054)."), "connection reset (os error 10054)");
    }

    #[test]
    fn a_hidden_key_shows_its_start_and_end() {
        let long = format!("sk-proj-{}7HcB", "x".repeat(150));
        assert_eq!(shown_key(&long), format!("sk-proj-{}7HcB", "•".repeat(22)));
        assert_eq!(shown_key(" AIzaSyD0123456789xyzw "), format!("{}xyzw", "•".repeat(17)));
        // Typing it: the prefix never runs into the last 4.
        assert_eq!(shown_key("sk-proj-abc"), "sk-••••-abc");
        assert_eq!(shown_key("abcd-efgh"), "•••••efgh");
        assert_eq!(shown_key("short"), "•••••");
    }

    #[test]
    fn first_run_key_save_refreshes_catalog_only_when_online() {
        assert!(providers::should_refresh_after_key_save(true, true));
        assert!(!providers::should_refresh_after_key_save(true, false));
        assert!(!providers::should_refresh_after_key_save(false, true));
    }

    #[test]
    fn list_action_labels_and_subscriptions_filter_match_catalog() {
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
        assert_eq!(list_action_label(&make("openai-codex")), "Sign in");
        assert_eq!(list_action_label(&make("anthropic")), "Sign in");
        assert_eq!(list_action_label(&make("mistral")), "Sign in");
        assert_eq!(list_action_label(&make("anthropic-api")), "Add key");
        assert_eq!(list_action_label(&make("openrouter")), "Add key");
        assert_eq!(list_action_label(&make("snowflake")), "Set up");
        assert_eq!(list_action_label(&make("cloudflare-workers-ai")), "Set up");
        assert_eq!(list_action_label(&make("cloudflare-ai-gateway")), "Set up");
        assert_eq!(list_action_label(&make("kilo")), "Set up");
        assert_eq!(list_action_label(&make("xiaomi")), "Set up");
        assert_eq!(list_action_label(&make("ollama")), "Set up");

        for id in ["openai-codex", "anthropic", "github-copilot", "cursor", "mistral"] {
            assert!(matches_connect_filter(&make(id), Filter::Subscriptions, ""), "{id} should appear in Subscriptions");
        }
        for id in ["openrouter", "cloudflare-workers-ai", "cloudflare-ai-gateway", "kilo", "snowflake", "xiaomi", "ollama", "anthropic-api"]
        {
            assert!(!matches_connect_filter(&make(id), Filter::Subscriptions, ""), "{id} should not appear in Subscriptions");
        }
    }
}
