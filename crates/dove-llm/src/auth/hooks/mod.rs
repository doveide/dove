//! Named hooks: the provider-specific code a catalog entry refers to by
//! name (custom logins, `after-exchange` and refresh hooks, env hooks,
//! value and header hooks). One module per hook; one line per hook in the
//! tables below.

// The after-exchange and value tables are read by the oauth-code and
// device-code engines.
#![allow(dead_code)]

pub mod alibaba;
pub mod anthropic_foundry;
pub mod aws;
mod cline_pass;
pub mod cloudflare;
mod coreweave;
mod cursor;
pub mod devin;
pub mod factory_droid;
pub mod github_copilot;
pub mod gitlab_duo;
pub mod google_code_assist;
pub mod google_vertex_adc;
pub mod identity;
pub mod kilo;
pub mod kimi;
pub mod mistral_vibe;
pub mod muse_code;
pub mod openai_codex_device;
pub mod perplexity;
pub mod snowflake;
pub mod support;
pub(crate) mod time;
pub mod xai_oauth;
pub mod xiaomi;
pub mod zai;

#[cfg(test)]
mod wire_tests;

pub use support::structured_api_key;

use super::{
    LoginOutcome, LoginUi, common,
    oauth::{OAuthCredentials, Phase},
};
use crate::{
    catalog::spec::{AuthValue, ProviderSpec},
    types::{Json, ResolvedAuth},
};

/// Environment lookups (process environment, then `.env` files).
pub(crate) type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What a login runs with.
pub(crate) struct LoginContext<'a> {
    pub provider: &'a ProviderSpec,
    pub ui: &'a dyn LoginUi,
    pub env: Env<'a>,
}

/// A rule value: environment overrides, a value hook, else the literal.
pub(crate) fn resolve(value: &AuthValue, env: Env<'_>) -> anyhow::Result<String> {
    common::resolve_value(value, env, &|name| self::value(name)?(env))
}

/// A whole login (`login "custom" hook=…`).
pub(crate) type LoginHook = fn(&LoginContext<'_>) -> anyhow::Result<LoginOutcome>;
/// Refresh stored credentials (`refresh hook=…`).
pub(crate) type RefreshHook = fn(&ProviderSpec, &OAuthCredentials, Env<'_>) -> anyhow::Result<OAuthCredentials>;
/// Runs on mapped credentials with the raw token response, after a login's
/// exchange or a refresh (`after-exchange` / `after-refresh`); `stored` is
/// the previous credential on refresh.
pub(crate) type AfterExchangeHook =
    fn(&mut OAuthCredentials, &Json, Phase, Option<&OAuthCredentials>) -> anyhow::Result<()>;
/// Credentials from the environment (`env hook=…`: ADC, AWS profiles,
/// Foundry); `None` when the environment has none.
pub(crate) type EnvHook = fn(&ProviderSpec, Env<'_>) -> Option<ResolvedAuth>;
/// A login setting resolved at runtime (`AuthValue.hook`).
pub(crate) type ValueHook = fn(Env<'_>) -> anyhow::Result<String>;
/// Extra request headers for a login or key check (`headersHook`).
pub(crate) type HeadersHook = fn(Env<'_>) -> anyhow::Result<Vec<(String, String)>>;
/// Shapes a stored OAuth login into what requests send: per-account host,
/// headers, a minted key in place of the token.
pub(crate) type RequestAuthHook = fn(&ProviderSpec, &OAuthCredentials, &mut ResolvedAuth) -> anyhow::Result<()>;

/// A request as a provider's prepare hook rewrites it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prepared {
    /// The full base URL, placeholders filled (`<account>`, the Snowflake
    /// account URL, the region host).
    pub base_url: String,
    /// The bearer token or key the wire sends.
    pub token: String,
    pub headers: Vec<(String, String)>,
    /// Send none of the wire's own `Authorization`/`x-api-key`; `headers`
    /// carry the credential.
    pub no_auth: bool,
}

/// Rewrites one request of a provider whose model base URLs carry
/// placeholders or whose credential is exchanged per request: `(api, model
/// base URL, token, env)`; `None` leaves it as it is.
pub(crate) type PrepareHook = fn(&str, &str, &str, Env<'_>) -> anyhow::Result<Option<Prepared>>;

const LOGIN: &[(&str, LoginHook)] = &[
    ("alibaba-coding-plan", alibaba::login_coding_plan),
    ("alibaba-token-plan", alibaba::login_token_plan),
    ("cloudflare-ai-gateway", cloudflare::login_ai_gateway),
    ("cloudflare-workers-ai", cloudflare::login_workers_ai),
    ("cursor", cursor::login),
    ("devin-cli", devin::login_cli),
    ("devin-windsurf", devin::login_windsurf),
    ("github-copilot", github_copilot::login),
    ("kilo", kilo::login),
    ("mistral-vibe-sign-in", mistral_vibe::login),
    ("openai-codex-device", openai_codex_device::login),
    ("perplexity", perplexity::login),
    ("snowflake", snowflake::login),
    ("xiaomi", xiaomi::login),
];
const REFRESH: &[(&str, RefreshHook)] = &[
    ("cursor", cursor::refresh),
    ("github-copilot", github_copilot::refresh),
    ("snowflake", snowflake::refresh),
];
const AFTER_EXCHANGE: &[(&str, AfterExchangeHook)] = &[
    ("anthropic-identity", identity::anthropic_identity),
    ("factory-droid-region", factory_droid::attach),
    ("gitlab-duo-clear-cache", gitlab_duo::clear_cache),
    ("google-antigravity-project", google_code_assist::antigravity_project),
    ("google-gemini-cli-project", google_code_assist::gemini_cli_project),
    ("muse-code-key", muse_code::attach_key),
    ("openai-codex-profile", identity::openai_codex_profile),
    ("zai-mint-key", zai::mint_key_hook),
];
const ENV: &[(&str, EnvHook)] = &[
    ("anthropic-foundry", anthropic_foundry::env_auth),
    ("aws-bedrock", aws::bedrock_env_auth),
    ("aws-bedrock-mantle", aws::mantle_env_auth),
    ("google-vertex-adc", google_vertex_adc::env_auth),
];
const VALUE: &[(&str, ValueHook)] = &[("xai-token-endpoint", xai_oauth::token_endpoint)];
const HEADERS: &[(&str, HeadersHook)] = &[
    ("cline-pass-client", cline_pass::client_headers),
    ("coreweave-project", coreweave::project_headers),
    ("kimi-fingerprint", kimi::fingerprint),
];
/// Keyed by provider id (the credential's provider).
const REQUEST_AUTH: &[(&str, RequestAuthHook)] = &[
    ("alibaba-coding-plan", support::structured_request_auth),
    ("factory-droid", factory_droid::request_auth),
    ("github-copilot", github_copilot::request_auth),
    ("kimi-code", kimi::request_auth),
    ("muse-code", muse_code::request_auth),
    ("snowflake", support::structured_request_auth),
    ("xai-oauth", xai_oauth::request_auth),
];
/// Keyed by provider id (the model's provider).
const PREPARE: &[(&str, PrepareHook)] = &[
    ("alibaba-coding-plan", alibaba::prepare_coding_plan),
    ("alibaba-token-plan", alibaba::prepare_token_plan),
    ("cloudflare-ai-gateway", cloudflare::prepare_ai_gateway),
    ("cloudflare-workers-ai", cloudflare::prepare_workers_ai),
    ("gitlab-duo", gitlab_duo::prepare),
    ("snowflake", snowflake::prepare),
];

fn find<T: Copy>(table: &[(&str, T)], name: &str) -> Option<T> {
    table.iter().find(|(id, _)| *id == name).map(|(_, hook)| *hook)
}

fn missing(kind: &str, name: &str) -> anyhow::Error {
    anyhow::anyhow!("this build of dove has no {kind} hook {name:?}")
}

pub(crate) fn login(name: &str) -> anyhow::Result<LoginHook> {
    find(LOGIN, name).ok_or_else(|| missing("login", name))
}

pub(crate) fn refresh(name: &str) -> anyhow::Result<RefreshHook> {
    find(REFRESH, name).ok_or_else(|| missing("refresh", name))
}

pub(crate) fn after_exchange(name: &str) -> anyhow::Result<AfterExchangeHook> {
    find(AFTER_EXCHANGE, name).ok_or_else(|| missing("after-exchange", name))
}

/// `None`: no such env hook in this build (the provider then has no
/// environment credential).
pub(crate) fn env(name: &str) -> Option<EnvHook> {
    find(ENV, name)
}

pub(crate) fn value(name: &str) -> anyhow::Result<ValueHook> {
    find(VALUE, name).ok_or_else(|| missing("value", name))
}

pub(crate) fn headers(name: &str) -> anyhow::Result<HeadersHook> {
    find(HEADERS, name).ok_or_else(|| missing("headers", name))
}

pub(crate) fn request_auth(provider: &str) -> Option<RequestAuthHook> {
    find(REQUEST_AUTH, provider)
}

pub(crate) fn prepare(provider: &str) -> Option<PrepareHook> {
    find(PREPARE, provider)
}
