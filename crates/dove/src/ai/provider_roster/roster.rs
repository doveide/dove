//! The provider roster: every provider the catalog can sign in to, in the
//! catalog's sign-in order, with how each signs in. Pure: callers read the
//! catalog, these types describe it.

use std::sync::Arc;

use dove_llm::catalog::spec::{Login, ProviderSpec};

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

/// Custom login hooks that collect a pay-per-use API key/token rather than
/// signing in to a consumer subscription plan.
const KEY_ONLY_HOOKS: &[&str] = &["xiaomi", "cloudflare-ai-gateway", "cloudflare-workers-ai"];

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
    /// Login-sourced credentials bill a subscription rather than metered usage
    /// (for hybrid providers like Mistral that also accept an API key).
    pub login_subscription: bool,
    /// Login yields a metered API key rather than an OAuth subscription session
    /// (OpenRouter).
    pub result_api_key: bool,
    /// Custom hook only prompts for a pay-per-use API key/token (Xiaomi,
    /// Cloudflare).
    pub key_only_hook: bool,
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
        let key_only_hook =
            spec.auth.iter().any(|login| matches!(login, Login::Custom { hook } if KEY_ONLY_HOOKS.contains(&hook.as_str())));
        Self {
            id: spec.id.as_str().into(),
            name: if spec.name.is_empty() { spec.id.clone() } else { spec.name.clone() },
            methods,
            store_as: spec.store_as.as_deref().map(Arc::from),
            warning: spec.login_warning.clone(),
            env: spec.env.clone(),
            login_subscription: spec.login_subscription,
            result_api_key: spec.result.as_deref() == Some("api-key"),
            key_only_hook,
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
            login_subscription: false,
            result_api_key: false,
            key_only_hook: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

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
