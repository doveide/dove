//! Google Cloud Code Assist logins: Gemini CLI (`google-gemini-cli`) and
//! Antigravity (`google-antigravity`). Both are Google's authorization-code
//! flow with their desktop clients (the catalog's `oauth-code` rows); after
//! the exchange the `google-gemini-cli-project` /
//! `google-antigravity-project` hook finds (or provisions) the account's
//! Cloud Code Assist project, which every request names. A refresh keeps
//! the stored project.
//!
//! Gemini CLI: `loadCodeAssist`; with no current tier, `onboardUser` on the
//! default tier and its long-running operation polled every 5 s, at most
//! 24 times. Workspace accounts need `GOOGLE_CLOUD_PROJECT` (or
//! `GOOGLE_CLOUD_PROJECT_ID`). A VPC Service Controls refusal
//! (`SECURITY_POLICY_VIOLATED`) is the standard tier.
//!
//! Antigravity: `loadCodeAssist` (again with the project when no paid tier
//! shows), free-tier eligibility, `onboardUser` polled every second for at
//! most 30 s, then `loadCodeAssist` for the project.

use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde_json::{Value, json};

use crate::{
    auth::oauth::{OAuthCredentials, Phase},
    providers::code_assist::{self, ANTIGRAVITY, ANTIGRAVITY_DAILY_ENDPOINT, DEFAULT_ENDPOINT, GEMINI_CLI, GEMINI_CLI_CLIENT_METADATA},
};

/// Every provisioning request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const GEMINI_POLL_INTERVAL: Duration = Duration::from_secs(5);
const GEMINI_POLL_ATTEMPTS: u32 = 24;
const ANTIGRAVITY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const ANTIGRAVITY_ONBOARD_TIMEOUT: Duration = Duration::from_secs(30);
const TIER_FREE: &str = "free-tier";
const TIER_LEGACY: &str = "legacy-tier";
const TIER_STANDARD: &str = "standard-tier";
const WORKSPACE_PROJECT_HELP: &str = "This account requires setting the GOOGLE_CLOUD_PROJECT or GOOGLE_CLOUD_PROJECT_ID environment variable. See https://goo.gle/gemini-cli-auth-docs#workspace-gca";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Login {
    GeminiCli,
    Antigravity,
}

/// Where a login's project is found; tests point it at a fake.
#[derive(Clone, Debug)]
pub(crate) struct ProjectHook {
    pub login: Login,
    /// Cloud Code Assist origin (`…/v1internal:loadCodeAssist`).
    pub endpoint: String,
    pub poll_interval: Duration,
}

impl ProjectHook {
    fn new(login: Login) -> Self {
        let (endpoint, poll_interval) = match login {
            Login::GeminiCli => (DEFAULT_ENDPOINT, GEMINI_POLL_INTERVAL),
            Login::Antigravity => (ANTIGRAVITY_DAILY_ENDPOINT, ANTIGRAVITY_POLL_INTERVAL),
        };
        Self { login, endpoint: endpoint.to_owned(), poll_interval }
    }

    fn provider(&self) -> &'static str {
        match self.login {
            Login::GeminiCli => GEMINI_CLI,
            Login::Antigravity => ANTIGRAVITY,
        }
    }
}

/// The `google-gemini-cli-project` after-exchange / after-refresh hook.
pub(crate) fn gemini_cli_project(
    credentials: &mut OAuthCredentials,
    body: &Value,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    project_hook(&ProjectHook::new(Login::GeminiCli), credentials, body, phase, stored)
}

/// The `google-antigravity-project` after-exchange / after-refresh hook.
pub(crate) fn antigravity_project(
    credentials: &mut OAuthCredentials,
    body: &Value,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    project_hook(&ProjectHook::new(Login::Antigravity), credentials, body, phase, stored)
}

/// At login, the account's project (the engine has read the email from
/// userinfo already); on refresh the stored project carries over.
fn project_hook(
    hook: &ProjectHook,
    credentials: &mut OAuthCredentials,
    body: &Value,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    if phase == Phase::Refresh {
        let project = stored.and_then(|stored| stored.project_id.clone()).filter(|project| !project.is_empty());
        let Some(project) = project.or_else(|| credentials.project_id.clone()) else {
            bail!("the {} login has no Cloud project; sign in again", hook.provider());
        };
        credentials.project_id = Some(project);
        return Ok(());
    }
    if body["refresh_token"].as_str().is_none_or(str::is_empty) {
        bail!("No refresh token received. Please try again.");
    }
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let project = match hook.login {
        Login::GeminiCli => discover_gemini_cli(hook, &credentials.access, &env),
        Login::Antigravity => discover_antigravity(hook, &credentials.access),
    };
    let project = project.map_err(|error| match code_assist::validation_url(&format!("{error:#}")) {
        Some(url) => anyhow::anyhow!(code_assist::validation_message(&url, "sign in again", credentials.email.as_deref())),
        None => error,
    })?;
    credentials.project_id = Some(project);
    Ok(())
}

/// A JSON client for the provisioning calls.
struct Client {
    agent: ureq::Agent,
    headers: Vec<(String, String)>,
}

struct Reply {
    status: u16,
    text: String,
}

impl Reply {
    fn ok_json(&self) -> anyhow::Result<Value> {
        serde_json::from_str(&self.text).context("Cloud Code Assist sent an unreadable reply")
    }
}

impl Client {
    fn new(headers: Vec<(String, String)>) -> Self {
        let agent = ureq::Agent::config_builder().timeout_global(Some(REQUEST_TIMEOUT)).http_status_as_error(false).build().into();
        Self { agent, headers }
    }

    fn get(&self, url: &str) -> anyhow::Result<Reply> {
        let mut request = self.agent.get(url);
        for (name, value) in &self.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        Self::reply(request.call(), url)
    }

    fn post(&self, url: &str, body: &Value) -> anyhow::Result<Reply> {
        let mut request = self.agent.post(url);
        for (name, value) in &self.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        Self::reply(request.send(body.to_string()), url)
    }

    fn reply(result: Result<ureq::http::Response<ureq::Body>, ureq::Error>, url: &str) -> anyhow::Result<Reply> {
        let mut response = result.with_context(|| format!("requesting {}", url.split('?').next().unwrap_or(url)))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        Ok(Reply { status, text })
    }
}

fn excerpt(text: &str) -> String {
    text.trim().chars().take(500).collect()
}

// ----- Gemini CLI ------------------------------------------------------------

fn gemini_cli_headers(access: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".into(), format!("Bearer {access}")),
        ("Content-Type".into(), "application/json".into()),
        ("User-Agent".into(), code_assist::gemini_cli_user_agent("gemini-3.1-pro-preview")),
        ("Client-Metadata".into(), GEMINI_CLI_CLIENT_METADATA.into()),
    ]
}

/// Find (or provision) the Gemini CLI project.
fn discover_gemini_cli(hook: &ProjectHook, access: &str, env: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    let env_project = env("GOOGLE_CLOUD_PROJECT").or_else(|| env("GOOGLE_CLOUD_PROJECT_ID"));
    let client = Client::new(gemini_cli_headers(access));
    let base = hook.endpoint.trim_end_matches('/');
    let metadata = json!({ "ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" });
    let mut load_body = json!({ "metadata": metadata.clone() });
    if let Some(project) = &env_project {
        load_body["cloudaicompanionProject"] = json!(project);
        load_body["metadata"]["duetProject"] = json!(project);
    }
    let load = client.post(&format!("{base}/v1internal:loadCodeAssist"), &load_body)?;
    let data = if (200..300).contains(&load.status) {
        load.ok_json()?
    } else if is_vpc_sc_affected(&load.text) {
        json!({ "currentTier": { "id": TIER_STANDARD } })
    } else {
        bail!("loadCodeAssist failed: {} {}", load.status, excerpt(&load.text));
    };

    if !data["currentTier"].is_null() {
        if let Some(project) = data["cloudaicompanionProject"].as_str().filter(|project| !project.is_empty()) {
            return Ok(project.to_owned());
        }
        return env_project.ok_or_else(|| anyhow::anyhow!(WORKSPACE_PROJECT_HELP));
    }

    let tier = default_tier(&data["allowedTiers"]);
    if tier != TIER_FREE && env_project.is_none() {
        bail!(WORKSPACE_PROJECT_HELP);
    }
    let mut onboard = json!({ "tierId": tier, "metadata": metadata });
    if tier != TIER_FREE
        && let Some(project) = &env_project
    {
        onboard["cloudaicompanionProject"] = json!(project);
        onboard["metadata"]["duetProject"] = json!(project);
    }
    let reply = client.post(&format!("{base}/v1internal:onboardUser"), &onboard)?;
    if !(200..300).contains(&reply.status) {
        bail!("onboardUser failed: {} {}", reply.status, excerpt(&reply.text));
    }
    let mut operation = reply.ok_json()?;
    if operation["done"] != true
        && let Some(name) = operation["name"].as_str().filter(|name| !name.is_empty()).map(str::to_owned)
    {
        operation = poll_operation(&client, base, &name, hook.poll_interval)?;
    }
    if let Some(project) = operation["response"]["cloudaicompanionProject"]["id"].as_str().filter(|id| !id.is_empty()) {
        return Ok(project.to_owned());
    }
    env_project.ok_or_else(|| {
        anyhow::anyhow!(
            "Could not discover or provision a Google Cloud project. Try setting the GOOGLE_CLOUD_PROJECT or GOOGLE_CLOUD_PROJECT_ID environment variable. See https://goo.gle/gemini-cli-auth-docs#workspace-gca"
        )
    })
}

/// The default allowed tier, else `legacy-tier`.
fn default_tier(allowed: &Value) -> String {
    allowed
        .as_array()
        .and_then(|tiers| tiers.iter().find(|tier| tier["isDefault"] == true))
        .and_then(|tier| tier["id"].as_str())
        .unwrap_or(TIER_LEGACY)
        .to_owned()
}

/// A VPC Service Controls refusal: the account works on the standard tier.
fn is_vpc_sc_affected(body: &str) -> bool {
    serde_json::from_str::<Value>(body).ok().is_some_and(|payload| {
        payload["error"]["details"]
            .as_array()
            .is_some_and(|details| details.iter().any(|detail| detail["reason"] == "SECURITY_POLICY_VIOLATED"))
    })
}

/// Poll a long-running operation until `done` ([`GEMINI_POLL_ATTEMPTS`]).
fn poll_operation(client: &Client, base: &str, name: &str, interval: Duration) -> anyhow::Result<Value> {
    for attempt in 0..GEMINI_POLL_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(interval);
        }
        let reply = client.get(&format!("{base}/v1internal/{name}"))?;
        if !(200..300).contains(&reply.status) {
            bail!("Failed to poll operation: {} {}", reply.status, excerpt(&reply.text));
        }
        let operation = reply.ok_json()?;
        if operation["done"] == true {
            return Ok(operation);
        }
    }
    bail!("Project provisioning did not complete after {GEMINI_POLL_ATTEMPTS} attempts")
}

// ----- Antigravity -------------------------------------------------------------

fn antigravity_headers(access: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".into(), format!("Bearer {access}")),
        ("Content-Type".into(), "application/json".into()),
        ("User-Agent".into(), code_assist::default_antigravity_user_agent()),
    ]
}

/// Find (or provision) the Antigravity project.
fn discover_antigravity(hook: &ProjectHook, access: &str) -> anyhow::Result<String> {
    let client = Client::new(antigravity_headers(access));
    let base = hook.endpoint.trim_end_matches('/');
    let initial = antigravity_load(&client, base)?;
    assert_free_tier_eligible(&initial)?;
    if initial["currentTier"].is_null() {
        antigravity_onboard(&client, base, hook.poll_interval)?;
    }
    let refreshed = antigravity_load(&client, base)?;
    refreshed["cloudaicompanionProject"]
        .as_str()
        .filter(|project| !project.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("loadCodeAssist did not return a cloudaicompanionProject"))
}

fn antigravity_request(client: &Client, label: &str, url: &str, body: Option<&Value>) -> anyhow::Result<Value> {
    let reply = match body {
        Some(body) => client.post(url, body)?,
        None => client.get(url)?,
    };
    if reply.status != 200 {
        bail!("{label} failed: {} {}", reply.status, excerpt(&reply.text));
    }
    let value = reply.ok_json()?;
    anyhow::ensure!(value.is_object(), "failed to unmarshal {label} response");
    Ok(value)
}

/// `loadCodeAssist`, asked again with the project when no paid tier shows.
fn antigravity_load(client: &Client, base: &str) -> anyhow::Result<Value> {
    let url = format!("{base}/v1internal:loadCodeAssist");
    let metadata = json!({ "ideType": "ANTIGRAVITY" });
    let payload = antigravity_request(client, "loadCodeAssist", &url, Some(&json!({ "metadata": metadata.clone() })))?;
    match payload["cloudaicompanionProject"].as_str().filter(|project| !project.is_empty()) {
        Some(project) if payload["paidTier"].is_null() => {
            let body = json!({ "cloudaicompanionProject": project, "metadata": metadata });
            antigravity_request(client, "loadCodeAssist", &url, Some(&body))
        }
        _ => Ok(payload),
    }
}

/// Fails with Google's reason when the free tier is not allowed and an
/// ineligibility names it.
fn assert_free_tier_eligible(payload: &Value) -> anyhow::Result<()> {
    let allowed = payload["allowedTiers"].as_array().is_some_and(|tiers| tiers.iter().any(|tier| tier["id"] == TIER_FREE));
    if allowed {
        return Ok(());
    }
    let ineligible = payload["ineligibleTiers"].as_array().and_then(|tiers| tiers.iter().find(|tier| tier["tierId"] == TIER_FREE));
    let Some(reason) = ineligible.and_then(|tier| tier["reasonMessage"].as_str()).filter(|reason| !reason.is_empty()) else {
        return Ok(());
    };
    let validation = ineligible
        .and_then(|tier| tier["validationUrl"].as_str())
        .filter(|url| !url.is_empty())
        .map(|url| format!("\n{url}"))
        .unwrap_or_default();
    bail!("{reason}{validation}")
}

/// `onboardUser` on the free tier, polled until done within 30 s.
fn antigravity_onboard(client: &Client, base: &str, interval: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + ANTIGRAVITY_ONBOARD_TIMEOUT;
    let body = json!({ "tierId": TIER_FREE, "metadata": { "ideType": "ANTIGRAVITY" } });
    let mut operation = antigravity_request(client, "onboardUser", &format!("{base}/v1internal:onboardUser"), Some(&body))?;
    loop {
        if operation["done"] == true {
            if let Some(error) = operation.get("error").filter(|error| !error.is_null()) {
                let detail = match (error["code"].as_i64(), error["message"].as_str()) {
                    (Some(code), Some(message)) => format!("{code}: {message}"),
                    (None, Some(message)) => message.to_owned(),
                    _ => error.to_string(),
                };
                bail!("OnboardUser operation failed: {detail}");
            }
            anyhow::ensure!(operation["response"].is_object(), "failed to unmarshal OnboardUserResponse");
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("onboardUser timed out after {}ms", ANTIGRAVITY_ONBOARD_TIMEOUT.as_millis());
        }
        std::thread::sleep(interval.min(remaining));
        let name = operation["name"].as_str().filter(|name| !name.is_empty()).map(str::to_owned);
        let Some(name) = name else { bail!("onboardUser returned an operation without a name") };
        operation = antigravity_request(client, "onboardUser operation", &format!("{base}/v1internal/{name}"), None)?;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    use super::*;
    use crate::{
        auth::hooks,
        catalog::spec::{self, Login as SpecLogin},
    };

    #[derive(Clone, Debug)]
    struct Request {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Request {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
        }

        fn json(&self) -> Value {
            serde_json::from_str(&self.body).unwrap_or(Value::Null)
        }
    }

    type Log = Arc<Mutex<Vec<Request>>>;

    /// A fake Google: token, userinfo and Cloud Code Assist endpoints.
    fn server(handler: impl Fn(&Request) -> (u16, String) + Send + 'static) -> (String, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log: Log = Arc::default();
        let seen = Arc::clone(&log);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut headers = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                        headers.push((name.trim().to_owned(), value.trim().to_owned()));
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut words = line.split_whitespace();
                let request = Request {
                    method: words.next().unwrap_or_default().to_owned(),
                    path: words.next().unwrap_or("/").to_owned(),
                    headers,
                    body: String::from_utf8(body).unwrap(),
                };
                let (status, reply) = handler(&request);
                seen.lock().unwrap().push(request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, log)
    }

    fn hook(login: Login, base: &str) -> ProjectHook {
        ProjectHook { login, endpoint: base.to_owned(), poll_interval: Duration::from_millis(5) }
    }

    #[test]
    fn catalog_rows_name_omps_clients_ports_hooks_and_the_antigravity_warning() {
        for (id, port, hook_name, scopes) in
            [(GEMINI_CLI, 8085, "google-gemini-cli-project", 3), (ANTIGRAVITY, 51121, "google-antigravity-project", 6)]
        {
            let provider = spec::provider(id).unwrap();
            assert_eq!(provider.api.as_deref(), Some("google-gemini-cli"));
            let SpecLogin::OauthCode(login) = &provider.auth[0] else { panic!("{id} signs in with oauth-code") };
            assert_eq!(login.callback.port, port);
            assert_eq!(login.callback.hostname, "127.0.0.1");
            assert_eq!(login.scopes.len(), scopes);
            assert_eq!(login.after_exchange.as_deref(), Some(hook_name));
            assert!(login.client_secret.is_some());
            assert!(hooks::after_exchange(hook_name).is_ok(), "{hook_name} is registered");
        }
        let warning = spec::provider(ANTIGRAVITY).unwrap().login_warning.as_deref().unwrap();
        assert!(warning.contains("suspended accounts") && warning.contains("#18341"), "{warning}");
        assert!(spec::provider(GEMINI_CLI).unwrap().login_warning.is_none());
    }

    #[test]
    fn gemini_cli_onboards_the_free_tier_polls_the_operation_and_refresh_keeps_the_project() {
        let polls = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&polls);
        let (base, log) = server(move |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1internal:loadCodeAssist") => {
                (200, json!({ "allowedTiers": [{ "id": "free-tier", "isDefault": true }, { "id": "standard-tier" }] }).to_string())
            }
            ("POST", "/v1internal:onboardUser") => (200, json!({ "name": "operations/op-1", "done": false }).to_string()),
            ("GET", "/v1internal/operations/op-1") => {
                let mut n = counter.lock().unwrap();
                *n += 1;
                if *n < 3 {
                    (200, json!({ "name": "operations/op-1", "done": false }).to_string())
                } else {
                    (200, json!({ "done": true, "response": { "cloudaicompanionProject": { "id": "free-proj-42" } } }).to_string())
                }
            }
            _ => (404, "{}".into()),
        });
        // What the oauth-code engine hands the hook after the exchange.
        let mut credentials = OAuthCredentials {
            access: "ya29.access".into(),
            refresh: "1//refresh".into(),
            email: Some("dev@example.com".into()),
            ..Default::default()
        };
        let token = json!({ "access_token": "ya29.access", "refresh_token": "1//refresh", "expires_in": 3599 });
        project_hook(&hook(Login::GeminiCli, &base), &mut credentials, &token, Phase::Login, None).unwrap();
        assert_eq!(credentials.project_id.as_deref(), Some("free-proj-42"));
        assert_eq!(*polls.lock().unwrap(), 3);
        let requests = log.lock().unwrap().clone();
        let load = requests.iter().find(|r| r.path == "/v1internal:loadCodeAssist").unwrap();
        assert_eq!(load.header("authorization"), Some("Bearer ya29.access"));
        assert_eq!(load.header("client-metadata"), Some(GEMINI_CLI_CLIENT_METADATA));
        assert!(load.header("user-agent").unwrap().starts_with("GeminiCLI/"));
        assert_eq!(load.json()["metadata"]["pluginType"], "GEMINI");
        let onboard = requests.iter().find(|r| r.path == "/v1internal:onboardUser").unwrap();
        assert_eq!(
            onboard.json(),
            json!({ "tierId": "free-tier", "metadata": { "ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" } })
        );

        // Refresh: the stored project carries over, nothing is provisioned.
        let before = log.lock().unwrap().len();
        let mut fresh = OAuthCredentials { access: "ya29.fresh".into(), ..Default::default() };
        gemini_cli_project(&mut fresh, &json!({ "access_token": "ya29.fresh" }), Phase::Refresh, Some(&credentials)).unwrap();
        assert_eq!(fresh.project_id.as_deref(), Some("free-proj-42"));
        assert_eq!(log.lock().unwrap().len(), before);
    }

    #[test]
    fn gemini_cli_existing_tier_workspace_env_and_vpc_sc_fallback() {
        let hook = |base: &str| hook(Login::GeminiCli, base);
        let no_env = |_: &str| None;
        // An onboarded account answers with its project.
        let (base, _) =
            server(|_| (200, json!({ "currentTier": { "id": "free-tier" }, "cloudaicompanionProject": "known-1" }).to_string()));
        assert_eq!(discover_gemini_cli(&hook(&base), "t", &no_env).unwrap(), "known-1");

        // A Workspace account on the standard tier without a project needs the env var.
        let (base, _) = server(|_| (200, json!({ "allowedTiers": [{ "id": "standard-tier", "isDefault": true }] }).to_string()));
        let error = discover_gemini_cli(&hook(&base), "t", &no_env).unwrap_err().to_string();
        assert!(error.contains("GOOGLE_CLOUD_PROJECT"), "{error}");

        // With GOOGLE_CLOUD_PROJECT_ID the standard tier onboards that project.
        let (base, log) = server(|request| match request.path.as_str() {
            "/v1internal:loadCodeAssist" => (200, json!({ "allowedTiers": [{ "id": "standard-tier", "isDefault": true }] }).to_string()),
            "/v1internal:onboardUser" => (200, json!({ "done": true, "response": {} }).to_string()),
            _ => (404, "{}".into()),
        });
        let env = |name: &str| (name == "GOOGLE_CLOUD_PROJECT_ID").then(|| "corp-proj".to_owned());
        assert_eq!(discover_gemini_cli(&hook(&base), "t", &env).unwrap(), "corp-proj");
        let requests = log.lock().unwrap().clone();
        assert_eq!(requests[0].json()["cloudaicompanionProject"], "corp-proj");
        assert_eq!(requests[0].json()["metadata"]["duetProject"], "corp-proj");
        assert_eq!(requests[1].json()["cloudaicompanionProject"], "corp-proj");
        assert_eq!(requests[1].json()["tierId"], "standard-tier");

        // VPC-SC: loadCodeAssist is refused; the standard tier with the env project.
        let (base, _) =
            server(|_| (403, json!({ "error": { "code": 403, "details": [{ "reason": "SECURITY_POLICY_VIOLATED" }] } }).to_string()));
        let env = |name: &str| (name == "GOOGLE_CLOUD_PROJECT").then(|| "vpc-proj".to_owned());
        assert_eq!(discover_gemini_cli(&hook(&base), "t", &env).unwrap(), "vpc-proj");
        // Any other refusal is an error.
        let (base, _) = server(|_| (500, r#"{"error":{"message":"boom"}}"#.into()));
        assert!(discover_gemini_cli(&hook(&base), "t", &no_env).unwrap_err().to_string().starts_with("loadCodeAssist failed: 500"));
    }

    #[test]
    fn antigravity_onboards_then_reloads_the_project() {
        let onboarded = Arc::new(Mutex::new(false));
        let state = Arc::clone(&onboarded);
        let (base, log) = server(move |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1internal:loadCodeAssist") => {
                if *state.lock().unwrap() {
                    (
                        200,
                        json!({ "currentTier": { "id": "free-tier" }, "paidTier": null, "cloudaicompanionProject": "ag-proj" }).to_string(),
                    )
                } else {
                    (200, json!({ "allowedTiers": [{ "id": "free-tier" }] }).to_string())
                }
            }
            ("POST", "/v1internal:onboardUser") => (200, json!({ "name": "operations/ag", "done": false }).to_string()),
            ("GET", "/v1internal/operations/ag") => {
                *state.lock().unwrap() = true;
                (200, json!({ "done": true, "response": { "@type": "type.googleapis.com/OnboardUserResponse" } }).to_string())
            }
            _ => (404, "{}".into()),
        });
        let mut credentials = OAuthCredentials { access: "ag-access".into(), refresh: "r".into(), ..Default::default() };
        let token = json!({ "access_token": "ag-access", "refresh_token": "r", "expires_in": 3599 });
        project_hook(&hook(Login::Antigravity, &base), &mut credentials, &token, Phase::Login, None).unwrap();
        assert_eq!(credentials.project_id.as_deref(), Some("ag-proj"));
        let requests = log.lock().unwrap().clone();
        let loads: Vec<&Request> = requests.iter().filter(|r| r.path == "/v1internal:loadCodeAssist").collect();
        // initial, then refreshed (and again with the project, since no paid tier).
        assert_eq!(loads.len(), 3);
        assert_eq!(loads[0].json(), json!({ "metadata": { "ideType": "ANTIGRAVITY" } }));
        assert_eq!(loads[2].json()["cloudaicompanionProject"], "ag-proj");
        assert!(loads[0].header("user-agent").unwrap().starts_with("antigravity/hub/"));
        assert!(loads[0].header("client-metadata").is_none());
        let onboard = requests.iter().find(|r| r.path == "/v1internal:onboardUser").unwrap();
        assert_eq!(onboard.json(), json!({ "tierId": "free-tier", "metadata": { "ideType": "ANTIGRAVITY" } }));
    }

    #[test]
    fn antigravity_ineligible_operation_errors_and_missing_refresh_token() {
        let hook = |base: &str| hook(Login::Antigravity, base);
        let (base, _) = server(|_| {
            let tiers = json!({ "ineligibleTiers": [{ "tierId": "free-tier", "reasonMessage": "Not available in your country", "validationUrl": "https://g.co/verify" }] });
            (200, tiers.to_string())
        });
        let error = discover_antigravity(&hook(&base), "t").unwrap_err().to_string();
        assert_eq!(error, "Not available in your country\nhttps://g.co/verify");

        let (base, _) = server(|request| match request.path.as_str() {
            "/v1internal:loadCodeAssist" => (200, json!({ "allowedTiers": [{ "id": "free-tier" }] }).to_string()),
            _ => (200, json!({ "done": true, "error": { "code": 7, "message": "denied" } }).to_string()),
        });
        let error = discover_antigravity(&hook(&base), "t").unwrap_err().to_string();
        assert_eq!(error, "OnboardUser operation failed: 7: denied");

        // A validation-required refusal becomes the verification hint.
        let body = r#"{"error":{"code":403,"details":[{"reason":"VALIDATION_REQUIRED","metadata":{"validation_url":"https://accounts.google.com/v"}}]}}"#;
        let (base, _) = server(move |_| (403, body.into()));
        let mut credentials = OAuthCredentials { access: "t".into(), email: Some("x@example.com".into()), ..Default::default() };
        let raw = json!({ "access_token": "t", "refresh_token": "r" });
        let error = project_hook(&hook(&base), &mut credentials, &raw, Phase::Login, None).unwrap_err().to_string();
        assert_eq!(
            error,
            "Account verification required for x@example.com. Visit https://accounts.google.com/v to continue, then sign in again."
        );

        let error = project_hook(&hook(&base), &mut credentials, &json!({ "access_token": "t" }), Phase::Login, None).unwrap_err();
        assert_eq!(error.to_string(), "No refresh token received. Please try again.");
        let error = project_hook(&hook(&base), &mut OAuthCredentials::default(), &json!({}), Phase::Refresh, None).unwrap_err();
        assert!(error.to_string().contains("sign in again"));
    }
}
