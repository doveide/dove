//! The Providers page's rows: every provider the catalog can sign in to, in
//! the catalog's sign-in order, each with the line that says where it
//! stands ("Signed in · login", "API key", "Local · found", "Not
//! configured") and what it offers (Sign in, Add key, Rescan). Pure: the
//! page reads the catalog and the store, these functions format.

use std::sync::Arc;

use dove_llm::catalog::spec::{Login, ProviderSpec};

use super::super::surface::models_label;
use crate::fuzzy;

/// How a provider signs in: one per catalog `auth` entry, in its order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Method {
    /// A browser login (OAuth with a loopback callback or a pasted code).
    Browser,
    /// A code entered on the provider's page.
    Device,
    /// A login of its own: questions first (an Enterprise domain, an
    /// account URL), then a browser or device step.
    Hook,
    Key(KeyHelp),
    /// Read from the environment or the machine's own credentials (gcloud
    /// ADC, an AWS profile): nothing to enter here.
    Environment,
    /// Needs nothing (a local server).
    Keyless,
}

impl Method {
    pub(crate) fn signs_in(&self) -> bool {
        matches!(self, Method::Browser | Method::Device | Method::Hook)
    }
}

/// What the key field says about a provider's keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct KeyHelp {
    /// What the field asks: "Paste your Z.AI API key".
    pub prompt: Option<String>,
    /// Where to get a key.
    pub url: Option<String>,
    pub instructions: Option<String>,
    pub placeholder: Option<String>,
    /// An empty key is an answer (a local server without auth).
    pub optional: bool,
}

/// One provider of the roster.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub id: Arc<str>,
    pub name: String,
    pub methods: Vec<Method>,
    /// Where its credential is stored when not under its own id (the
    /// headless ChatGPT login signs `openai-codex` in).
    pub store_as: Option<Arc<str>>,
    /// The account risk a new login must accept first (Antigravity).
    pub warning: Option<String>,
    /// The environment variables a key may come from.
    pub env: Vec<String>,
}

impl Entry {
    /// A catalog provider's row: its logins in the catalog's order, then
    /// what the environment can give it.
    pub(crate) fn from_spec(spec: &ProviderSpec) -> Self {
        let mut methods: Vec<Method> = spec
            .auth
            .iter()
            .map(|login| match login {
                Login::OauthCode(_) => Method::Browser,
                Login::DeviceCode(_) => Method::Device,
                Login::Custom { .. } => Method::Hook,
                Login::ApiKey(key) => Method::Key(KeyHelp {
                    prompt: Some(key.prompt.clone()).filter(|prompt| !prompt.is_empty()),
                    url: key.auth_url.clone(),
                    instructions: key.instructions.clone(),
                    placeholder: key.placeholder.clone(),
                    optional: key.empty_fallback.is_some() || spec.allows_missing_api_key,
                }),
            })
            .collect();
        if spec.env_hook.is_some() || (methods.is_empty() && !spec.env.is_empty()) {
            methods.push(Method::Environment);
        }
        Self {
            id: spec.id.as_str().into(),
            name: if spec.name.is_empty() { spec.id.clone() } else { spec.name.clone() },
            methods,
            store_as: spec.store_as.as_deref().map(Arc::from),
            warning: spec.login_warning.clone(),
            env: spec.env.clone(),
        }
    }

    /// The provider its credential is stored under.
    pub(crate) fn credential(&self) -> &Arc<str> {
        self.store_as.as_ref().unwrap_or(&self.id)
    }

    /// A provider the catalog serves models for but the roster doesn't
    /// list (a `models.yml` provider): a key is all it takes.
    pub(crate) fn extra(id: &str) -> Self {
        Self {
            id: id.into(),
            name: id.to_string(),
            methods: vec![Method::Key(KeyHelp::default())],
            store_as: None,
            warning: None,
            env: Vec::new(),
        }
    }
}

/// A provider's credential as read off the store, the session store and the
/// roles (on the background executor).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ProviderState {
    pub id: String,
    pub models: usize,
    pub base_url: String,
    /// Any credential (stored, environment, `models.yml`).
    pub signed_in: bool,
    pub stored_oauth: bool,
    /// The stored key, masked: `sk-or-v1-••••3f2a`.
    pub key_hint: Option<String>,
    /// The environment variable the key comes from.
    pub env_var: Option<String>,
    /// Not in the catalog: a provider of the user's `models.yml`.
    pub custom: bool,
    /// Why the provider stopped accepting the stored login (Meta revoked a
    /// Muse Code sign-in, a refresh was refused): it needs signing in again.
    pub revoked: Option<String>,
    /// USD over the last 7 days.
    pub spend: f64,
    /// The roles that run on it, in role order.
    pub roles: Vec<&'static str>,
}

/// A local server as probed now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LocalServer {
    pub id: String,
    pub host: String,
    /// `None`: not running.
    pub models: Option<usize>,
}

/// What a signed-in row's hover button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Remove {
    SignOut,
    RemoveKey,
}

/// What a row's button does; `usize` is the method's index in the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    SignIn(usize),
    AddKey(usize),
    Rescan,
    AddEndpoint,
}

/// Where a provider stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// A stored login.
    SignedIn,
    /// A key: stored, from the environment or `models.yml`.
    Key,
    /// A local server that answers.
    Found,
    /// A local server that doesn't.
    NotRunning,
    /// Signed in through another row (the headless ChatGPT login).
    Through,
    /// The provider stopped accepting its login: sign in again.
    Revoked,
    NotConfigured,
    /// The OpenAI-compatible endpoint row.
    Endpoint,
}

/// A row of the page, formatted once per load.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub id: Arc<str>,
    pub name: String,
    pub standing: Standing,
    /// The line under the name.
    pub status: String,
    /// The account risk a login must accept (shown before it runs).
    pub warning: Option<String>,
    /// `$14.82 this week`, for a provider with a credential.
    pub spend: Option<String>,
    /// `used by every role`.
    pub used_by: Option<String>,
    pub actions: Vec<Action>,
    pub remove: Option<Remove>,
}

impl Row {
    /// Whether it goes in Signed in.
    pub(crate) fn connected(&self) -> bool {
        matches!(self.standing, Standing::SignedIn | Standing::Key | Standing::Found)
    }
}

/// `used by every role`, `used by worker, runner`, `no role uses it`.
fn used_by(roles: &[&str], role_count: usize) -> String {
    match roles {
        [] => "no role uses it".into(),
        _ if role_count > 0 && roles.len() == role_count => "used by every role".into(),
        roles => format!("used by {}", roles.join(", ")),
    }
}

/// `$14.82 this week`. Rounding (or a provider's refund) can leave a sum
/// just below zero, which must not read `$-0.00`.
pub(crate) fn spend_label(spend: f64) -> String {
    format!("${:.2} this week", if spend > 0. { spend } else { 0. })
}

/// How a provider that isn't set up can be: `browser sign-in or API key`.
fn ways(methods: &[Method], env: &[String]) -> String {
    let mut ways: Vec<String> = Vec::new();
    let mut push = |way: String| {
        if !ways.contains(&way) {
            ways.push(way);
        }
    };
    for method in methods {
        match method {
            Method::Browser => push("browser sign-in".into()),
            Method::Device => push("sign in with a code".into()),
            Method::Hook => push("sign in".into()),
            Method::Key(help) if help.optional => push("optional API key".into()),
            Method::Key(_) => push("API key".into()),
            Method::Environment => match env.first() {
                Some(var) => push(format!("set {var}")),
                None => push("from the environment".into()),
            },
            Method::Keyless => push("no key needed".into()),
        }
    }
    ways.join(" or ")
}

/// The rows: `entries` in order (the roster, then catalog providers outside
/// it that have a credential), then `models.yml` providers and local
/// servers the catalog doesn't know (by id), then the OpenAI-compatible
/// endpoint. `states` are the credentials by provider id, `local` the
/// probed local servers.
pub(crate) fn rows(entries: &[Entry], states: &[ProviderState], local: &[LocalServer], role_count: usize) -> Vec<Row> {
    let state = |id: &str| states.iter().find(|state| state.id == id);
    let name_of =
        |id: &str| entries.iter().find(|entry| &*entry.id == id).map_or_else(|| id.to_string(), |entry| entry.name.clone());
    let mut extras: Vec<Entry> = states
        .iter()
        .filter(|state| state.custom && state.models > 0 && !entries.iter().any(|entry| *entry.id == *state.id))
        .filter(|state| !local.iter().any(|server| server.id == state.id))
        .map(|state| Entry::extra(&state.id))
        .collect();
    extras.extend(
        local
            .iter()
            .filter(|server| !entries.iter().any(|entry| *entry.id == *server.id))
            .map(|server| Entry { methods: vec![Method::Keyless], ..Entry::extra(&server.id) }),
    );
    extras.sort_by(|a, b| a.id.cmp(&b.id));
    let mut rows = Vec::with_capacity(entries.len() + extras.len() + 1);
    for entry in entries.iter().chain(&extras) {
        let credential = entry.credential();
        let found = state(credential);
        let money = |found: Option<&ProviderState>| {
            (
                Some(spend_label(found.map_or(0., |state| state.spend))),
                Some(used_by(found.map_or(&[][..], |state| &state.roles[..]), role_count)),
            )
        };
        let first_sign_in = entry.methods.iter().position(Method::signs_in);
        let mut row = Row {
            id: entry.id.clone(),
            name: entry.name.clone(),
            standing: Standing::NotConfigured,
            status: String::new(),
            warning: entry.warning.clone(),
            spend: None,
            used_by: None,
            actions: Vec::new(),
            remove: None,
        };
        if let Some(server) = local.iter().find(|server| *server.id == *entry.id) {
            match server.models {
                Some(models) => {
                    row.standing = Standing::Found;
                    row.status = format!("Local · found at {} · {}", server.host, models_label(models));
                    (row.spend, row.used_by) = money(found);
                }
                None => {
                    row.standing = Standing::NotRunning;
                    row.status = format!("Local · not running on {}", server.host);
                    row.actions.push(Action::Rescan);
                }
            }
            rows.push(row);
            continue;
        }
        match found.filter(|state| state.signed_in) {
            Some(_) if credential != &entry.id => {
                row.standing = Standing::Through;
                row.status = format!("Signed in through {}", name_of(credential));
            }
            Some(state) => {
                // ` · 18 models`, or nothing while the provider lists none yet.
                let models = match state.models {
                    0 => String::new(),
                    n => format!(" · {}", models_label(n)),
                };
                if state.stored_oauth {
                    row.standing = Standing::SignedIn;
                    row.status = format!("Signed in · login · renews on its own{models}");
                    row.remove = Some(Remove::SignOut);
                } else {
                    row.standing = Standing::Key;
                    match (&state.key_hint, &state.env_var) {
                        (Some(hint), _) => {
                            row.status = format!("API key · {hint}{models}");
                            row.remove = Some(Remove::RemoveKey);
                        }
                        (None, Some(var)) => row.status = format!("API key · from {var}{models}"),
                        (None, None) => row.status = format!("API key · from the environment{models}"),
                    }
                }
                (row.spend, row.used_by) = money(Some(state));
            }
            None => {
                let revoked = found.and_then(|state| state.revoked.as_deref()).filter(|_| credential == &entry.id);
                row.status = match (revoked, ways(&entry.methods, &entry.env)) {
                    (Some(_), _) => format!("{} stopped accepting your sign-in · sign in again", entry.name),
                    (None, ways) if ways.is_empty() => "Not configured".into(),
                    (None, ways) => format!("Not configured · {ways}"),
                };
                if revoked.is_some() {
                    row.standing = Standing::Revoked;
                }
                // One Sign in (the first way to sign in) and one Add key.
                if let Some(ix) = first_sign_in {
                    row.actions.push(Action::SignIn(ix));
                }
                if let Some(ix) = entry.methods.iter().position(|method| matches!(method, Method::Key(_))) {
                    row.actions.push(Action::AddKey(ix));
                }
            }
        }
        rows.push(row);
    }
    rows.push(Row {
        id: "openai-compatible".into(),
        name: "OpenAI-compatible".into(),
        standing: Standing::Endpoint,
        status: "vLLM, LM Studio or a proxy that speaks the OpenAI API".into(),
        warning: None,
        spend: None,
        used_by: None,
        actions: vec![Action::AddEndpoint],
        remove: None,
    });
    rows
}

/// The rows `query` keeps, by index: all of them in order when it is
/// empty, else the fuzzy matches on the name (then the id) best first.
pub(crate) fn search(rows: &[Row], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return (0..rows.len()).collect();
    }
    let texts: Vec<String> = rows.iter().map(|row| format!("{} {}", row.name, row.id)).collect();
    fuzzy::rank_labeled(query, rows.iter().zip(&texts).map(|(row, text)| (row.name.as_str(), text.as_str())), rows.len())
        .into_iter()
        .map(|hit| hit.ix)
        .collect()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn key() -> Method {
        Method::Key(KeyHelp::default())
    }

    fn entry(id: &str, name: &str, methods: Vec<Method>) -> Entry {
        Entry { id: id.into(), name: name.into(), methods, store_as: None, warning: None, env: Vec::new() }
    }

    fn state(id: &str) -> ProviderState {
        ProviderState { id: id.into(), models: 18, signed_in: true, ..ProviderState::default() }
    }

    fn roster() -> Vec<Entry> {
        vec![
            entry("openai-codex", "ChatGPT Plus/Pro", vec![Method::Browser]),
            entry("anthropic", "Claude (Pro/Max)", vec![Method::Browser]),
            entry("anthropic-api", "Anthropic API", vec![key()]),
            entry("kimi-code", "Kimi Code", vec![Method::Device]),
            entry("github-copilot", "GitHub Copilot", vec![Method::Hook]),
            Entry {
                warning: Some("Google has suspended accounts".into()),
                ..entry("google-antigravity", "Google Antigravity", vec![Method::Browser])
            },
            Entry {
                store_as: Some("openai-codex".into()),
                ..entry("openai-codex-device", "ChatGPT Codex (headless)", vec![Method::Device])
            },
            entry("openai", "OpenAI", vec![key()]),
            entry("openrouter", "OpenRouter", vec![Method::Browser, key()]),
            Entry { env: vec!["GOOGLE_CLOUD_PROJECT".into()], ..entry("google-vertex", "Vertex AI", vec![Method::Environment]) },
            entry(
                "ollama",
                "Ollama",
                vec![Method::Key(KeyHelp { optional: true, ..KeyHelp::default() })],
            ),
        ]
    }

    fn find<'a>(rows: &'a [Row], id: &str) -> &'a Row {
        rows.iter().find(|row| &*row.id == id).unwrap()
    }

    #[test]
    fn rows_follow_the_roster_and_say_where_each_provider_stands() {
        let states = vec![
            ProviderState {
                stored_oauth: true,
                spend: 14.821,
                roles: vec!["lead", "worker", "runner", "reviewer"],
                ..state("anthropic")
            },
            ProviderState { key_hint: Some("sk-or-v1-••••3f2a".into()), models: 305, ..state("openrouter") },
            ProviderState { env_var: Some("OPENAI_API_KEY".into()), roles: vec!["worker", "runner"], ..state("openai") },
            ProviderState { signed_in: false, ..state("openai-codex") },
        ];
        let local = [LocalServer { id: "ollama".into(), host: "localhost:11434".into(), models: Some(3) }];
        let rows = rows(&roster(), &states, &local, 4);
        let ids: Vec<&str> = rows.iter().map(|row| &*row.id).collect();
        assert_eq!(
            ids,
            [
                "openai-codex",
                "anthropic",
                "anthropic-api",
                "kimi-code",
                "github-copilot",
                "google-antigravity",
                "openai-codex-device",
                "openai",
                "openrouter",
                "google-vertex",
                "ollama",
                "openai-compatible"
            ]
        );

        let anthropic = find(&rows, "anthropic");
        assert_eq!(anthropic.standing, Standing::SignedIn);
        assert_eq!(anthropic.status, "Signed in · login · renews on its own · 18 models");
        assert_eq!((anthropic.spend.as_deref(), anthropic.used_by.as_deref()), (Some("$14.82 this week"), Some("used by every role")));
        assert_eq!(anthropic.remove, Some(Remove::SignOut));
        assert!(anthropic.actions.is_empty());

        let openrouter = find(&rows, "openrouter");
        assert_eq!((openrouter.status.as_str(), openrouter.remove), ("API key · sk-or-v1-••••3f2a · 305 models", Some(Remove::RemoveKey)));
        let openai = find(&rows, "openai");
        assert_eq!((openai.status.as_str(), openai.remove), ("API key · from OPENAI_API_KEY · 18 models", None));
        assert_eq!(openai.used_by.as_deref(), Some("used by worker, runner"));
        let ollama = find(&rows, "ollama");
        assert_eq!((ollama.standing, ollama.status.as_str()), (Standing::Found, "Local · found at localhost:11434 · 3 models"));

        let codex = find(&rows, "openai-codex");
        assert_eq!((codex.status.as_str(), codex.actions.as_slice()), ("Not configured · browser sign-in", &[Action::SignIn(0)][..]));
        assert_eq!(find(&rows, "kimi-code").status, "Not configured · sign in with a code");
        assert_eq!(find(&rows, "github-copilot").actions, [Action::SignIn(0)]);
        let vertex = find(&rows, "google-vertex");
        assert_eq!((vertex.status.as_str(), vertex.actions.len()), ("Not configured · set GOOGLE_CLOUD_PROJECT", 0));
        assert_eq!(find(&rows, "google-antigravity").warning.as_deref(), Some("Google has suspended accounts"));

        let connected: Vec<&str> = rows.iter().filter(|row| row.connected()).map(|row| &*row.id).collect();
        assert_eq!(connected, ["anthropic", "openai", "openrouter", "ollama"]);
    }

    #[test]
    fn a_login_or_a_key_and_logins_stored_under_another_provider() {
        let rows = rows(&roster(), &[], &[], 4);
        assert_eq!(find(&rows, "anthropic").actions, [Action::SignIn(0)]);
        assert_eq!(find(&rows, "anthropic").status, "Not configured · browser sign-in");
        assert_eq!(find(&rows, "anthropic-api").actions, [Action::AddKey(0)]);
        assert_eq!(find(&rows, "openrouter").actions, [Action::SignIn(0), Action::AddKey(1)]);
        assert_eq!(find(&rows, "openrouter").status, "Not configured · browser sign-in or API key");
        assert_eq!(find(&rows, "openai").actions, [Action::AddKey(0)]);
        assert_eq!(find(&rows, "openai-compatible").actions, [Action::AddEndpoint]);

        // The headless ChatGPT login signs openai-codex in.
        let states = [ProviderState { stored_oauth: true, ..state("openai-codex") }];
        let rows = super::rows(&roster(), &states, &[], 4);
        let headless = find(&rows, "openai-codex-device");
        assert_eq!((headless.standing, headless.status.as_str()), (Standing::Through, "Signed in through ChatGPT Plus/Pro"));
        assert!(!headless.connected() && headless.actions.is_empty());
    }

    #[test]
    fn the_claude_subscription_and_the_anthropic_api_are_signed_in_side_by_side() {
        let states = [
            ProviderState { stored_oauth: true, roles: vec!["lead"], ..state("anthropic") },
            ProviderState { key_hint: Some("sk-ant-••••Qx7c".into()), roles: vec!["worker", "runner"], ..state("anthropic-api") },
        ];
        let rows = rows(&roster(), &states, &[], 4);
        let subscription = find(&rows, "anthropic");
        assert_eq!((subscription.standing, subscription.status.as_str()), (Standing::SignedIn, "Signed in · login · renews on its own · 18 models"));
        assert_eq!(subscription.used_by.as_deref(), Some("used by lead"));
        let api = find(&rows, "anthropic-api");
        assert_eq!((api.standing, api.status.as_str(), api.remove), (Standing::Key, "API key · sk-ant-••••Qx7c · 18 models", Some(Remove::RemoveKey)));
        assert_eq!(api.used_by.as_deref(), Some("used by worker, runner"));
    }

    #[test]
    fn a_login_the_provider_stopped_accepting_asks_to_sign_in_again() {
        let states = [ProviderState { signed_in: false, revoked: Some("rejected by the provider".into()), ..state("kimi-code") }];
        let rows = super::rows(&roster(), &states, &[], 4);
        let kimi = find(&rows, "kimi-code");
        assert_eq!((kimi.standing, kimi.status.as_str()), (Standing::Revoked, "Kimi Code stopped accepting your sign-in · sign in again"));
        assert_eq!(kimi.actions, [Action::SignIn(0)]);
        assert!(!kimi.connected());

        // A provider that lists no models yet doesn't say "0 models".
        let states = [ProviderState { key_hint: Some("sk-••••9c1d".into()), models: 0, ..state("openai") }];
        assert_eq!(find(&super::rows(&roster(), &states, &[], 4), "openai").status, "API key · sk-••••9c1d");
    }

    #[test]
    fn local_servers_and_providers_outside_the_roster() {
        let local = [
            LocalServer { id: "ollama".into(), host: "localhost:11434".into(), models: None },
            LocalServer { id: "lm-studio".into(), host: "127.0.0.1:1234".into(), models: Some(3) },
        ];
        let states = [
            ProviderState { models: 4, signed_in: false, custom: true, ..state("gpu-box") },
            // A catalog provider outside the roster without a credential.
            ProviderState { models: 9, signed_in: false, ..state("groq") },
        ];
        let rows = rows(&roster(), &states, &local, 4);
        let ollama = find(&rows, "ollama");
        assert_eq!((ollama.standing, ollama.status.as_str(), ollama.actions.as_slice()), (Standing::NotRunning, "Local · not running on localhost:11434", &[Action::Rescan][..]));
        let tail: Vec<&str> = rows.iter().rev().take(3).map(|row| &*row.id).collect();
        assert_eq!(tail, ["openai-compatible", "lm-studio", "gpu-box"]);
        assert_eq!(find(&rows, "lm-studio").status, "Local · found at 127.0.0.1:1234 · 3 models");
        assert_eq!(find(&rows, "gpu-box").actions, [Action::AddKey(0)]);
        assert_eq!(find(&rows, "openai").spend, None, "spend only shows for a provider in use");
    }

    #[test]
    fn search_matches_names_then_ids_and_keeps_the_order_when_empty() {
        let rows = rows(&roster(), &[], &[], 4);
        assert_eq!(search(&rows, "  ").len(), rows.len());
        let names = |query: &str| search(&rows, query).into_iter().map(|ix| rows[ix].name.clone()).collect::<Vec<_>>();
        assert_eq!(names("copilot"), ["GitHub Copilot"]);
        assert_eq!(names("kimi")[0], "Kimi Code");
        // Fuzzy: a subsequence of the name.
        assert_eq!(names("ghcop"), ["GitHub Copilot"]);
        // The id when the name doesn't say it.
        assert_eq!(names("codex-device"), ["ChatGPT Codex (headless)"]);
        assert!(names("zzzz").is_empty());
    }

    /// The bundled catalog's roster, as the page reads it: the catalog's sign-in
    /// order, every provider of the sheet.
    #[test]
    fn the_roster_is_the_catalog_s_in_its_order() {
        let entries: Vec<Entry> = dove_llm::catalog::spec::providers().login_roster().map(Entry::from_spec).collect();
        assert!(entries.len() >= 90, "{} providers", entries.len());
        let ids: Vec<&str> = entries.iter().map(|entry| &*entry.id).collect();
        assert_eq!(&ids[..7], ["openai-codex", "anthropic", "anthropic-api", "zai", "zai-coding-plan", "kimi-code", "openrouter"]);
        for id in ["github-copilot", "cursor", "coralbricks", "google-gemini-cli", "google-antigravity", "kimi-code", "zai-coding-plan"] {
            assert!(ids.contains(&id), "{id} is missing");
        }
        let position = |id: &str| ids.iter().position(|known| *known == id).unwrap();
        assert!(position("github-copilot") < position("cursor") && position("cursor") < position("devin"));
        let entry = |id: &str| entries.iter().find(|entry| &*entry.id == id).unwrap();
        assert!(entry("google-antigravity").warning.as_deref().is_some_and(|warning| warning.contains("suspended")));
        assert_eq!(entry("anthropic").name, "Claude (Pro/Max)");
        assert_eq!(entry("anthropic").methods, [Method::Browser, Method::Environment], "a sign-in (or Foundry's environment)");
        assert_eq!(entry("anthropic").env, ["ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"], "the token, else the key as before the split");
        assert_eq!(entry("anthropic-api").name, "Anthropic API");
        let [Method::Key(claude_key)] = &entry("anthropic-api").methods[..] else { panic!("the Anthropic API takes a key") };
        assert_eq!(claude_key.placeholder.as_deref(), Some("sk-ant-..."));
        assert_eq!(entry("anthropic-api").env, ["ANTHROPIC_API_KEY"]);
        assert_eq!(entry("kimi-code").methods, [Method::Device]);
        assert_eq!(entry("github-copilot").methods, [Method::Hook]);
        assert_eq!(entry("openai-codex-device").credential().as_ref(), "openai-codex");
        let Some(Method::Key(ollama)) = entry("ollama").methods.first() else { panic!("ollama takes a key") };
        assert!(ollama.optional, "a local Ollama needs no key");
        let Some(Method::Key(zai)) = entry("zai").methods.first() else { panic!("Z.AI takes a key") };
        assert!(zai.url.is_some(), "the key field links to where keys come from");
    }
}
