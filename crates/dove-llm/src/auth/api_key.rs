//! The `api-key` login engine: show where to get a key, ask for it, check it
//! with the provider's probe, hand it back to be stored.
//!
//! The three probes:
//!
//! - `chat-completions`: a one-token `POST {base}/chat/completions`
//!   (bearer); `tolerateModelDenied` accepts a 401 `invalid_model`.
//! - `anthropic-messages`: a one-token `POST {base}/v1/messages`
//!   (`x-api-key`).
//! - `models-endpoint`: `GET url` (bearer; `x-api-key` for Anthropic's and
//!   `x-goog-api-key` for Google's own hosts).
//!
//! An `optional` probe only rejects on an auth failure (401/403, or 401
//! alone with `trustForbidden`); anything else trusts the key.

use std::time::Duration;

use anyhow::{Context as _, bail};
use serde_json::json;

use super::{
    LoginOutcome, LoginPrompt,
    engine::Engine,
    hooks::{self, Env, LoginContext},
};
use crate::{
    catalog::spec::{ApiKeyLogin, Login, ProviderSpec, Validation},
    http::error_body_detail,
    types::Json,
};

/// How long a key check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const ANTHROPIC_VERSION: &str = "2023-06-01";

pub(crate) struct ApiKeyEngine;

impl Engine for ApiKeyEngine {
    fn login(&self, cx: &LoginContext<'_>, login: &Login) -> anyhow::Result<LoginOutcome> {
        let Login::ApiKey(rule) = login else { bail!("not an api-key login") };
        let label = cx.provider.name.as_str();
        if let Some(url) = &rule.auth_url {
            cx.ui.open_url(url);
        }
        let prompt = LoginPrompt {
            message: rule.prompt.clone(),
            placeholder: rule.placeholder.clone(),
            secret: true,
            allow_empty: rule.empty_fallback.is_some(),
        };
        let answer = cx.ui.prompt(&prompt).context("login cancelled")?;
        let Some(key) = normalize(rule, &answer)? else {
            return match &rule.empty_fallback {
                Some(fallback) => Ok(LoginOutcome::ApiKey(fallback.clone())),
                None => bail!("the {label} API key is empty"),
            };
        };
        if let Some(validate) = &rule.validate {
            cx.ui.progress(if optional(validate) { "Validating API key (optional)..." } else { "Validating API key..." });
            match run_validation(validate, label, &key, cx.env) {
                Ok(_) => {}
                Err(err) if trusts(validate, &err) => {
                    cx.ui.progress(&format!("Skipping {label} validation endpoint; continuing with provided API key."));
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(LoginOutcome::ApiKey(key))
    }
}

/// The pasted key, trimmed (and `Bearer ` stripped where the rule asks);
/// `None` when empty.
pub(crate) fn normalize(rule: &ApiKeyLogin, answer: &str) -> anyhow::Result<Option<String>> {
    let mut key = answer.trim();
    if rule.normalize.as_deref() == Some("strip-bearer") && !key.is_empty() {
        let lower = key.to_ascii_lowercase();
        if lower.starts_with("bearer") && key[6..].chars().next().is_none_or(char::is_whitespace) {
            key = key[6..].trim_start();
            anyhow::ensure!(!key.is_empty(), "the API key is empty after stripping the Bearer prefix");
        }
    }
    Ok((!key.is_empty()).then(|| key.to_owned()))
}

/// Check `key` the way `provider`'s API-key login does; without a probe,
/// list its models when the catalog knows where. `Ok(Some(n))`: the key
/// listed `n` models.
pub fn check_provider_key(provider: &ProviderSpec, key: &str, env: Env<'_>) -> anyhow::Result<Option<usize>> {
    let key = key.trim();
    anyhow::ensure!(!key.is_empty(), "the API key is empty");
    let rule = provider.auth.iter().find_map(|login| match login {
        Login::ApiKey(rule) => Some(rule),
        _ => None,
    });
    let label = provider.name.as_str();
    match rule.and_then(|rule| rule.validate.as_ref()) {
        Some(validate) => match run_validation(validate, label, key, env) {
            Ok(count) => Ok(count),
            Err(err) if trusts(validate, &err) => Ok(None),
            Err(err) => Err(err.into()),
        },
        None => match models_url(provider, env) {
            Some(url) => Ok(models_endpoint(label, &url, key, &[])?),
            None => Ok(None),
        },
    }
}

/// `GET {base}/models` for a provider whose key has no declared probe.
fn models_url(provider: &ProviderSpec, env: Env<'_>) -> Option<String> {
    if let Some(url) = provider.discovery.as_ref().and_then(|discovery| discovery.url.clone()) {
        return Some(url);
    }
    let base = provider.resolved_base_url(env)?;
    match provider.api.as_deref() {
        Some("openai-completions" | "openai-responses") => Some(format!("{}/models", base.trim_end_matches('/'))),
        _ => None,
    }
}

/// A failed probe: the HTTP status (when there was one) and why.
#[derive(Debug)]
pub struct ValidationError {
    pub status: Option<u16>,
    pub message: String,
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ValidationError {}

fn optional(validate: &Validation) -> bool {
    match validate {
        Validation::ChatCompletions { optional, .. }
        | Validation::AnthropicMessages { optional, .. }
        | Validation::ModelsEndpoint { optional, .. } => *optional,
    }
}

/// An optional probe trusts the key unless the failure was an auth refusal.
fn trusts(validate: &Validation, err: &ValidationError) -> bool {
    let trust_forbidden = match validate {
        Validation::ChatCompletions { trust_forbidden, .. }
        | Validation::AnthropicMessages { trust_forbidden, .. }
        | Validation::ModelsEndpoint { trust_forbidden, .. } => *trust_forbidden,
    };
    let refused = match err.status {
        Some(401) => true,
        Some(403) => !trust_forbidden,
        _ => false,
    };
    optional(validate) && !refused
}

/// Run one probe. `Ok(Some(n))` when it listed `n` models.
pub(crate) fn run_validation(
    validate: &Validation,
    label: &str,
    key: &str,
    env: Env<'_>,
) -> Result<Option<usize>, ValidationError> {
    match validate {
        Validation::ChatCompletions {
            label: own,
            base_url,
            model,
            tolerate_model_denied,
            max_tokens_field,
            max_tokens,
            ..
        } => {
            let label = own.as_deref().unwrap_or(label);
            let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let field = max_tokens_field.as_deref().unwrap_or("max_tokens");
            let mut body = json!({ "model": model, "messages": [{ "role": "user", "content": "ping" }], "temperature": 0 });
            body[field] = json!(max_tokens.unwrap_or(1));
            let headers = [("Authorization".to_owned(), format!("Bearer {key}"))];
            match send(label, "POST", &url, &headers, Some(&body)) {
                Ok(_) => Ok(None),
                Err((err, Some(answer)))
                    if *tolerate_model_denied && err.status == Some(401) && error_code(&answer) == Some("invalid_model") =>
                {
                    Ok(None)
                }
                Err((err, _)) => Err(err),
            }
        }
        Validation::AnthropicMessages { label: own, base_url, model, .. } => {
            let label = own.as_deref().unwrap_or(label);
            let base = base_url.trim().trim_end_matches('/');
            let base = base.strip_suffix("/v1").unwrap_or(base);
            let headers = [
                ("x-api-key".to_owned(), key.to_owned()),
                ("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()),
            ];
            let body = json!({ "model": model, "messages": [{ "role": "user", "content": "ping" }], "max_tokens": 1 });
            send(label, "POST", &format!("{base}/v1/messages"), &headers, Some(&body)).map(|_| None).map_err(|(err, _)| err)
        }
        Validation::ModelsEndpoint { label: own, url, base_url_env, base_url_path, headers_hook, .. } => {
            let label = own.as_deref().unwrap_or(label);
            let url = match base_url_env.as_deref().and_then(|name| env(name)).map(|base| base.trim().to_owned()) {
                Some(base) if !base.is_empty() => {
                    format!("{}{}", base.trim_end_matches('/'), base_url_path.as_deref().unwrap_or("/models"))
                }
                _ => url.clone(),
            };
            let extra = match headers_hook {
                Some(name) => hooks::headers(name)
                    .and_then(|hook| hook(env))
                    .map_err(|err| ValidationError { status: None, message: format!("{label}: {err:#}") })?,
                None => Vec::new(),
            };
            models_endpoint(label, &url, key, &extra)
        }
    }
}

/// `GET url` with `key`: the model count when the answer lists models.
fn models_endpoint(label: &str, url: &str, key: &str, extra: &[(String, String)]) -> Result<Option<usize>, ValidationError> {
    let mut headers = extra.to_vec();
    headers.extend(key_headers(url, key));
    let answer = send(label, "GET", url, &headers, None).map_err(|(err, _)| err)?;
    Ok(["data", "models"].iter().find_map(|field| answer.get(field).and_then(Json::as_array)).map(Vec::len))
}

/// How a key is presented to `url`: Anthropic's and Google's own APIs take
/// their own headers, every other endpoint a bearer token.
pub(crate) fn key_headers(url: &str, key: &str) -> Vec<(String, String)> {
    let host = host_of(url);
    if host == "api.anthropic.com" {
        vec![("x-api-key".into(), key.into()), ("anthropic-version".into(), ANTHROPIC_VERSION.into())]
    } else if host == "generativelanguage.googleapis.com" {
        vec![("x-goog-api-key".into(), key.into())]
    } else {
        vec![("Authorization".into(), format!("Bearer {key}"))]
    }
}

fn error_code(answer: &Json) -> Option<&str> {
    answer.get("error").and_then(|error| error.get("code")).or_else(|| answer.get("code")).and_then(Json::as_str)
}

/// One probe request. `Err` carries the failure and, for an HTTP error, the
/// JSON body (`Null` when it wasn't JSON).
fn send(
    label: &str,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&Json>,
) -> Result<Json, (ValidationError, Option<Json>)> {
    let agent: ureq::Agent =
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(CHECK_TIMEOUT)).build().into();
    let unreachable = |err: ureq::Error| {
        (ValidationError { status: None, message: format!("can't reach {}: {err}", host_of(url)) }, None)
    };
    let mut response = match (method, body) {
        ("POST", Some(body)) => {
            let mut request = agent.post(url).header("Accept", "application/json");
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            request.header("Content-Type", "application/json").send(body.to_string()).map_err(unreachable)?
        }
        _ => {
            let mut request = agent.get(url).header("Accept", "application/json");
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            request.call().map_err(unreachable)?
        }
    };
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    let answer: Json = serde_json::from_str(&text).unwrap_or(Json::Null);
    if (200..300).contains(&status) {
        return Ok(answer);
    }
    let detail = error_body_detail(&text);
    let message = match status {
        401 | 403 if detail.is_empty() => format!("the {label} key was refused ({status})"),
        401 | 403 => format!("the {label} key was refused ({status}): {detail}"),
        _ if detail.is_empty() => format!("{label} API key validation failed (HTTP {status})"),
        _ => format!("{label} API key validation failed (HTTP {status}): {detail}"),
    };
    Err((ValidationError { status: Some(status), message }, Some(answer)))
}

pub(crate) fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader, Read as _, Write as _},
        net::TcpListener,
        sync::{Mutex, mpsc},
    };

    use super::*;
    use crate::{
        auth::{LoginUi, hooks::LoginContext},
        catalog::spec::{self, Login},
    };

    /// One recorded request.
    struct Seen {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    /// A server answering each request with the next `(status, body)`.
    fn serve(answers: Vec<(u16, &'static str)>) -> (String, mpsc::Receiver<Seen>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let Ok((stream, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let (method, path) = (parts.next().unwrap().to_owned(), parts.next().unwrap().to_owned());
                let mut headers = Vec::new();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap();
                    let (name, value) = (name.trim().to_ascii_lowercase(), value.trim().to_owned());
                    if name == "content-length" {
                        length = value.parse().unwrap();
                    }
                    headers.push((name, value));
                }
                let mut buf = vec![0; length];
                reader.read_exact(&mut buf).unwrap();
                tx.send(Seen { method, path, headers, body: String::from_utf8(buf).unwrap() }).unwrap();
                let mut stream = stream;
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (base, rx)
    }

    fn header<'a>(seen: &'a Seen, name: &str) -> Option<&'a str> {
        seen.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    struct Ui {
        answer: Option<String>,
        opened: Mutex<Vec<String>>,
        prompts: Mutex<Vec<LoginPrompt>>,
    }

    impl LoginUi for Ui {
        fn open_url(&self, url: &str) {
            self.opened.lock().unwrap().push(url.to_owned());
        }
        fn prompt_paste(&self, _: &str) -> Option<String> {
            unreachable!("api-key logins ask through prompt()")
        }
        fn prompt(&self, prompt: &LoginPrompt) -> Option<String> {
            self.prompts.lock().unwrap().push(prompt.clone());
            self.answer.clone()
        }
    }

    fn ui(answer: Option<&str>) -> Ui {
        Ui { answer: answer.map(str::to_owned), opened: Mutex::default(), prompts: Mutex::default() }
    }

    fn provider_with(validate: Option<Validation>, empty_fallback: Option<&str>) -> ProviderSpec {
        ProviderSpec {
            id: "mock".into(),
            name: "Mock".into(),
            auth: vec![Login::ApiKey(spec::ApiKeyLogin {
                auth_url: Some("https://mock.invalid/keys".into()),
                prompt: "Paste your Mock API key".into(),
                placeholder: Some("sk-...".into()),
                empty_fallback: empty_fallback.map(str::to_owned),
                normalize: Some("strip-bearer".into()),
                validate,
                ..Default::default()
            })],
            ..Default::default()
        }
    }

    fn run(provider: &ProviderSpec, ui: &Ui) -> anyhow::Result<LoginOutcome> {
        let env = |_: &str| None;
        ApiKeyEngine.login(&LoginContext { provider, ui, env: &env }, &provider.auth[0])
    }

    fn key(outcome: anyhow::Result<LoginOutcome>) -> String {
        match outcome.unwrap() {
            LoginOutcome::ApiKey(key) => key,
            LoginOutcome::OAuth(_) => panic!("an api-key login returns a key"),
        }
    }

    #[test]
    fn chat_completions_probe_sends_one_token_and_accepts_the_key() {
        let (base, seen) = serve(vec![(200, r#"{"choices":[]}"#)]);
        let validate = Validation::ChatCompletions {
            label: Some("Z.AI".into()),
            base_url: format!("{base}/api/coding/paas/v4"),
            model: "glm-5.2".into(),
            tolerate_model_denied: false,
            max_tokens_field: None,
            max_tokens: None,
            optional: false,
            trust_forbidden: false,
        };
        let ui = ui(Some("  Bearer sk-zai  "));
        assert_eq!(key(run(&provider_with(Some(validate), None), &ui)), "sk-zai");
        assert_eq!(ui.opened.lock().unwrap().as_slice(), ["https://mock.invalid/keys"]);
        assert!(ui.prompts.lock().unwrap()[0].secret);
        let request = seen.recv().unwrap();
        assert_eq!((request.method.as_str(), request.path.as_str()), ("POST", "/api/coding/paas/v4/chat/completions"));
        assert_eq!(header(&request, "authorization"), Some("Bearer sk-zai"));
        let body: Json = serde_json::from_str(&request.body).unwrap();
        assert_eq!((body["model"].as_str(), body["max_tokens"].as_u64()), (Some("glm-5.2"), Some(1)));
    }

    #[test]
    fn refused_keys_fail_and_tolerated_model_denials_pass() {
        let (base, _seen) = serve(vec![(401, r#"{"error":{"message":"Invalid API key"}}"#)]);
        let validate = |tolerate| Validation::ChatCompletions {
            label: None,
            base_url: base.clone(),
            model: "m".into(),
            tolerate_model_denied: tolerate,
            max_tokens_field: Some("max_completion_tokens".into()),
            max_tokens: None,
            optional: false,
            trust_forbidden: false,
        };
        let err = run(&provider_with(Some(validate(false)), None), &ui(Some("sk-bad"))).err().unwrap();
        assert!(err.to_string().contains("refused (401)"), "{err}");

        let (base, seen) = serve(vec![(401, r#"{"error":{"code":"invalid_model","message":"no access"}}"#)]);
        let validate = Validation::ChatCompletions {
            label: None,
            base_url: base,
            model: "m".into(),
            tolerate_model_denied: true,
            max_tokens_field: Some("max_completion_tokens".into()),
            max_tokens: None,
            optional: false,
            trust_forbidden: false,
        };
        assert_eq!(key(run(&provider_with(Some(validate), None), &ui(Some("sk-ok")))), "sk-ok");
        let body: Json = serde_json::from_str(&seen.recv().unwrap().body).unwrap();
        assert_eq!(body["max_completion_tokens"], 1);
    }

    #[test]
    fn anthropic_messages_probe_uses_x_api_key() {
        let (base, seen) = serve(vec![(200, r#"{"id":"msg"}"#)]);
        let validate = Validation::AnthropicMessages {
            label: None,
            base_url: format!("{base}/anthropic/v1"),
            model: "MiniMax-M3".into(),
            optional: false,
            trust_forbidden: false,
        };
        assert_eq!(key(run(&provider_with(Some(validate), None), &ui(Some("mm-key")))), "mm-key");
        let request = seen.recv().unwrap();
        assert_eq!(request.path, "/anthropic/v1/messages");
        assert_eq!(header(&request, "x-api-key"), Some("mm-key"));
        assert_eq!(header(&request, "anthropic-version"), Some(ANTHROPIC_VERSION));
    }

    #[test]
    fn models_endpoint_counts_models_and_honours_optional_probes() {
        let (base, seen) = serve(vec![(200, r#"{"data":[{"id":"a"},{"id":"b"}]}"#)]);
        let validate = Validation::ModelsEndpoint {
            label: None,
            url: format!("{base}/v1/models"),
            base_url_env: None,
            base_url_path: None,
            headers_hook: None,
            optional: false,
            trust_forbidden: false,
        };
        let provider = provider_with(Some(validate), None);
        let env = |_: &str| None;
        assert_eq!(check_provider_key(&provider, "sk-1", &env).unwrap(), Some(2));
        let request = seen.recv().unwrap();
        assert_eq!((request.method.as_str(), request.path.as_str()), ("GET", "/v1/models"));
        assert_eq!(header(&request, "authorization"), Some("Bearer sk-1"));

        // An optional probe that fails for another reason trusts the key; a
        // 403 too with trustForbidden; a 401 never.
        let (base, _seen) = serve(vec![(500, "{}"), (403, "{}"), (401, "{}")]);
        let optional = Validation::ModelsEndpoint {
            label: None,
            url: format!("{base}/models"),
            base_url_env: None,
            base_url_path: None,
            headers_hook: None,
            optional: true,
            trust_forbidden: true,
        };
        let provider = provider_with(Some(optional), None);
        assert_eq!(key(run(&provider, &ui(Some("k1")))), "k1");
        assert_eq!(key(run(&provider, &ui(Some("k2")))), "k2");
        assert!(run(&provider, &ui(Some("k3"))).is_err());
    }

    #[test]
    fn models_endpoint_follows_its_base_url_env() {
        let (base, seen) = serve(vec![(200, r#"{"data":[]}"#)]);
        let validate = Validation::ModelsEndpoint {
            label: None,
            url: "https://unused.invalid/models".into(),
            base_url_env: Some("MOCK_BASE_URL".into()),
            base_url_path: Some("/v1/models".into()),
            headers_hook: None,
            optional: false,
            trust_forbidden: false,
        };
        let env = move |name: &str| (name == "MOCK_BASE_URL").then(|| format!("{base}/"));
        assert_eq!(run_validation(&validate, "Mock", "k", &env).unwrap(), Some(0));
        assert_eq!(seen.recv().unwrap().path, "/v1/models");
    }

    #[test]
    fn empty_answers_use_the_fallback_or_fail_and_cancel_stops() {
        let keyless = provider_with(None, Some("vllm-local"));
        let ui_empty = ui(Some("   "));
        assert_eq!(key(run(&keyless, &ui_empty)), "vllm-local");
        assert!(ui_empty.prompts.lock().unwrap()[0].allow_empty);
        assert!(run(&provider_with(None, None), &ui(Some(""))).is_err());
        assert!(run(&provider_with(None, None), &ui(None)).unwrap_err().to_string().contains("cancelled"));
    }

    #[test]
    fn keys_go_where_each_host_reads_them() {
        assert_eq!(key_headers("https://api.anthropic.com/v1/models", "k")[0], ("x-api-key".into(), "k".into()));
        assert_eq!(
            key_headers("https://generativelanguage.googleapis.com/v1beta/models", "k"),
            vec![("x-goog-api-key".to_owned(), "k".to_owned())]
        );
        assert_eq!(key_headers("https://api.groq.com/openai/v1/models", "k"), vec![(
            "Authorization".to_owned(),
            "Bearer k".to_owned()
        )]);
    }
}
