//! Cloudflare AI Gateway and Workers AI: token + account (+ gateway) logins
//! and the placeholders requests fill from them.
//!
//! The stored key is `{"token", "accountId", "gatewayId"?}`. Catalog base
//! URLs carry `<account>` / `<gateway>`, filled per request from the
//! credential, else `CLOUDFLARE_ACCOUNT_ID` / `CLOUDFLARE_GATEWAY_ID`.

use anyhow::{Context as _, bail};

use super::{Env, LoginContext, Prepared, support::ask_required};
use crate::{
    auth::{LoginOutcome, LoginPrompt as Prompt, LoginUi},
    types::Json,
};

const GATEWAY_AUTH_URL: &str = "https://developers.cloudflare.com/ai-gateway/configuration/authentication/";
const WORKERS_AUTH_URL: &str = "https://dash.cloudflare.com/profile/api-tokens";
/// The provider-native gateway prefix before the upstream route.
pub const AI_GATEWAY_BASE_URL: &str = "https://gateway.ai.cloudflare.com/v1/<account>/<gateway>";

/// A Cloudflare login: the bearer token plus routing ids.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credential {
    pub token: String,
    pub account_id: Option<String>,
    pub gateway_id: Option<String>,
}

/// A structured login or a bare token.
pub fn parse(value: &str) -> Option<Credential> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.starts_with('{') {
        return Some(Credential { token: trimmed.to_owned(), ..Credential::default() });
    }
    let parsed: Json = serde_json::from_str(trimmed).ok()?;
    let token = parsed.get("token")?.as_str()?.trim();
    if token.is_empty() {
        return None;
    }
    let optional = |field: &str| -> Option<Option<String>> {
        match parsed.get(field) {
            None => Some(None),
            Some(Json::String(text)) => Some(Some(text.trim().to_owned()).filter(|text| !text.is_empty())),
            Some(_) => None,
        }
    };
    Some(Credential { token: token.to_owned(), account_id: optional("accountId")?, gateway_id: optional("gatewayId")? })
}

/// The stored form of a credential.
pub fn serialize(credential: &Credential) -> String {
    let mut map = serde_json::Map::new();
    map.insert("token".into(), Json::String(credential.token.trim().to_owned()));
    for (name, value) in [("accountId", &credential.account_id), ("gatewayId", &credential.gateway_id)] {
        if let Some(value) = value.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            map.insert(name.into(), Json::String(value.to_owned()));
        }
    }
    Json::Object(map).to_string()
}

fn ask_account(ui: &dyn LoginUi) -> anyhow::Result<String> {
    ask_required(
        ui,
        Prompt::new("Enter your Cloudflare account ID").placeholder("32-character account ID"),
        "Cloudflare account ID is required",
    )
}

/// `login "custom" hook="cloudflare-ai-gateway"`.
pub(crate) fn login_ai_gateway(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    let ui = cx.ui;
    ui.open_url(GATEWAY_AUTH_URL);
    ui.progress("Create an AI Gateway token with Run permission, then copy it here.");
    let token = ask_required(
        ui,
        Prompt::new("Paste your Cloudflare AI Gateway token/API key").placeholder("cfut_...").secret(),
        "An API key is required",
    )?;
    let account_id = ask_account(ui)?;
    let gateway_id = ask_required(
        ui,
        Prompt::new("Enter your Cloudflare AI Gateway ID").placeholder("default"),
        "Cloudflare AI Gateway ID is required",
    )?;
    Ok(LoginOutcome::ApiKey(serialize(&Credential { token, account_id: Some(account_id), gateway_id: Some(gateway_id) })))
}

/// `login "custom" hook="cloudflare-workers-ai"`.
pub(crate) fn login_workers_ai(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    let ui = cx.ui;
    ui.open_url(WORKERS_AUTH_URL);
    ui.progress("Create an API token with Workers AI Read and Edit permissions, then copy it here.");
    let token = ask_required(
        ui,
        Prompt::new("Paste your Cloudflare API token").placeholder("Workers AI API token").secret(),
        "An API key is required",
    )?;
    let account_id = ask_account(ui)?;
    Ok(LoginOutcome::ApiKey(serialize(&Credential { token, account_id: Some(account_id), gateway_id: None })))
}

/// The gateway request (`PREPARE` hook): `<account>`/`<gateway>` filled;
/// Anthropic routes send the token as their key, the others authenticate
/// with `cf-aig-authorization` instead of any provider key.
pub(crate) fn prepare_ai_gateway(api: &str, base_url: &str, token: &str, env: Env<'_>) -> anyhow::Result<Option<Prepared>> {
    let raw = if token.trim().is_empty() { env("CLOUDFLARE_AI_GATEWAY_API_KEY").unwrap_or_default() } else { token.to_owned() };
    let Some(credential) = parse(&raw) else { return Ok(None) };
    let mut base = base_url.to_owned();
    if base.starts_with("https://gateway.ai.cloudflare.com/v1/") && (base.contains("<account>") || base.contains("<gateway>")) {
        let account =
            credential.account_id.clone().or_else(|| env("CLOUDFLARE_ACCOUNT_ID")).context("Cloudflare account ID is required")?;
        let gateway =
            credential.gateway_id.clone().or_else(|| env("CLOUDFLARE_GATEWAY_ID")).context("Cloudflare AI Gateway ID is required")?;
        base = base.replacen("<account>", &account, 1).replacen("<gateway>", &gateway, 1);
    }
    if api == "anthropic-messages" {
        return Ok(Some(Prepared { base_url: base, token: credential.token, headers: Vec::new(), no_auth: false }));
    }
    Ok(Some(Prepared {
        base_url: base,
        token: String::new(),
        headers: vec![("cf-aig-authorization".to_owned(), format!("Bearer {}", credential.token))],
        no_auth: true,
    }))
}

/// Workers AI (`PREPARE` hook): `<account>` from the credential, else
/// `CLOUDFLARE_ACCOUNT_ID`.
pub(crate) fn prepare_workers_ai(_api: &str, base_url: &str, token: &str, env: Env<'_>) -> anyhow::Result<Option<Prepared>> {
    let (base_url, token) = workers_ai_route(base_url, token, env)?;
    Ok(Some(Prepared { base_url, token, headers: Vec::new(), no_auth: false }))
}

/// A Workers AI credential (the login's `{token, accountId}` or a bare
/// token) read for one request: `base_url` with `<account>` filled and the
/// bearer token, for chat requests ([`prepare_workers_ai`]).
pub(crate) fn workers_ai_route(base_url: &str, token: &str, env: Env<'_>) -> anyhow::Result<(String, String)> {
    let credential = parse(token);
    let account = credential
        .as_ref()
        .and_then(|credential| credential.account_id.clone())
        .or_else(|| env("CLOUDFLARE_ACCOUNT_ID").map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()));
    let Some(account) = account else {
        bail!("Cloudflare account ID is required: sign in to Cloudflare Workers AI again or set CLOUDFLARE_ACCOUNT_ID");
    };
    let token = credential.map_or_else(|| token.to_owned(), |credential| credential.token);
    Ok((base_url.replacen("<account>", &account, 1), token))
}

#[cfg(test)]
mod tests {
    use super::{super::support::test_support::ScriptUi, *};

    const GATEWAY: &str = "https://gateway.ai.cloudflare.com/v1/<account>/<gateway>";

    #[test]
    fn gateway_login_and_routing() {
        let ui = ScriptUi::new(&[" cfut_tok ", "acct1", "gw1"]);
        let LoginOutcome::ApiKey(key) = ui.run(login_ai_gateway).unwrap() else { panic!() };
        assert_eq!(ui.opened.lock().unwrap()[0], GATEWAY_AUTH_URL);
        assert!(ui.prompts.lock().unwrap()[0].secret);
        let parsed = parse(&key).unwrap();
        assert_eq!(
            (parsed.token.as_str(), parsed.account_id.as_deref(), parsed.gateway_id.as_deref()),
            ("cfut_tok", Some("acct1"), Some("gw1"))
        );
        let none = |_: &str| None::<String>;

        let anthropic = prepare_ai_gateway("anthropic-messages", &format!("{GATEWAY}/anthropic"), &key, &none).unwrap().unwrap();
        assert_eq!(anthropic.base_url, "https://gateway.ai.cloudflare.com/v1/acct1/gw1/anthropic");
        assert_eq!((anthropic.token.as_str(), anthropic.no_auth), ("cfut_tok", false));

        let compat = prepare_ai_gateway("openai-completions", &format!("{GATEWAY}/compat"), &key, &none).unwrap().unwrap();
        assert_eq!(compat.headers, [("cf-aig-authorization".to_owned(), "Bearer cfut_tok".to_owned())]);
        assert!(compat.no_auth && compat.token.is_empty());

        // A bare env token takes its ids from the environment.
        let env = |name: &str| match name {
            "CLOUDFLARE_AI_GATEWAY_API_KEY" => Some("envtok".to_owned()),
            "CLOUDFLARE_ACCOUNT_ID" => Some("a2".to_owned()),
            _ => None,
        };
        let err = prepare_ai_gateway("anthropic-messages", GATEWAY, "", &env).unwrap_err();
        assert_eq!(err.to_string(), "Cloudflare AI Gateway ID is required");

        assert!(ScriptUi::new(&["tok", "  "]).run(login_ai_gateway).is_err());
    }

    #[test]
    fn workers_ai_login_and_account() {
        let ui = ScriptUi::new(&["cf-token", "acct9"]);
        let LoginOutcome::ApiKey(key) = ui.run(login_workers_ai).unwrap() else { panic!() };
        let base = "https://api.cloudflare.com/client/v4/accounts/<account>/ai/run";
        let prepared = prepare_workers_ai("", base, &key, &|_| None).unwrap().unwrap();
        assert_eq!(prepared.base_url, "https://api.cloudflare.com/client/v4/accounts/acct9/ai/run");
        assert_eq!(prepared.token, "cf-token");
        let env = |name: &str| (name == "CLOUDFLARE_ACCOUNT_ID").then(|| "envacct".to_owned());
        assert_eq!(prepare_workers_ai("", base, "bare", &env).unwrap().unwrap().base_url, base.replace("<account>", "envacct"));
        assert!(prepare_workers_ai("", base, "bare", &|_| None).is_err());
        assert_eq!(prepare_ai_gateway("anthropic-messages", GATEWAY, "", &|_| None).unwrap(), None, "no credential: untouched");
        assert!(parse(r#"{"token": "t", "accountId": 5}"#).is_none());
    }
}
