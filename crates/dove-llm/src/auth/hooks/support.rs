//! What the login hooks share: prompts, a small HTTP client, key probes,
//! and the request rewrites structured credentials need.

use std::time::Duration;

use anyhow::{Context as _, bail};

use crate::{
    auth::{
        LoginPrompt, LoginUi,
        api_key::{ValidationError, run_validation},
        oauth::OAuthCredentials,
    },
    catalog::spec::Validation,
    types::Json,
};

/// How long a key probe may take.
pub(crate) const VALIDATION_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

impl LoginPrompt {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Self::default() }
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub fn allow_empty(mut self) -> Self {
        self.allow_empty = true;
        self
    }
}

/// Ask, and treat `None` as a cancelled login.
pub(crate) fn ask(ui: &dyn LoginUi, prompt: LoginPrompt) -> anyhow::Result<String> {
    ui.prompt(&prompt).context("login cancelled")
}

/// Ask for a required value: cancelled on `None`, `empty` on a blank answer.
pub(crate) fn ask_required(ui: &dyn LoginUi, prompt: LoginPrompt, empty: &str) -> anyhow::Result<String> {
    let answer = ask(ui, prompt)?;
    let answer = answer.trim();
    if answer.is_empty() {
        bail!("{empty}");
    }
    Ok(answer.to_owned())
}

/// JavaScript's `encodeURIComponent`.
pub(crate) fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A request through a fresh agent; error statuses come back as values and
/// redirects aren't followed.
pub(crate) struct Http {
    agent: ureq::Agent,
}

/// A response: status, headers and raw body.
pub(crate) struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).trim().to_owned()
    }

    pub fn json(&self) -> Option<Json> {
        serde_json::from_slice(&self.body).ok()
    }

    pub fn header_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers.iter().filter(move |(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

impl Http {
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self { agent }
    }

    pub fn get(&self, url: &str, headers: &[(&str, &str)]) -> anyhow::Result<HttpResponse> {
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request.call(), url)
    }

    pub fn post(&self, url: &str, headers: &[(&str, &str)], content_type: &str, body: Vec<u8>) -> anyhow::Result<HttpResponse> {
        let mut request = self.agent.post(url).header("Content-Type", content_type);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request.send(&body[..]), url)
    }

    pub fn post_json(&self, url: &str, headers: &[(&str, &str)], body: &Json) -> anyhow::Result<HttpResponse> {
        self.post(url, headers, "application/json", body.to_string().into_bytes())
    }

    pub fn put_json(&self, url: &str, headers: &[(&str, &str)], body: &Json) -> anyhow::Result<HttpResponse> {
        let mut request = self.agent.put(url).header("Content-Type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request.send(body.to_string()), url)
    }

    pub fn patch_json(&self, url: &str, headers: &[(&str, &str)], body: &Json) -> anyhow::Result<HttpResponse> {
        let mut request = self.agent.patch(url).header("Content-Type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request.send(body.to_string()), url)
    }

    fn finish(response: Result<ureq::http::Response<ureq::Body>, ureq::Error>, url: &str) -> anyhow::Result<HttpResponse> {
        let mut response = response.with_context(|| format!("requesting {url}"))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())))
            .collect();
        let body = response.body_mut().with_config().limit(16 * 1024 * 1024).read_to_vec().unwrap_or_default();
        Ok(HttpResponse { status, headers, body })
    }
}

/// The api-key engine's models-endpoint probe.
pub(crate) fn validate_models(label: &str, key: &str, url: &str) -> anyhow::Result<()> {
    let probe = Validation::ModelsEndpoint {
        label: None,
        url: url.to_owned(),
        base_url_env: None,
        base_url_path: None,
        headers_hook: None,
        optional: false,
        trust_forbidden: false,
    };
    run_validation(&probe, label, key, &|_| None).map(drop).map_err(anyhow::Error::from)
}

/// A one-token chat completion.
pub(crate) fn validate_chat(label: &str, key: &str, base_url: &str, model: &str) -> anyhow::Result<()> {
    run_validation(&chat_probe(base_url, model), label, key, &|_| None).map(drop).map_err(anyhow::Error::from)
}

pub(crate) fn chat_probe(base_url: &str, model: &str) -> Validation {
    Validation::ChatCompletions {
        label: None,
        base_url: base_url.to_owned(),
        model: model.to_owned(),
        tolerate_model_denied: false,
        max_tokens_field: None,
        max_tokens: None,
        optional: false,
        trust_forbidden: false,
    }
}

/// The HTTP status of a failed key probe in `err`'s chain.
pub(crate) fn probe_status(err: &anyhow::Error) -> Option<u16> {
    err.chain().find_map(|cause| cause.downcast_ref::<ValidationError>()).and_then(|err| err.status)
}

/// The request-auth hook of `api-key-format "structured"` providers: the
/// bearer becomes [`structured_api_key`], which the provider's prepare hook
/// decodes.
pub(crate) fn structured_request_auth(
    _provider: &crate::catalog::spec::ProviderSpec,
    credentials: &OAuthCredentials,
    auth: &mut crate::types::ResolvedAuth,
) -> anyhow::Result<()> {
    auth.token = structured_api_key(credentials);
    Ok(())
}

/// An `api-key-format "structured"` key (Snowflake, Alibaba Coding Plan):
/// the OAuth credential's routing fields as one JSON string, so a request
/// can tell which account the token belongs to.
pub fn structured_api_key(credentials: &OAuthCredentials) -> String {
    let extra = |name: &str| credentials.extra.get(name).cloned().unwrap_or(Json::Null);
    let mut key = serde_json::json!({
        "apiEndpoint": extra("apiEndpoint"),
        "token": credentials.access,
        "enterpriseUrl": extra("enterpriseUrl"),
        "projectId": credentials.project_id,
        "refreshToken": credentials.refresh,
        "expiresAt": credentials.expires,
        "email": credentials.email,
        "accountId": credentials.account_id,
    });
    // `JSON.stringify` drops undefined fields.
    if let Json::Object(map) = &mut key {
        map.retain(|_, value| !value.is_null());
    }
    key.to_string()
}

#[cfg(test)]
pub(crate) mod test_support {
    //! A scripted login UI and a loopback HTTP server whose handler sets
    //! status, headers and raw body.

    use std::{
        collections::VecDeque,
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Condvar, Mutex},
        thread,
    };

    use crate::{
        auth::{LoginPrompt, LoginUi, hooks::LoginContext},
        catalog::spec::ProviderSpec,
    };

    /// Answers prompts in order; records what it was shown.
    #[derive(Default)]
    pub struct ScriptUi {
        pub answers: Mutex<VecDeque<Option<String>>>,
        pub prompts: Mutex<Vec<LoginPrompt>>,
        pub opened: Mutex<Vec<String>>,
        pub progress: Mutex<Vec<String>>,
        /// Called with each opened URL (plays the browser).
        pub on_open: Option<Box<dyn Fn(&str) + Sync + Send>>,
        /// `prompt_paste` blocks until dismissed instead of answering.
        pub paste_waits: bool,
        dismissed: Mutex<bool>,
        cv: Condvar,
    }

    impl ScriptUi {
        pub fn new(answers: &[&str]) -> Self {
            Self { answers: Mutex::new(answers.iter().map(|answer| Some((*answer).to_owned())).collect()), ..Self::default() }
        }

        pub fn messages(&self) -> Vec<String> {
            self.prompts.lock().unwrap().iter().map(|prompt| prompt.message.clone()).collect()
        }

        /// Run `f` with a login context for a blank provider.
        pub fn run<T>(&self, f: impl FnOnce(&LoginContext<'_>) -> T) -> T {
            let provider = ProviderSpec::default();
            f(&LoginContext { provider: &provider, ui: self, env: &|_| None })
        }
    }

    impl LoginUi for ScriptUi {
        fn open_url(&self, url: &str) {
            self.opened.lock().unwrap().push(url.to_owned());
            if let Some(on_open) = &self.on_open {
                on_open(url);
            }
        }

        fn prompt_paste(&self, message: &str) -> Option<String> {
            if self.paste_waits {
                let mut dismissed = self.dismissed.lock().unwrap();
                while !*dismissed {
                    dismissed = self.cv.wait(dismissed).unwrap();
                }
                return None;
            }
            self.prompt(&LoginPrompt::new(message))
        }

        fn dismiss_prompt(&self) {
            *self.dismissed.lock().unwrap() = true;
            self.cv.notify_all();
        }

        fn prompt(&self, prompt: &LoginPrompt) -> Option<String> {
            self.prompts.lock().unwrap().push(prompt.clone());
            self.answers.lock().unwrap().pop_front().flatten()
        }

        fn progress(&self, message: &str) {
            self.progress.lock().unwrap().push(message.to_owned());
        }
    }

    /// Plays the browser for a loopback flow: follows the authorization URL
    /// to its `redirect_uri` with `code` and the flow's own state.
    pub fn browser(code: &'static str, check: impl Fn(&[(String, String)]) + Send + Sync + 'static) -> Box<dyn Fn(&str) + Send + Sync> {
        Box::new(move |url: &str| {
            let query = crate::auth::oauth::parse_query(url.split_once('?').map_or("", |(_, query)| query));
            check(&query);
            let get = |key: &str| query.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone()).unwrap_or_default();
            let redirect = match get("redirect_uri") {
                redirect if redirect.is_empty() => get("callback_url"),
                redirect => redirect,
            };
            let state = get("state");
            thread::spawn(move || {
                let _ = ureq::get(&format!("{redirect}?code={code}&state={state}")).call();
            });
        })
    }

    #[derive(Clone, Debug)]
    pub struct Request {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Request {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
        }

        pub fn json(&self) -> serde_json::Value {
            serde_json::from_slice(&self.body).unwrap_or_default()
        }

        pub fn form(&self, name: &str) -> Option<String> {
            crate::auth::oauth::parse_query(&String::from_utf8_lossy(&self.body))
                .into_iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value)
        }
    }

    pub struct Reply {
        pub status: u16,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Reply {
        pub fn json(status: u16, body: serde_json::Value) -> Self {
            Self { status, headers: vec![("content-type".into(), "application/json".into())], body: body.to_string().into_bytes() }
        }

        pub fn status(status: u16) -> Self {
            Self { status, headers: Vec::new(), body: Vec::new() }
        }

        pub fn header(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.to_owned(), value.to_owned()));
            self
        }
    }

    pub type Seen = Arc<Mutex<Vec<Request>>>;

    /// Serve until the test ends: `http://127.0.0.1:<port>` and the requests.
    pub fn serve(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen: Seen = Arc::default();
        let log = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let path = parts.next().unwrap_or_default().to_owned();
                let mut headers = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() {
                        break;
                    }
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        let (name, value) = (name.trim().to_owned(), value.trim().to_owned());
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.parse().unwrap_or(0);
                        }
                        headers.push((name, value));
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let request = Request { method, path, headers, body };
                let reply = handler(&request);
                log.lock().unwrap().push(request);
                let mut head = format!("HTTP/1.1 {} X\r\n", reply.status);
                for (name, value) in &reply.headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str(&format!("content-length: {}\r\nconnection: close\r\n\r\n", reply.body.len()));
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&reply.body);
                let _ = stream.flush();
            }
        });
        (format!("http://{address}"), seen)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{test_support::*, *};
    use crate::{
        auth::{LoginOutcome, engine, hooks::LoginContext},
        catalog::spec,
    };

    /// Command Code's key login probes `/alpha/whoami`, optionally: only a
    /// 401 rejects the key; a 403, 404 or 5xx trusts it.
    #[test]
    fn command_code_whoami_probe() {
        let original = spec::provider("commandcode").expect("commandcode is in the catalog");
        for (status, accepted) in [(200, true), (401, false), (403, true), (404, true), (500, true)] {
            let (server, seen) = serve(move |request| {
                assert_eq!(request.path, "/alpha/whoami");
                assert_eq!(request.header("authorization"), Some("Bearer user_key"));
                Reply::json(status, json!({"id": "u"}))
            });
            let text = serde_json::to_string(original).unwrap().replace("https://api.commandcode.ai", &server);
            let provider: spec::ProviderSpec = serde_json::from_str(&text).unwrap();
            let ui = ScriptUi::new(&["user_key"]);
            let outcome = engine::login(&LoginContext { provider: &provider, ui: &ui, env: &|_| None }, 0);
            assert_eq!(outcome.is_ok(), accepted, "HTTP {status}");
            if accepted {
                assert_eq!(outcome.unwrap(), LoginOutcome::ApiKey("user_key".into()));
            }
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn structured_keys_carry_the_routing_fields() {
        let mut credentials = OAuthCredentials { access: "tok".into(), refresh: "r".into(), expires: 5, ..Default::default() };
        credentials.extra.insert("enterpriseUrl".into(), json!("https://acct.snowflakecomputing.com"));
        let key: Json = serde_json::from_str(&structured_api_key(&credentials)).unwrap();
        assert_eq!(key, json!({"token": "tok", "refreshToken": "r", "expiresAt": 5, "enterpriseUrl": "https://acct.snowflakecomputing.com"}));
        assert_eq!(encode_uri_component("a b/c~"), "a%20b%2Fc~");
    }
}
