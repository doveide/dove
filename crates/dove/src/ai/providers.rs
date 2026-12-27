//! Settings › AI and models › Your providers (frame "Dove IDE · Settings ·
//! AI and models", and 122167's "… on a provider" and 114753's "Adding an
//! API key"): the connected providers, each with how it is connected, its
//! models and this month's spend, Manage (its models) and ⋯ (choose which
//! models show, refresh the model list, change the API key, a budget of its
//! own, open its site, hide it from pickers, sign out or remove its key);
//! keys found in the environment with Connect; and Add a provider
//! ([`super::dialog`]).
//!
//! What every provider can be connected by (the catalog's sign-in roster),
//! which credential it has and where its keys come from is read off the UI
//! thread into [`Providers`]; which ones are connected and their models are
//! the models pickers know ([`tasks::model_choices`]).

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context as _;
use dove_agents::native;
use dove_llm::{AuthStore, Catalog, auth::CredentialType, catalog::spec};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::{
    budget, dialog, ids, models,
    provider_roster::{
        flows,
        roster::{Entry, KeyHelp, Method},
    },
    ui,
};
use crate::{
    agents::AgentStore,
    settings::store::{self, RowCx, Scope},
    tasks,
    theme::{Tokens, tokens, with_alpha},
};

/// A key is checked this long after the last keystroke.
pub const CHECK_DELAY: Duration = Duration::from_millis(500);

/// What the providers' rows and the dialog know of one provider.
#[derive(Clone, Debug)]
pub struct Provider {
    pub entry: Entry,
    /// Models the catalog lists for it.
    pub models: usize,
    pub base_url: String,
    /// The stored key, masked ("sk-••••9c1d").
    pub key_hint: Option<String>,
    /// A login (not a key) is stored.
    pub login: bool,
    /// The environment variable its key comes from.
    pub env_var: Option<String>,
    /// It runs on this computer (Ollama, LM Studio, llama.cpp).
    pub local: bool,
}

impl Provider {
    pub fn id(&self) -> &Arc<str> {
        &self.entry.id
    }

    pub fn credential(&self) -> Arc<str> {
        self.entry.credential().clone()
    }

    pub fn key_help(&self) -> Option<&KeyHelp> {
        self.entry.methods.iter().find_map(|method| match method {
            Method::Key(help) => Some(help),
            _ => None,
        })
    }

    /// Whether this provider supports browser, device, or custom account sign-in.
    pub fn signs_in(&self) -> bool {
        self.entry.methods.iter().any(Method::signs_in)
    }

    /// Whether this provider supports connecting through a subscription/plan
    /// sign-in (excludes local servers, pay-per-use gateways, big clouds,
    /// API-key-minting OAuth flows like OpenRouter, and API-key-only custom
    /// hooks like Xiaomi).
    pub fn has_subscription(&self) -> bool {
        if self.local || ui::is_gateway(&self.entry.id) || ui::is_big_cloud(&self.entry.id) {
            return false;
        }
        if self.entry.login_subscription {
            return true;
        }
        self.signs_in() && !self.entry.key_only_hook && !self.entry.result_api_key
    }

    /// Whether this provider connects exclusively by account/plan sign-in
    /// rather than an API key.
    pub fn is_subscription_only(&self) -> bool {
        self.has_subscription() && self.key_help().is_none()
    }

    /// The page its keys come from, else its API's site.
    pub fn site(&self) -> Option<String> {
        let url =
            self.key_help().and_then(|help| help.url.clone()).or_else(|| (!self.base_url.is_empty()).then(|| self.base_url.clone()))?;
        url.starts_with("http").then_some(url)
    }
}

/// The site's host without `www.` and `api.`: "openrouter.ai".
pub fn host_of(url: &str) -> String {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', ':']).next().unwrap_or(url);
    host.trim_start_matches("www.").trim_start_matches("api.").trim_start_matches("console.").to_string()
}

/// The providers as last read, and the store and catalog to change them.
#[derive(Default)]
pub struct Providers {
    pub list: Vec<Provider>,
    pub auth: Option<Arc<AuthStore>>,
    pub catalog: Option<Arc<Catalog>>,
    pub agent_dir: Option<PathBuf>,
    read: bool,
    /// Catalog refreshes under way (see [`refresh_catalog`]).
    refreshing: usize,
    _loading: Option<Task<()>>,
}

impl Global for Providers {}

#[cfg(test)]
impl Providers {
    /// `list` as already read, so a test never reads the real one.
    pub fn of(list: Vec<Provider>) -> Self {
        Self { list, read: true, ..Default::default() }
    }
}

struct Loaded {
    list: Vec<Provider>,
    auth: Arc<AuthStore>,
    catalog: Arc<Catalog>,
    agent_dir: PathBuf,
}

/// Read every provider of the roster with its credential. Blocking (the
/// keyring): off the UI thread.
fn load() -> anyhow::Result<Loaded> {
    let catalog = native::catalog()?;
    let auth = native::auth()?;
    let agent_dir = native::agent_dir().context("no configuration directory")?;
    let stored = auth.stored()?;
    let specs = spec::providers();
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
    let models = catalog.all();
    let mut entries: Vec<Entry> = specs.login_roster().map(Entry::from_spec).collect();
    for model in models.iter() {
        if !entries.iter().any(|entry| *entry.id == *model.provider || **entry.credential() == *model.provider)
            && specs.get(&model.provider).is_none()
        {
            entries.push(Entry::extra(&model.provider));
        }
    }
    let list = entries
        .into_iter()
        .map(|entry| {
            let credential = entry.credential().to_string();
            let of_it = |provider: &str| provider == &*entry.id || provider == credential;
            Provider {
                models: models.iter().filter(|model| of_it(&model.provider)).count(),
                base_url: models.iter().find(|model| of_it(&model.provider)).map(|model| model.base_url.to_string()).unwrap_or_default(),
                key_hint: auth.key_hint(&credential).unwrap_or_default(),
                login: stored.iter().any(|(id, kind)| *id == credential && *kind == CredentialType::OAuth),
                env_var: entry.env.iter().find(|name| env(name).is_some()).cloned(),
                local: super::is_local_provider(&entry.id),
                entry,
            }
        })
        .collect();
    Ok(Loaded { list, auth, catalog, agent_dir })
}

/// The providers, read first when they weren't yet.
pub fn providers(cx: &mut App) -> Vec<Provider> {
    if !cx.try_global::<Providers>().is_some_and(|providers| providers.read) {
        cx.default_global::<Providers>().read = true;
        reload(cx);
    }
    cx.global::<Providers>().list.clone()
}

pub fn provider(id: &str, cx: &mut App) -> Option<Provider> {
    providers(cx).into_iter().find(|provider| &**provider.id() == id || &*provider.credential() == id)
}

/// Read the providers again.
pub fn reload(cx: &mut App) {
    let work = cx.background_executor().spawn(async { load().map_err(|error| format!("{error:#}")) });
    let task = cx.spawn(async move |cx| {
        let loaded = work.await;
        cx.update(|cx| {
            let providers = cx.default_global::<Providers>();
            providers._loading = None;
            match loaded {
                Ok(loaded) => {
                    providers.list = loaded.list;
                    providers.auth = Some(loaded.auth);
                    providers.catalog = Some(loaded.catalog);
                    providers.agent_dir = Some(loaded.agent_dir);
                }
                Err(error) => log::warn!("reading the providers: {error}"),
            }
            cx.refresh_windows();
        });
    });
    cx.default_global::<Providers>()._loading = Some(task);
}

/// A credential or the catalog changed: read the providers, the agents'
/// entry and the models again.
pub fn changed(cx: &mut App) {
    reload(cx);
    AgentStore::global(cx).update(cx, |store, cx| store.refresh_flock(cx));
    tasks::load_models(cx);
}

/// Rescan the model catalog off the UI thread (probing signed-in providers
/// such as ChatGPT/Codex, OpenAI, Anthropic, and Google for newly released
/// models) and reload the pickers once it finishes.
pub fn refresh_catalog(cx: &mut App) {
    let Some(catalog) = cx.try_global::<Providers>().and_then(|providers| providers.catalog.clone()) else { return };
    cx.global_mut::<Providers>().refreshing += 1;
    run(
        move || {
            catalog.rescan();
            Ok(())
        },
        |_, cx| cx.global_mut::<Providers>().refreshing -= 1,
        cx,
    );
}

/// Whether a [`refresh_catalog`] is under way: a provider without models may
/// still get some.
pub fn refreshing(cx: &App) -> bool {
    cx.try_global::<Providers>().is_some_and(|providers| providers.refreshing > 0)
}

/// Whether saving an API key should immediately trigger live catalog discovery.
pub(crate) fn should_refresh_after_key_save(saved: bool, online: bool) -> bool {
    saved && online
}

/// Store an API key off the UI thread, pass the save result to `done`, and
/// trigger [`refresh_catalog`] when the key saved while `online`.
pub fn save_api_key(
    auth: Arc<AuthStore>,
    credential: Arc<str>,
    key: String,
    online: bool,
    done: impl FnOnce(Result<(), String>, &mut App) + 'static,
    cx: &mut App,
) {
    run(
        move || auth.set_api_key(&credential, &key),
        move |result, cx| {
            let saved = result.is_ok();
            done(result, cx);
            if should_refresh_after_key_save(saved, online) {
                refresh_catalog(cx);
            }
        },
        cx,
    );
}

/// Run `work` off the UI thread, then [`changed`]; `done` gets its result.
pub fn run(
    work: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    done: impl FnOnce(Result<(), String>, &mut App) + 'static,
    cx: &mut App,
) {
    let work = cx.background_executor().spawn(async move { work().map_err(|error| format!("{error:#}")) });
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            done(result, cx);
            changed(cx);
        });
    })
    .detach();
}

fn list_of(id: &str) -> Vec<String> {
    store::get(id, None)
}

fn set_list(id: &str, list: Vec<String>, cx: &mut App) {
    store::set(id, &Scope::User, (!list.is_empty()).then(|| json!(list)), cx);
}

/// Show `provider`'s models in pickers again (it was disconnected, or its
/// key is only in the environment).
pub fn connect(provider: &str, cx: &mut App) {
    let mut disconnected = list_of(ids::DISCONNECTED);
    disconnected.retain(|id| id != provider);
    set_list(ids::DISCONNECTED, disconnected, cx);
    if tasks::env_only_providers(cx).iter().any(|id| &**id == provider) {
        let mut connected = list_of(ids::ENV_CONNECTED);
        if !connected.iter().any(|id| id == provider) {
            connected.push(provider.to_owned());
        }
        set_list(ids::ENV_CONNECTED, connected, cx);
    }
    cx.refresh_windows();
}

/// Hide `provider`'s models from the pickers; its key stays stored, and a
/// role set to one of them still runs on it ([`sign_out`] stops that).
pub fn disconnect(provider: &str, cx: &mut App) {
    let mut disconnected = list_of(ids::DISCONNECTED);
    if !disconnected.iter().any(|id| id == provider) {
        disconnected.push(provider.to_owned());
    }
    set_list(ids::DISCONNECTED, disconnected, cx);
    let mut connected = list_of(ids::ENV_CONNECTED);
    connected.retain(|id| id != provider);
    set_list(ids::ENV_CONNECTED, connected, cx);
    cx.refresh_windows();
}

/// Keep showing the providers of `in_use` (their key only in the
/// environment, a role or a recent pick on them): they ran before pickers
/// asked to Connect such a provider. One hidden from pickers stays hidden.
pub fn keep_env_in_use(in_use: &[Arc<str>], cx: &mut App) {
    if let Some(connected) = env_connected_with(list_of(ids::ENV_CONNECTED), &list_of(ids::DISCONNECTED), in_use) {
        set_list(ids::ENV_CONNECTED, connected, cx);
    }
}

/// `connected` with the providers of `in_use` not `hidden` added; `None`
/// when that adds none.
fn env_connected_with(mut connected: Vec<String>, hidden: &[String], in_use: &[Arc<str>]) -> Option<Vec<String>> {
    let before = connected.len();
    for provider in in_use {
        if !hidden.iter().any(|id| **id == **provider) && !connected.iter().any(|id| **id == **provider) {
            connected.push(provider.to_string());
        }
    }
    (connected.len() != before).then_some(connected)
}

/// Sign out of a provider, or remove its key: every credential stored for
/// `credential` goes, so no agent can use it any more (a key in the
/// environment still can).
pub fn sign_out(credential: Arc<str>, cx: &mut App) {
    let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) else { return };
    run(
        move || auth.logout(&credential),
        |result, _| {
            if let Err(error) = result {
                log::warn!("signing out: {error}");
            }
        },
        cx,
    );
}

/// A provider's own monthly budget, if it has one.
pub fn provider_budget(provider: &str) -> Option<f64> {
    let own: Map<String, Value> = store::get(ids::PROVIDER_BUDGETS, None);
    own.get(provider).and_then(Value::as_f64).filter(|budget| *budget > 0.)
}

pub fn set_provider_budget(provider: &str, budget: Option<f64>, cx: &mut App) {
    let mut own: Map<String, Value> = store::get(ids::PROVIDER_BUDGETS, None);
    match budget {
        Some(budget) => {
            own.insert(provider.to_owned(), json!(budget));
        }
        None => {
            own.remove(provider);
        }
    }
    store::set(ids::PROVIDER_BUDGETS, &Scope::User, (!own.is_empty()).then(|| Value::Object(own)), cx);
}

/// The connected providers in the order their models are listed: each with
/// how many models it has and how many pickers show.
pub fn connected(cx: &App) -> Vec<(Arc<str>, SharedString, usize, usize)> {
    let mut out: Vec<(Arc<str>, SharedString, usize, usize)> = Vec::new();
    for (choice, shown) in models::picker_models(cx) {
        match out.iter_mut().find(|(provider, ..)| *provider == choice.provider) {
            Some(entry) => {
                entry.2 += 1;
                entry.3 += usize::from(shown);
            }
            None => out.push((choice.provider.clone(), choice.group.clone(), 1, usize::from(shown))),
        }
    }
    out
}

/// Providers whose key is in the environment and not connected yet, with
/// the variable.
pub fn env_found(cx: &mut App) -> Vec<(Arc<str>, String)> {
    let disconnected = list_of(ids::DISCONNECTED);
    let list = providers(cx);
    tasks::env_only_providers(cx)
        .into_iter()
        .filter(|id| !models::is_connected(id, cx) && !disconnected.iter().any(|known| **known == **id))
        .filter_map(|id| {
            let var = list
                .iter()
                .find(|provider| *provider.id() == id || provider.credential() == id)
                .and_then(|provider| provider.env_var.clone())?;
            Some((id, var))
        })
        .collect()
}

/// "API key ••••7Qx2 · 9 models · $11.10 this month".
pub fn status_line(provider: Option<&Provider>, id: &str, count: usize, shown: usize, cx: &App) -> String {
    let local = provider.is_some_and(|provider| provider.local) || super::is_local_provider(id);
    let how = match provider {
        _ if local => "Running on this computer".to_string(),
        Some(provider) if provider.login => "Signed in".to_string(),
        Some(Provider { key_hint: Some(hint), .. }) => format!("API key {hint}"),
        Some(Provider { env_var: Some(var), .. }) => format!("{var} from your environment"),
        _ => "Connected".to_string(),
    };
    let models = match (count, shown) {
        (1, _) => "1 model".to_string(),
        (count, shown) if shown < count => format!("{count} models, {shown} shown"),
        (count, _) => format!("{count} models"),
    };
    let spend = if local {
        "free".to_string()
    } else if provider.is_some_and(|provider| provider.login && provider.has_subscription()) {
        "included in plan".to_string()
    } else {
        format!("${} this month", budget::money(budget::provider_spend(id, cx)))
    };
    format!("{how} · {models} · {spend}")
}

// ----- Drawing -----

/// A provider's logo on its tile.
pub fn tile(provider: &str, size: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(7.))
        .bg(t.surface_active)
        .border_1()
        .border_color(t.border_subtle)
        .child(ui::brand(provider, t))
}

/// A small grey word after a name: "gateway", "local".
pub fn name_tag(text: &'static str, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .rounded(px(4.))
        .bg(t.surface_active)
        .text_size(px(11.))
        .line_height(px(13.))
        .text_color(t.text_secondary)
        .child(text)
}

/// The open ⋯ menu: its provider.
#[derive(Default)]
struct Menu {
    open: Option<Arc<str>>,
}

impl Global for Menu {}

pub fn menu_open(cx: &App) -> bool {
    cx.try_global::<Menu>().is_some_and(|menu| menu.open.is_some())
}

pub fn close_menu(cx: &mut App) {
    cx.set_global(Menu::default());
    cx.refresh_windows();
}

/// "Your providers · 3" with Add a provider.
pub fn header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let count = connected(cx).len();
    ui::section_header(
        format!("Your providers · {count}"),
        ui::small_button("add-provider", Some(IconName::Plus), "Add a provider", &t)
            .on_click(|_, window, cx| dialog::open(dialog::Dialog::catalog(), window, cx)),
        &t,
    )
    .h(px(23.))
    .into_any_element()
}

/// The providers' card: a row per connected provider, then the keys found
/// in the environment.
pub fn card(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let list = providers(cx);
    let rows = connected(cx);
    let found = env_found(cx);
    let editing = cx.try_global::<KeyEdit>().map(|edit| edit.provider.clone());
    let mut cells: Vec<AnyElement> = Vec::new();
    for (id, group, count, shown) in rows {
        let provider = list.iter().find(|provider| *provider.id() == id || provider.credential() == id);
        if editing.as_deref() == Some(&*id) {
            cells.push(key_editor(provider, &id, window, cx));
            continue;
        }
        let name: SharedString = provider.map_or(group.clone(), |provider| provider.entry.name.clone().into());
        let tag = if ui::is_gateway(&id) {
            Some("gateway")
        } else if super::is_local_provider(&id) {
            Some("local")
        } else {
            None
        };
        let line = status_line(provider, &id, count, shown, cx);
        let manage_id = id.clone();
        let menu_id = id.clone();
        let menu_open = cx.try_global::<Menu>().is_some_and(|menu| menu.open.as_ref() == Some(&id));
        let menu = menu_open.then(|| provider_menu(provider.cloned(), &id, count, shown, &t));
        cells.push(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .w_full()
                .px(px(14.))
                .py(px(11.))
                .child(tile(&id, 28., &t))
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
                                .gap(px(7.))
                                .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child(name))
                                .children(tag.map(|tag| name_tag(tag, &t))),
                        )
                        .child(
                            div().flex().items_center().gap(px(6.)).child(div().flex_none().size(px(6.)).rounded_full().bg(t.green)).child(
                                div().min_w_0().truncate().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(line),
                            ),
                        ),
                )
                .child(ui::small_button(SharedString::from(format!("manage-{id}")), None, "Manage", &t).on_click(move |_, window, cx| {
                    dialog::open(dialog::Dialog::models(manage_id.clone()), window, cx);
                }))
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            div()
                                .id(SharedString::from(format!("more-{id}")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(22.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .when(menu_open, |this| this.bg(t.surface_active))
                                .hover(|this| this.bg(t.surface_hover))
                                .on_click(move |_, _, cx| {
                                    let open = (!menu_open).then(|| menu_id.clone());
                                    cx.set_global(Menu { open });
                                    cx.refresh_windows();
                                })
                                .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_secondary)),
                        )
                        .children(menu),
                )
                .into_any_element(),
        );
    }
    if !found.is_empty() {
        let n = found.len();
        let title = match n {
            1 => "1 more key found in your environment".to_string(),
            n => format!("{n} more keys found in your environment"),
        };
        let vars = found.iter().map(|(_, var)| var.as_str()).collect::<Vec<_>>().join(" · ");
        let button = match n {
            1 => "Connect",
            2 => "Connect both",
            _ => "Connect all",
        };
        let ids: Vec<Arc<str>> = found.iter().map(|(id, _)| id.clone()).collect();
        cells.push(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .w_full()
                .px(px(14.))
                .py(px(10.))
                .bg(with_alpha(t.blue, 0x0f))
                .child(Icon::new(IconName::Lightbulb).size(px(14.)).text_color(t.blue))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(title))
                        .child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(vars),
                        ),
                )
                .child(ui::small_button("connect-found", None, button, &t).on_click(move |_, _, cx| {
                    for id in &ids {
                        connect(id, cx);
                    }
                }))
                .into_any_element(),
        );
    }
    if cells.is_empty() {
        cells.push(
            div()
                .w_full()
                .px(px(14.))
                .py(px(14.))
                .text_size(px(12.5))
                .text_color(t.text_muted)
                .child("No provider is connected yet. Add one to use AI.")
                .into_any_element(),
        );
    }
    let last = cells.len().saturating_sub(1);
    div()
        .flex()
        .flex_col()
        .w_full()
        .children(
            cells
                .into_iter()
                .enumerate()
                .map(|(ix, cell)| div().w_full().when(ix < last, |this| this.border_b_1().border_color(t.border_subtle)).child(cell)),
        )
        .into_any_element()
}

/// "Dove works with 94 providers, …".
pub fn note(cx: &App) -> Option<String> {
    let count = spec::providers().login_roster().count();
    let _ = cx;
    Some(format!(
        "Dove works with {count} providers, plus any server that speaks the OpenAI API. Only the ones you connect show here and in model pickers."
    ))
}

fn menu_item(
    id: &'static str,
    icon: IconName,
    icon_size: f32,
    label: String,
    after: Option<String>,
    danger: bool,
    t: &Tokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(9.))
        .w_full()
        .h(px(26.))
        .px(px(9.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .child(div().flex_none().w(px(15.)).flex().justify_center().child(Icon::new(icon).size(px(icon_size)).text_color(if danger {
            t.red
        } else {
            t.text_secondary
        })))
        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(if danger { t.red } else { t.text }).child(label))
        .children(after.map(|after| div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(after)))
}

/// The ⋯ menu's entry that takes away what a role on a provider would
/// still use: "Sign out" of a login, "Remove key" (its hint beside it) for
/// a stored key; none on this computer or with nothing stored.
fn forget_item(login: bool, key_hint: Option<&str>, local: bool) -> Option<(&'static str, Option<String>)> {
    match (local, login, key_hint) {
        (true, ..) => None,
        (false, true, _) => Some(("Sign out", None)),
        (false, false, Some(hint)) => Some(("Remove key", Some(hint.to_owned()))),
        (false, false, None) => None,
    }
}

/// The ⋯ menu of a provider row.
fn provider_menu(provider: Option<Provider>, id: &Arc<str>, count: usize, shown: usize, t: &Tokens) -> AnyElement {
    let name = provider.as_ref().map_or_else(|| id.to_string(), |provider| provider.entry.name.clone());
    let local = super::is_local_provider(id);
    let keyed = provider.as_ref().is_some_and(|provider| provider.key_help().is_some() && !provider.login && !local);
    let site = provider.as_ref().and_then(Provider::site);
    let mut items: Vec<AnyElement> = Vec::new();
    let pick = id.clone();
    items.push(
        menu_item(
            "menu-choose",
            IconName::ListChecks,
            15.,
            "Choose which models show".into(),
            Some(format!("{shown} of {count}")),
            false,
            t,
        )
        .on_click(move |_, window, cx| {
            close_menu(cx);
            dialog::open(dialog::Dialog::models(pick.clone()), window, cx);
        })
        .into_any_element(),
    );
    items.push(
        menu_item("menu-refresh", IconName::RefreshCw, 15., "Refresh the model list".into(), None, false, t)
            .on_click(|_, _, cx| {
                close_menu(cx);
                let catalog = cx.try_global::<Providers>().and_then(|providers| providers.catalog.clone());
                run(
                    move || {
                        if let Some(catalog) = catalog {
                            catalog.rescan();
                        }
                        Ok(())
                    },
                    |_, _| {},
                    cx,
                );
            })
            .into_any_element(),
    );
    if keyed {
        let edit = id.clone();
        items.push(
            menu_item("menu-key", IconName::Pencil, 13., "Change the API key".into(), None, false, t)
                .on_click(move |_, window, cx| {
                    close_menu(cx);
                    start_key_edit(edit.clone(), window, cx);
                })
                .into_any_element(),
        );
    }
    if !local {
        let budget_of = id.clone();
        items.push(
            menu_item(
                "menu-budget",
                IconName::SlidersHorizontal,
                15.,
                format!("Budget for {name}"),
                Some(provider_budget(id).map_or_else(|| "none".to_string(), |budget| format!("${}", budget::money(budget)))),
                false,
                t,
            )
            .on_click(move |_, window, cx| {
                close_menu(cx);
                dialog::open(dialog::Dialog::budget(budget_of.clone()), window, cx);
            })
            .into_any_element(),
        );
    }
    if let Some(site) = site {
        items.push(
            menu_item("menu-site", IconName::ExternalLink, 13., format!("Open {}", host_of(&site)), None, false, t)
                .on_click(move |_, _, cx| {
                    close_menu(cx);
                    cx.open_url(&site);
                })
                .into_any_element(),
        );
    }
    items.push(div().w_full().py(px(4.)).px(px(6.)).child(div().w_full().h(px(1.)).bg(t.surface_active)).into_any_element());
    let gone = id.clone();
    items.push(
        menu_item(
            "menu-disconnect",
            IconName::EyeOff,
            15.,
            "Hide from pickers".into(),
            Some(if local { "stays installed".into() } else { "keeps the key".into() }),
            false,
            t,
        )
        .on_click(move |_, _, cx| {
            close_menu(cx);
            disconnect(&gone, cx);
        })
        .into_any_element(),
    );
    if let Some(provider) = provider
        && let Some((label, after)) = forget_item(provider.login, provider.key_hint.as_deref(), local)
    {
        let credential = provider.credential();
        items.push(
            menu_item("menu-sign-out", IconName::LogOut, 15., label.into(), after, true, t)
                .on_click(move |_, _, cx| {
                    close_menu(cx);
                    sign_out(credential.clone(), cx);
                })
                .into_any_element(),
        );
    }
    crate::kit::drop_down(
        div()
            .id("provider-menu")
            .w(px(280.))
            .flex()
            .flex_col()
            .gap(px(1.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
            .occlude()
            .on_mouse_down_out(|_, _, cx| close_menu(cx))
            .children(items),
    )
    .into_any_element()
}

// ----- Changing a key (114753 "Adding an API key") -----

/// What a typed key checked out as.
#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    Empty,
    Checking,
    /// Works; how many models it lists, when the provider says.
    Valid(Option<usize>),
    Invalid(SharedString),
}

/// A key field with its live check.
pub struct KeyField {
    pub field: Entity<InputState>,
    pub check: Check,
    /// The check running.
    pub task: Option<Task<()>>,
    _events: Option<Subscription>,
}

impl KeyField {
    /// `field` with nothing checked yet (its owner subscribes to it).
    pub fn new(field: Entity<InputState>) -> Self {
        Self { field, check: Check::Empty, task: None, _events: None }
    }
}

/// A key field for `provider` (`base_url` is where it is checked); `on_enter`
/// runs on Enter.
pub fn key_field(
    provider: Arc<str>,
    base_url: String,
    placeholder: String,
    owner: impl Fn(&mut App) -> Option<&mut KeyField> + Copy + 'static,
    on_enter: fn(&mut Window, &mut App),
    window: &mut Window,
    cx: &mut App,
) -> KeyField {
    let field = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(placeholder));
    field.update(cx, |field, cx| field.focus(window, cx));
    let events = window.subscribe(&field, cx, move |field, event: &InputEvent, window, cx| match event {
        InputEvent::Change => {
            let key = field.read(cx).value().trim().to_string();
            check_later(provider.clone(), base_url.clone(), key, owner, cx);
        }
        InputEvent::PressEnter { .. } => on_enter(window, cx),
        _ => {}
    });
    KeyField { _events: Some(events), ..KeyField::new(field) }
}

/// Check `key` after a pause in typing, into `owner`'s field.
pub fn check_later(
    provider: Arc<str>,
    base_url: String,
    key: String,
    owner: impl Fn(&mut App) -> Option<&mut KeyField> + Copy + 'static,
    cx: &mut App,
) {
    let Some(state) = owner(cx) else { return };
    if key.is_empty() {
        state.check = Check::Empty;
        state.task = None;
        cx.refresh_windows();
        return;
    }
    state.check = Check::Checking;
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(CHECK_DELAY).await;
        let result = cx
            .background_executor()
            .spawn(async move { flows::check(&provider, &base_url, &key).map_err(|error| format!("{error:#}")) })
            .await;
        cx.update(|cx| {
            if let Some(state) = owner(cx) {
                state.check = match result {
                    Ok(listed) => Check::Valid(listed.filter(|count| *count > 0)),
                    Err(error) => Check::Invalid(error.into()),
                };
                cx.refresh_windows();
            }
        });
    });
    if let Some(state) = owner(cx) {
        state.task = Some(task);
    }
    cx.refresh_windows();
}

/// The row being given a new key.
struct KeyEdit {
    provider: Arc<str>,
    key: KeyField,
}

impl Global for KeyEdit {}

fn key_edit(cx: &mut App) -> Option<&mut KeyField> {
    cx.try_global::<KeyEdit>()?;
    Some(&mut cx.global_mut::<KeyEdit>().key)
}

fn start_key_edit(id: Arc<str>, window: &mut Window, cx: &mut App) {
    let provider = provider(&id, cx);
    let base_url = provider.as_ref().map(|provider| provider.base_url.clone()).unwrap_or_default();
    let placeholder =
        provider.as_ref().and_then(|provider| provider.key_help()?.placeholder.clone()).unwrap_or_else(|| "Paste the new key".into());
    let key = key_field(id.clone(), base_url, placeholder, key_edit, save_key_edit, window, cx);
    cx.set_global(KeyEdit { provider: id, key });
    cx.refresh_windows();
}

pub fn cancel_key_edit(cx: &mut App) -> bool {
    if cx.try_global::<KeyEdit>().is_none() {
        return false;
    }
    cx.remove_global::<KeyEdit>();
    cx.refresh_windows();
    true
}

/// Store the typed key, once it checked out.
fn save_key_edit(_: &mut Window, cx: &mut App) {
    let Some(edit) = cx.try_global::<KeyEdit>() else { return };
    if !matches!(edit.key.check, Check::Valid(_)) {
        return;
    }
    let key = edit.key.field.read(cx).value().trim().to_string();
    let Some(provider) = provider(&edit.provider.clone(), cx) else { return };
    let Some(auth) = cx.try_global::<Providers>().and_then(|providers| providers.auth.clone()) else { return };
    let credential = provider.credential();
    cx.remove_global::<KeyEdit>();
    save_api_key(auth, credential, key, true, |_, _| {}, cx);
}

/// The row of the provider getting a new key: its field (red while the
/// provider refuses it), Check again or Save, Cancel, why it was refused,
/// where to find a key, where keys are stored.
fn key_editor(provider: Option<&Provider>, id: &Arc<str>, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let Some(edit) = cx.try_global::<KeyEdit>() else { return div().into_any_element() };
    let field = edit.key.field.clone();
    let check = edit.key.check.clone();
    let name = provider.map_or_else(|| id.to_string(), |provider| provider.entry.name.clone());
    let url = provider.and_then(|provider| provider.key_help()?.url.clone());
    let base_url = provider.map(|provider| provider.base_url.clone()).unwrap_or_default();
    let refused = matches!(check, Check::Invalid(_));
    let again_id = id.clone();
    let action = match &check {
        Check::Valid(_) => crate::kit::primary_button("key-save", "Save", &t, save_key_edit).into_any_element(),
        _ => ui::small_button("key-check", None, if refused { "Check again" } else { "Check" }, &t)
            .on_click(move |_, _, cx| {
                let Some(edit) = cx.try_global::<KeyEdit>() else { return };
                let key = edit.key.field.read(cx).value().trim().to_string();
                check_later(again_id.clone(), base_url.clone(), key, key_edit, cx);
            })
            .into_any_element(),
    };
    let status = match &check {
        Check::Empty => None,
        Check::Checking => {
            Some(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("Checking the key…").into_any_element())
        }
        Check::Valid(count) => Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(Icon::new(IconName::Check).size(px(12.)).text_color(t.green))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.green).child(match count {
                    Some(count) => format!("{name} accepted this key · {count} models"),
                    None => format!("{name} accepted this key"),
                }))
                .into_any_element(),
        ),
        Check::Invalid(why) => Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(why.clone()))
                .into_any_element(),
        ),
    };
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .w_full()
        .px(px(14.))
        .py(px(11.))
        .when(refused, |this| this.border_1().border_color(with_alpha(t.red, 0x59)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().flex_none().w(px(15.)).child(ui::brand(id, &t)))
                .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child(name.clone())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .pt(px(6.))
                .pb(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .w(px(380.))
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .bg(t.input_bg)
                                .border(px(if refused { 1.5 } else { 1. }))
                                .border_color(if refused { t.red } else { t.border_default })
                                .font_family(t.mono_font.clone())
                                .child(Input::new(&field).appearance(false).px_0().py_0().text_size(px(12.5))),
                        )
                        .child(action)
                        .child(div().flex_1())
                        .child(ui::small_button("key-cancel", None, "Cancel", &t).on_click(|_, _, cx| {
                            cancel_key_edit(cx);
                        })),
                )
                .children(status)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(14.))
                        .when_some(url, |this, url| {
                            this.child(
                                div()
                                    .id("key-where")
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .text_color(t.blue)
                                    .cursor_pointer()
                                    .hover(|this| this.underline())
                                    .on_click(move |_, _, cx| cx.open_url(&url))
                                    .child("Where to find a key"),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(14.))
                                .text_color(t.text_muted)
                                .child(format!("Stored in {}, never in settings.json.", dove_os::secrets::keychain_label())),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_site_reads_as_its_host() {
        assert_eq!(host_of("https://openrouter.ai/keys"), "openrouter.ai");
        assert_eq!(host_of("https://console.groq.com/keys"), "groq.com");
        assert_eq!(host_of("http://localhost:11434/v1"), "localhost");
    }

    /// Settings can sign out of a provider or remove its key again.
    #[test]
    fn a_stored_login_or_key_can_be_taken_away() {
        assert_eq!(forget_item(true, None, false), Some(("Sign out", None)));
        assert_eq!(forget_item(false, Some("sk-••••9c1d"), false), Some(("Remove key", Some("sk-••••9c1d".into()))));
        assert_eq!(forget_item(false, None, false), None, "nothing stored (a key in the environment)");
        assert_eq!(forget_item(false, Some("x"), true), None, "on this computer");
    }

    /// A provider whose key is only in the environment that a role runs on
    /// stays in the pickers after upgrading; one hidden stays hidden.
    #[test]
    fn an_environment_key_in_use_stays_connected() {
        let in_use: Vec<Arc<str>> = vec!["openai".into(), "groq".into()];
        assert_eq!(env_connected_with(Vec::new(), &["groq".to_string()], &in_use), Some(vec!["openai".to_string()]));
        assert_eq!(env_connected_with(vec!["openai".to_string()], &["groq".to_string()], &in_use), None, "nothing new");
    }

    #[test]
    fn saving_a_key_refreshes_the_catalog_only_when_saved_online() {
        assert!(should_refresh_after_key_save(true, true));
        assert!(!should_refresh_after_key_save(true, false));
        assert!(!should_refresh_after_key_save(false, true));
        assert!(!should_refresh_after_key_save(false, false));
    }

    #[test]
    fn subscription_classification_excludes_pay_per_use_hooks_clouds_and_gateways() {
        let specs = spec::providers();
        let make = |id: &str| {
            let entry = Entry::from_spec(specs.get(id).expect(id));
            Provider {
                local: super::super::is_local_provider(&entry.id),
                entry,
                models: 0,
                base_url: String::new(),
                key_hint: None,
                login: false,
                env_var: None,
            }
        };

        for id in ["openai-codex", "anthropic", "github-copilot", "cursor", "kimi-code", "zai-coding-plan", "perplexity"] {
            let provider = make(id);
            assert!(provider.has_subscription(), "{id} should have a subscription");
            assert!(provider.is_subscription_only(), "{id} should be subscription-only");
        }

        let mistral = make("mistral");
        assert!(mistral.has_subscription(), "mistral supports Vibe subscription sign-in");
        assert!(!mistral.is_subscription_only(), "mistral also accepts an API key");

        for id in [
            "snowflake",
            "cloudflare-workers-ai",
            "cloudflare-ai-gateway",
            "kilo",
            "xiaomi",
            "openrouter",
            "openai",
            "anthropic-api",
            "ollama",
        ] {
            let provider = make(id);
            assert!(!provider.has_subscription(), "{id} should not be classified as a subscription");
            assert!(!provider.is_subscription_only(), "{id} should not be subscription-only");
        }
    }
}
