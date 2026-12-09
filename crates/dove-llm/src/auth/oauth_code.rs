//! The `oauth-code` login engine: an authorization-code grant (PKCE or not)
//! driven by a catalog rule, through a loopback listener, a custom-scheme
//! receiver or a pasted redirect, then the declared token exchange,
//! credential mapping, userinfo and after-exchange hook.
//!
//! Rules covered: OpenRouter (no client, no state, `callback_url`, a key
//! back, pasted `sk-or-` keys), Z.AI (no PKCE, `zcode://` redirect, key
//! minting), Devin (`127.0.0.1`, UUID state, JWT expiry), GitLab Duo
//! (loopback 8080 with `GITLAB_CLIENT_ID`/`GITLAB_REDIRECT_URI` overrides,
//! and the VS Code app's paste-only `vscode://` variant), Gemini CLI and
//! Antigravity.

use anyhow::{Context as _, bail};

use super::{
    LoginOutcome,
    common::{self, RequestKind},
    engine::Engine,
    hooks::{self, Env, LoginContext},
    oauth::{CallbackSpec, OAuthCredentials, Phase, Pkce, StateMode, run_callback_flow},
};
use crate::catalog::spec::{Callback, Login, OAuthCodeLogin};

pub(crate) struct OAuthCodeEngine;

impl Engine for OAuthCodeEngine {
    fn login(&self, cx: &LoginContext<'_>, login: &Login) -> anyhow::Result<LoginOutcome> {
        let Login::OauthCode(rule) = login else { bail!("not an oauth-code login") };
        login_with_rule(cx, rule).map(LoginOutcome::OAuth)
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// The rule's callback, with a `redirect-uri-env` override advertised
/// verbatim (no port fallback) and, for an http loopback override, the
/// listener moved to its host, port and path.
pub(crate) fn callback_spec(callback: &Callback, env: Env<'_>) -> anyhow::Result<CallbackSpec> {
    let base = CallbackSpec {
        port: callback.port,
        path: if callback.path.is_empty() { "/callback".to_owned() } else { callback.path.clone() },
        hostname: if callback.hostname.is_empty() { "localhost".to_owned() } else { callback.hostname.clone() },
        redirect_uri: None,
        port_fallback: callback.port_fallback,
        manual_only: callback.manual_only,
        native_scheme: callback.native_scheme,
    };
    let Some(value) = &callback.redirect_uri else { return Ok(base) };
    let redirect = hooks::resolve(value, env)?;
    if redirect.is_empty() {
        return Ok(base);
    }
    if value.value.as_deref() == Some(redirect.as_str()) {
        return Ok(CallbackSpec { redirect_uri: Some(redirect), ..base });
    }
    let Some((scheme, rest)) = redirect.split_once("://") else { bail!("Invalid redirect URI override: {redirect}") };
    let https = match scheme.to_ascii_lowercase().as_str() {
        "http" => false,
        "https" => true,
        _ => bail!("Redirect URI override must use http:// or https://, got: {redirect}"),
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let (host, port) = match authority.rsplit_once(':').filter(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit())) {
        Some((host, port)) => (host, Some(port.parse::<u16>().with_context(|| format!("Invalid redirect URI override: {redirect}"))?)),
        None => (authority, None),
    };
    let loopback = is_loopback(&host.to_ascii_lowercase());
    if loopback && https {
        bail!("Loopback redirect URI overrides must use http://, got: {redirect}");
    }
    let path = tail.split(['?', '#']).next().filter(|path| !path.is_empty()).map_or(base.path.clone(), str::to_owned);
    Ok(CallbackSpec {
        port: if loopback { port.unwrap_or(if https { 443 } else { 80 }) } else { 0 },
        path,
        hostname: if loopback { host.trim_matches(['[', ']']).to_owned() } else { base.hostname.clone() },
        redirect_uri: Some(redirect.clone()),
        port_fallback: false,
        manual_only: callback.manual_only || !loopback,
        native_scheme: callback.native_scheme,
    })
}

/// `URLSearchParams.set`: replace in place, else append.
fn set(params: &mut Vec<(String, String)>, key: &str, value: String) {
    match params.iter_mut().find(|(name, _)| name == key) {
        Some(slot) => slot.1 = value,
        None => params.push((key.to_owned(), value)),
    }
}

fn state_mode(rule: &OAuthCodeLogin) -> StateMode {
    match rule.state.as_str() {
        "none" => StateMode::None,
        "uuid" => StateMode::Uuid,
        _ => StateMode::Hex,
    }
}

/// Run `rule` for `cx.provider`.
pub(crate) fn login_with_rule(cx: &LoginContext<'_>, rule: &OAuthCodeLogin) -> anyhow::Result<OAuthCredentials> {
    let provider = cx.provider.id.as_str();
    let env = cx.env;
    let optional = |value: Option<&crate::catalog::spec::AuthValue>| -> anyhow::Result<Option<String>> {
        value.map(|value| hooks::resolve(value, env)).transpose()
    };
    let client_id = optional(rule.client_id.as_ref())?.filter(|id| !id.is_empty());
    let client_secret = optional(rule.client_secret.as_ref())?.filter(|secret| !secret.is_empty());
    let base = optional(rule.base_url.as_ref())?.map(|base| base.trim_end_matches('/').to_owned());
    let auth = optional(rule.auth_url.as_ref())?.map(|auth| auth.trim_end_matches('/').to_owned());
    let authorize_url = hooks::resolve(&rule.authorize_url, env)?;
    let token_url = hooks::resolve(&rule.token.url, env)?;
    let callback = callback_spec(&rule.callback, env)?;
    let pkce = rule.pkce.then(Pkce::new);
    let scope = (!rule.scopes.is_empty()).then(|| rule.scopes.join(&rule.scope_separator));
    let instructions = rule.instructions.clone().unwrap_or_else(|| {
        "Complete the sign-in in your browser. If it can't reach this machine, paste the final redirect URL or the code here.".to_owned()
    });

    run_callback_flow(
        &callback,
        state_mode(rule),
        cx.ui,
        |state, redirect_uri| {
            let challenge = pkce.as_ref().map(|pkce| pkce.challenge.as_str());
            let vars: [(&str, Option<&str>); 7] = [
                ("client_id", client_id.as_deref()),
                ("redirect_uri", Some(redirect_uri)),
                ("scope", scope.as_deref()),
                ("state", Some(state)),
                ("code_challenge", challenge),
                ("base", base.as_deref()),
                ("auth", auth.as_deref()),
            ];
            let mut params: Vec<(String, String)> = Vec::new();
            if rule.standard_authorize_params {
                if let Some(client_id) = &client_id {
                    set(&mut params, "client_id", client_id.clone());
                }
                set(&mut params, "response_type", "code".to_owned());
                set(&mut params, "redirect_uri", redirect_uri.to_owned());
                if let Some(scope) = &scope {
                    set(&mut params, "scope", scope.clone());
                }
                if let Some(challenge) = challenge {
                    set(&mut params, "code_challenge", challenge.to_owned());
                    set(&mut params, "code_challenge_method", "S256".to_owned());
                }
                if !state.is_empty() {
                    set(&mut params, "state", state.to_owned());
                }
            }
            for (key, value) in &rule.authorize_params {
                set(&mut params, key, common::template(value, &vars));
            }
            let query = super::oauth::form_encode(params.iter().map(|(key, value)| (key.as_str(), value.as_str())));
            Ok((format!("{}?{query}", common::template(&authorize_url, &vars)), instructions.clone()))
        },
        |code, state, redirect_uri| {
            if let Some(paste) = &rule.paste_key
                && code.starts_with(&paste.prefix)
            {
                // A pasted API key instead of a code: check it, keep it.
                cx.ui.progress("Validating API key...");
                hooks::support::validate_models(&cx.provider.name, code, &paste.validate_url)?;
                return Ok(OAuthCredentials { access: code.to_owned(), expires: common::NEVER_EXPIRES, ..Default::default() });
            }
            // Providers may echo `code#state`; the fragment wins.
            let (code, state) = match code.split_once('#') {
                Some((code, fragment)) => (code, if fragment.is_empty() { state } else { fragment }),
                None => (code, state),
            };
            let verifier = pkce.as_ref().map(|pkce| pkce.verifier.as_str());
            let vars: [(&str, Option<&str>); 8] = [
                ("code", Some(code)),
                ("state", Some(state)),
                ("redirect_uri", Some(redirect_uri)),
                ("code_verifier", verifier),
                ("client_id", client_id.as_deref()),
                ("client_secret", client_secret.as_deref()),
                ("base", base.as_deref()),
                ("auth", auth.as_deref()),
            ];
            let standard: [(&str, Option<&str>); 6] = [
                ("grant_type", Some("authorization_code")),
                ("client_id", client_id.as_deref()),
                ("client_secret", client_secret.as_deref()),
                ("code", Some(code)),
                ("redirect_uri", Some(redirect_uri)),
                ("code_verifier", verifier),
            ];
            let response = common::post_request(provider, &token_url, &rule.token, &standard, &vars, &[], RequestKind::Exchange)?;
            let mut credentials = common::map_credentials(&rule.credential, &response.body, provider, None)?;
            if let Some(userinfo) = &rule.userinfo {
                let userinfo = crate::catalog::spec::Userinfo { url: common::template(&userinfo.url, &vars), ..userinfo.clone() };
                credentials = common::apply_userinfo(Some(&userinfo), credentials, &[]);
            }
            if let Some(hook) = &rule.after_exchange {
                hooks::after_exchange(hook)?(&mut credentials, &response.body, Phase::Login, None)?;
            }
            Ok(credentials)
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::{
        auth::hooks::support::test_support::{Reply, ScriptUi, browser, serve},
        catalog::spec::{self, ProviderSpec},
    };

    /// The catalog's rule for `id`, with its URLs moved to `server`.
    fn rule(id: &str, server: &str, from: &str) -> (ProviderSpec, OAuthCodeLogin) {
        let provider = spec::provider(id).unwrap_or_else(|| panic!("{id} is in the catalog")).clone();
        let Some(Login::OauthCode(rule)) = provider.auth.iter().find(|login| matches!(login, Login::OauthCode(_))).cloned() else {
            panic!("{id} has an oauth-code login");
        };
        let json = serde_json::to_string(&rule).unwrap().replace(from, server);
        (provider, serde_json::from_str(&json).unwrap())
    }

    fn run(provider: &ProviderSpec, rule: &OAuthCodeLogin, ui: &ScriptUi, env: Env<'_>) -> anyhow::Result<OAuthCredentials> {
        login_with_rule(&LoginContext { provider, ui, env }, rule)
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn openrouter_returns_its_key() {
        let (server, seen) = serve(|request| {
            assert_eq!(request.path, "/api/v1/auth/keys");
            let body = request.json();
            assert_eq!(body["code"], "or-code");
            assert_eq!(body["code_challenge_method"], "S256");
            assert!(body["code_verifier"].as_str().is_some_and(|verifier| verifier.len() == 128));
            assert!(body.get("grant_type").is_none(), "standard=#false");
            Reply::json(200, json!({"key": "sk-or-v1-minted"}))
        });
        let (provider, mut rule) = rule("openrouter", &server, "https://openrouter.ai");
        rule.callback.port = free_port();
        let mut ui = ScriptUi::default();
        ui.paste_waits = true;
        ui.on_open = Some(browser("or-code", |query| {
            let keys: Vec<&str> = query.iter().map(|(key, _)| key.as_str()).collect();
            assert_eq!(keys, ["callback_url", "code_challenge", "code_challenge_method"], "no client, no state");
        }));
        let credentials = run(&provider, &rule, &ui, &|_| None).unwrap();
        assert_eq!(credentials.access, "sk-or-v1-minted");
        assert_eq!(credentials.expires, common::NEVER_EXPIRES);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(provider.result.as_deref(), Some("api-key"));
    }

    #[test]
    fn openrouter_takes_a_pasted_key() {
        let (server, seen) = serve(|request| {
            assert_eq!(request.path, "/api/v1/auth/key");
            assert_eq!(request.header("authorization"), Some("Bearer sk-or-pasted"));
            Reply::json(200, json!({"data": {"label": "k"}}))
        });
        let (provider, mut rule) = rule("openrouter", &server, "https://openrouter.ai");
        rule.callback.port = free_port();
        let ui = ScriptUi::new(&["sk-or-pasted"]);
        assert_eq!(run(&provider, &rule, &ui, &|_| None).unwrap().access, "sk-or-pasted");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// Z.AI: no PKCE, the `zcode://` redirect pasted back (or relayed), the
    /// JSON exchange, then the business API mints the durable key.
    #[test]
    fn zai_signs_in_without_pkce_and_mints_a_key() {
        let state_seen = Arc::new(Mutex::new(String::new()));
        let (server, seen) = serve(|request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/v1/oauth/token") => {
                let body = request.json();
                assert_eq!(body["provider"], "zai");
                assert_eq!(body["code"], "zc");
                assert_eq!(body["redirect_uri"], "zcode://zai-auth/callback");
                assert!(body.get("code_verifier").is_none() && body.get("grant_type").is_none());
                Reply::json(
                    200,
                    json!({"code": 0, "data": {"zai": {"access_token": "short"}, "user": {"email": "z@example.com", "id": 42}}}),
                )
            }
            ("POST", "/api/auth/z/login") => Reply::json(200, json!({"code": 200, "data": {"access_token": "biz"}})),
            ("GET", "/api/biz/customer/getCustomerInfo") => Reply::json(
                200,
                json!({"code": 200, "data": {"organizations": [{"organizationId": "o", "projects": [{"projectId": "p"}]}]}}),
            ),
            ("GET", "/api/biz/v1/organization/o/projects/p/api_keys") => Reply::json(200, json!({"code": 200, "data": []})),
            ("POST", "/api/biz/v1/organization/o/projects/p/api_keys") => Reply::json(200, json!({"code": 200, "data": {"apiKey": "id1"}})),
            ("GET", "/api/biz/v1/organization/o/projects/p/api_keys/copy/id1") => {
                Reply::json(200, json!({"code": 200, "data": {"secretKey": "sec"}}))
            }
            other => panic!("unexpected {other:?}"),
        });
        let (provider, mut rule) = rule("zai-coding-plan", &server, "https://zcode.z.ai");
        assert!(!rule.pkce && rule.callback.manual_only && rule.callback.native_scheme);
        assert_eq!(rule.after_exchange.as_deref(), Some("zai-mint-key"));
        assert_eq!(provider.credential_provider(), "zai");
        // The business API lives on api.z.ai; ZAI_BIZ_BASE points it here.
        // (Process env: the mint hook reads it there.)
        // SAFETY: tests in this binary don't read these variables elsewhere.
        unsafe {
            std::env::set_var("ZAI_BIZ_BASE", &server);
            std::env::set_var("ZAI_BUSINESS_LOGIN_URL", format!("{server}/api/auth/z/login"));
        }
        // The test must not take over the machine's real zcode:// handler
        // (scheme.rs tests that on a throwaway scheme): paste only.
        rule.callback.native_scheme = false;
        let env = |_: &str| None;
        let state = state_seen.clone();
        let mut ui = ScriptUi::default();
        ui.on_open = Some(Box::new(move |url: &str| {
            let query = crate::auth::oauth::parse_query(url.split_once('?').unwrap().1);
            let get = |key: &str| query.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone());
            assert!(url.starts_with("https://chat.z.ai/api/oauth/authorize?"));
            assert_eq!(get("client_id").as_deref(), Some("client_P8X5CMWmlaRO9gyO-KSqtg"));
            assert_eq!(get("redirect_uri").as_deref(), Some("zcode://zai-auth/callback"));
            assert_eq!(get("code_challenge"), None, "no PKCE");
            *state.lock().unwrap() = get("state").unwrap();
        }));
        // The paste prompt answers with the zcode:// URL the browser shows.
        let answer = Arc::new(Mutex::new(None));
        struct Paste<'a> {
            inner: &'a ScriptUi,
            state: Arc<Mutex<String>>,
            answer: Arc<Mutex<Option<String>>>,
        }
        impl crate::auth::LoginUi for Paste<'_> {
            fn open_url(&self, url: &str) {
                self.inner.open_url(url);
            }
            fn prompt_paste(&self, _: &str) -> Option<String> {
                let state = self.state.lock().unwrap().clone();
                let url = format!("zcode://zai-auth/callback?code=zc&state={state}");
                *self.answer.lock().unwrap() = Some(url.clone());
                Some(url)
            }
        }
        let paste = Paste { inner: &ui, state: state_seen, answer: answer.clone() };
        let credentials = login_with_rule(&LoginContext { provider: &provider, ui: &paste, env: &env }, &rule).unwrap();
        unsafe {
            std::env::remove_var("ZAI_BIZ_BASE");
            std::env::remove_var("ZAI_BUSINESS_LOGIN_URL");
        }
        assert_eq!(credentials.access, "id1.sec");
        assert_eq!(credentials.email.as_deref(), Some("z@example.com"));
        assert_eq!(credentials.account_id.as_deref(), Some("42"));
        assert_eq!(credentials.expires, common::NEVER_EXPIRES);
        assert!(answer.lock().unwrap().is_some());
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[test]
    fn devin_uses_a_uuid_state_on_127_0_0_1() {
        let jwt = crate::auth::openai_codex::test_jwt(&json!({"exp": 2_000_000_000}));
        let token = jwt.clone();
        let (server, _) = serve(move |request| {
            assert_eq!(request.path, "/auth/cli/token");
            assert_eq!(request.header("accept"), Some("application/json"));
            let body = request.json();
            assert_eq!(body["code"], "dv");
            assert!(body["code_verifier"].is_string());
            Reply::json(200, json!({"token": token}))
        });
        let (provider, mut rule) = rule("devin", &server, "https://api.devin.ai");
        rule.callback.port = free_port();
        let mut ui = ScriptUi::default();
        ui.paste_waits = true;
        ui.on_open = Some(browser("dv", |query| {
            let get = |key: &str| query.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone()).unwrap();
            assert_eq!(get("state").len(), 36);
            assert_eq!(get("prompt"), "select_account");
            assert!(get("redirect_uri").starts_with("http://127.0.0.1:"));
        }));
        let credentials = run(&provider, &rule, &ui, &|_| None).unwrap();
        assert_eq!(credentials.access, jwt);
        // The JWT's exp minus the rule's five-minute skew.
        assert_eq!(credentials.expires, 2_000_000_000_000 - 300_000);
        // The rule's literal API endpoint (moved to the test server with the rest).
        assert_eq!(credentials.extra.get("apiEndpoint").and_then(|value| value.as_str()), Some(server.as_str()));
    }

    #[test]
    fn chatgpt_presents_the_codex_cli_originator() {
        let (server, _) = serve(|request| {
            assert_eq!(request.path, "/oauth/token");
            assert_eq!(request.form("code").as_deref(), Some("cx"));
            Reply::json(200, json!({"access_token": "a", "refresh_token": "r", "expires_in": 60}))
        });
        let (provider, mut rule) = rule("openai-codex", &server, "https://auth.openai.com");
        // Off OpenAI's fixed port, so the test runs beside a real login.
        rule.callback.port = free_port();
        rule.callback.redirect_uri = None;
        rule.after_exchange = None; // the profile hook is covered in auth::openai_codex
        let mut ui = ScriptUi::default();
        ui.paste_waits = true;
        ui.on_open = Some(browser("cx", |query| {
            let get = |key: &str| query.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str());
            assert_eq!(get("originator"), Some(crate::auth::openai_codex::ORIGINATOR));
            assert_eq!(get("codex_cli_simplified_flow"), Some("true"));
        }));
        assert_eq!(run(&provider, &rule, &ui, &|_| None).unwrap().access, "a");
        assert!(ui.opened.lock().unwrap()[0].contains("originator=codex_cli_rs"));
    }

    #[test]
    fn gitlab_duo_on_8080_with_env_overrides() {
        let (server, _) = serve(|request| {
            assert_eq!(request.path, "/oauth/token");
            assert_eq!(request.form("grant_type").as_deref(), Some("authorization_code"));
            assert_eq!(request.form("client_id").as_deref(), Some("my-app"));
            assert!(request.form("code_verifier").is_some());
            Reply::json(200, json!({"access_token": "gl-a", "refresh_token": "gl-r", "expires_in": 7200, "created_at": 1_700_000_000}))
        });
        let (provider, mut rule) = rule("gitlab-duo", &server, "https://gitlab.com");
        assert_eq!(rule.callback.port, 8080);
        let port = free_port();
        let env = move |name: &str| match name {
            "GITLAB_CLIENT_ID" => Some("my-app".to_owned()),
            "GITLAB_REDIRECT_URI" => Some(format!("http://127.0.0.1:{port}/cb")),
            _ => None,
        };
        let spec = callback_spec(&rule.callback, &env).unwrap();
        assert_eq!((spec.port, spec.path.as_str(), spec.hostname.as_str(), spec.port_fallback), (port, "/cb", "127.0.0.1", false));
        rule.after_exchange = None; // the cache-clear hook is covered in hooks::gitlab_duo
        let mut ui = ScriptUi::default();
        ui.paste_waits = true;
        ui.on_open = Some(browser("gl", |query| {
            assert!(query.iter().any(|(key, value)| key == "scope" && value == "api"));
        }));
        let credentials = run(&provider, &rule, &ui, &env).unwrap();
        assert_eq!((credentials.access.as_str(), credentials.refresh.as_str()), ("gl-a", "gl-r"));
        // created_at + expires_in − 5 min skew.
        assert_eq!(credentials.expires, (1_700_000_000 + 7200) * 1000 - 300_000);
    }

    #[test]
    fn gitlab_vscode_variant_is_paste_only() {
        let (server, _) = serve(|request| {
            assert_eq!(request.form("redirect_uri").as_deref(), Some("vscode://gitlab.gitlab-workflow/authentication"));
            Reply::json(200, json!({"access_token": "a", "refresh_token": "r", "expires_in": 60}))
        });
        let (provider, rule) = rule("gitlab-duo-agent", &server, "https://gitlab.com");
        let spec = callback_spec(&rule.callback, &|_| None).unwrap();
        assert!(spec.manual_only && !spec.native_scheme);
        let ui = ScriptUi::new(&["vscode://gitlab.gitlab-workflow/authentication?code=vs-code"]);
        let credentials = run(&provider, &rule, &ui, &|_| None).unwrap();
        assert_eq!(credentials.access, "a");
        assert!(ui.messages()[0].contains("vscode://"), "the rule's instructions go with the paste prompt");
    }

    #[test]
    fn redirect_overrides_are_checked() {
        let callback = Callback {
            port: 8080,
            path: "/callback".into(),
            hostname: "localhost".into(),
            redirect_uri: Some(crate::catalog::spec::AuthValue { env: vec!["R".into()], ..Default::default() }),
            ..Default::default()
        };
        let with = |value: &'static str| move |name: &str| (name == "R").then(|| value.to_owned());
        assert!(callback_spec(&callback, &with("ftp://x")).is_err());
        assert!(callback_spec(&callback, &with("https://localhost:1/cb")).is_err());
        let remote = callback_spec(&callback, &with("https://example.com/cb")).unwrap();
        assert!(remote.manual_only && remote.port == 0);
        let plain = callback_spec(&callback, &|_| None).unwrap();
        assert_eq!((plain.port, plain.redirect_uri), (8080, None));
    }
}
