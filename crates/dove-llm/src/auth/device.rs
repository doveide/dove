//! The `login "device-code"` engine: RFC 8628 device authorization:
//!
//! 1. POST the device endpoint for a user code, a device code and the
//!    verification URL;
//! 2. show them ([`LoginUi::device_code`]);
//! 3. poll the token endpoint at the provider's interval: `authorization_pending`
//!    waits, `slow_down` adds five seconds, `expired_token` /
//!    `access_denied` / anything else fails, the device code's lifetime
//!    bounds the whole wait, and [`LoginUi::cancelled`] stops it;
//! 4. map the token response ([`common::map_credentials`]), then userinfo and
//!    the rule's after-exchange hook.
//!
//! [`poll`] is the polling loop alone, shared with the bespoke device
//! flows (GitHub Copilot, ChatGPT headless).

use std::{
    fmt, thread,
    time::{Duration, Instant},
};

use anyhow::bail;

use super::{
    DeviceCode, LoginOutcome, LoginUi,
    common::{self, HookSet, Registry, RequestKind, json_path, string_at},
    engine::Engine,
    hooks::LoginContext,
    oauth::{OAuthCredentials, Phase},
};
use crate::{
    catalog::spec::{DeviceCodeLogin, Login},
    types::Json,
};

/// The user stopped the login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginCancelled;

impl fmt::Display for LoginCancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Login cancelled")
    }
}

impl std::error::Error for LoginCancelled {}

// ----- polling ---------------------------------------------------------------

/// One poll's verdict.
#[derive(Debug)]
pub enum Poll<T> {
    Complete(T),
    Pending,
    /// Poll less often: without `interval` the wait grows by
    /// [`Pacing::slow_down_step`] (RFC 8628); with it the wait becomes that.
    SlowDown {
        interval: Option<Duration>,
    },
    Failed(String),
}

/// How a device flow paces its polls.
#[derive(Clone, Copy, Debug)]
pub struct Pacing {
    /// The interval when the provider names none.
    pub default_interval: Duration,
    /// No poll sooner than this after the last.
    pub min_interval: Duration,
    /// Added to the interval per `slow_down`.
    pub slow_down_step: Duration,
    /// Each wait is the interval times this (Copilot waits 1.2×, 1.4× after
    /// a `slow_down`).
    pub multiplier: f64,
    pub slow_down_multiplier: f64,
    /// Wait one interval before the first poll.
    pub wait_first: bool,
    /// That first wait, when shorter than the interval.
    pub first_wait: Option<Duration>,
    /// How often a wait checks for cancellation.
    pub tick: Duration,
    /// One second of a provider-stated interval or lifetime.
    pub unit: Duration,
}

impl Pacing {
    /// The generic engine: RFC 8628 as written.
    pub const RFC_8628: Self = Self {
        default_interval: Duration::from_secs(5),
        min_interval: Duration::from_secs(1),
        slow_down_step: Duration::from_secs(5),
        multiplier: 1.0,
        slow_down_multiplier: 1.0,
        wait_first: false,
        first_wait: None,
        tick: Duration::from_millis(100),
        unit: Duration::from_secs(1),
    };

    /// Everything a thousand times faster, for tests.
    #[cfg(test)]
    pub(crate) fn fast(self) -> Self {
        Self {
            default_interval: self.default_interval / 1000,
            min_interval: self.min_interval / 1000,
            slow_down_step: self.slow_down_step / 1000,
            first_wait: self.first_wait.map(|wait| wait / 1000),
            tick: Duration::from_millis(1),
            unit: Duration::from_millis(1),
            ..self
        }
    }
}

const TIMED_OUT: &str = "Device flow timed out";
const TIMED_OUT_AFTER_SLOW_DOWN: &str = "Device flow timed out after one or more slow_down responses. This is often \
     caused by clock drift in WSL or VM environments. Please sync or restart the VM clock and try again.";

/// Sleep `duration` in `pacing.tick` steps; `false` when cancelled.
fn wait(duration: Duration, pacing: &Pacing, ui: &dyn LoginUi) -> bool {
    let until = Instant::now() + duration;
    loop {
        if ui.cancelled() {
            return false;
        }
        let now = Instant::now();
        if now >= until {
            return true;
        }
        thread::sleep(pacing.tick.min(until - now));
    }
}

/// Poll until `poll` completes or fails, the device code expires
/// (`expires_in`), or the user cancels ([`LoginCancelled`]). `interval` is
/// the provider's cadence (its default when `None`).
pub fn poll<T>(
    interval: Option<Duration>,
    expires_in: Option<Duration>,
    pacing: &Pacing,
    ui: &dyn LoginUi,
    mut poll: impl FnMut() -> anyhow::Result<Poll<T>>,
) -> anyhow::Result<T> {
    let deadline = expires_in.map(|expires| Instant::now() + expires);
    let remaining = || deadline.map_or(Duration::MAX, |deadline| deadline.saturating_duration_since(Instant::now()));
    let mut interval = interval.unwrap_or(pacing.default_interval).max(pacing.min_interval);
    let mut multiplier = pacing.multiplier;
    let mut slow_downs = 0u32;
    let mut first = true;
    loop {
        if ui.cancelled() {
            return Err(LoginCancelled.into());
        }
        if !first || pacing.wait_first {
            let pause = interval.mul_f64(multiplier);
            let pause = if first { pacing.first_wait.map_or(pause, |cap| pause.min(cap)) } else { pause };
            let pause = pause.min(remaining());
            if !wait(pause, pacing, ui) {
                return Err(LoginCancelled.into());
            }
        }
        first = false;
        if remaining().is_zero() {
            break;
        }
        let verdict = match poll() {
            Ok(verdict) => verdict,
            Err(_) if ui.cancelled() => return Err(LoginCancelled.into()),
            Err(_) if remaining().is_zero() => break,
            Err(err) => return Err(err),
        };
        if ui.cancelled() {
            return Err(LoginCancelled.into());
        }
        match verdict {
            Poll::Complete(value) => return Ok(value),
            Poll::Failed(message) => bail!(message),
            Poll::Pending => {}
            Poll::SlowDown { interval: asked } => {
                slow_downs += 1;
                multiplier = pacing.slow_down_multiplier;
                interval = match asked {
                    Some(asked) => asked.max(pacing.min_interval),
                    None => (interval + pacing.slow_down_step).max(pacing.min_interval),
                };
            }
        }
        if remaining().is_zero() {
            break;
        }
    }
    bail!(if slow_downs > 0 { TIMED_OUT_AFTER_SLOW_DOWN } else { TIMED_OUT })
}

/// A positive number of seconds (JSON number or numeric string).
pub(crate) fn seconds_at(body: &Json, path: Option<&str>) -> Option<Duration> {
    let value = json_path(body, path?)?;
    let seconds = value.as_f64().or_else(|| value.as_str()?.trim().parse().ok())?;
    (seconds.is_finite() && seconds > 0.0).then(|| Duration::from_secs_f64(seconds))
}

/// The standard RFC 8628 token-poll verdict for a response.
pub(crate) fn classify(provider: &str, response: &common::Response) -> Poll<Json> {
    let error = response.body.get("error").and_then(Json::as_str);
    if response.ok() && error.is_none() {
        return Poll::Complete(response.body.clone());
    }
    match error {
        Some("authorization_pending") => Poll::Pending,
        Some("slow_down") => Poll::SlowDown { interval: None },
        Some("expired_token") => Poll::Failed(format!("{provider} device code expired; restart the login")),
        Some("access_denied") => Poll::Failed(format!("{provider} device authorization was denied")),
        other => {
            let detail = response.body.get("error_description").and_then(Json::as_str).or(other).unwrap_or_default();
            Poll::Failed(format!("{provider} device token request failed: {} {detail}", response.status).trim().to_owned())
        }
    }
}

// ----- the engine -------------------------------------------------------------

/// The registered `device-code` engine.
pub(crate) struct DeviceEngine;

impl Engine for DeviceEngine {
    fn login(&self, cx: &LoginContext<'_>, login: &Login) -> anyhow::Result<LoginOutcome> {
        let Login::DeviceCode(rule) = login else { bail!("not a device-code login") };
        let hooks = Registry { env: cx.env };
        run(rule, &cx.provider.id, cx.ui, &hooks, &Pacing::RFC_8628).map(LoginOutcome::OAuth)
    }
}

/// Run the device-code login `rule` for `provider`.
pub(crate) fn run(
    rule: &DeviceCodeLogin,
    provider: &str,
    ui: &dyn LoginUi,
    hooks: &dyn HookSet,
    pacing: &Pacing,
) -> anyhow::Result<OAuthCredentials> {
    if ui.cancelled() {
        return Err(LoginCancelled.into());
    }
    let client_id = hooks.resolve(&rule.client_id)?;
    let base = rule.base_url.as_ref().map(|base| hooks.resolve(base)).transpose()?;
    let scope = (!rule.scopes.is_empty()).then(|| rule.scopes.join(&rule.scope_separator));
    let headers = hooks.headers_of(rule.headers_hook.as_deref())?;
    let vars = [("client_id", Some(client_id.as_str())), ("scope", scope.as_deref()), ("base", base.as_deref())];

    ui.progress("Requesting device authorization…");
    let device_url = hooks.resolve(&rule.device.url)?;
    let standard = [("client_id", Some(client_id.as_str())), ("scope", scope.as_deref())];
    let device = common::post_request(provider, &device_url, &rule.device, &standard, &vars, &headers, RequestKind::DeviceAuth)?;
    if !device.ok() {
        let excerpt: String = device.body.to_string().chars().take(500).collect();
        bail!("{provider} device authorization failed: {} {excerpt}", device.status);
    }
    let paths = &rule.response;
    let field = |path: &str, fallback: &str| string_at(&device.body, if path.is_empty() { fallback } else { path });
    let (Some(user_code), Some(device_code), Some(verification_uri)) = (
        field(&paths.user_code, "user_code"),
        field(&paths.device_code, "device_code"),
        field(&paths.verification_uri, "verification_uri"),
    ) else {
        bail!("{provider} device authorization response missing required fields");
    };
    let expires_in = seconds_at(&device.body, paths.expires_in.as_deref());
    ui.device_code(&DeviceCode {
        verification_uri_complete: paths.verification_uri_complete.as_deref().and_then(|path| string_at(&device.body, path)),
        user_code,
        verification_uri,
        expires_in_secs: expires_in.map(|expires| expires.as_secs()),
    });
    ui.progress("Waiting for device authorization…");

    // Resolved once: it may come from OIDC discovery.
    let token_url = hooks.resolve(&rule.token.url)?;
    let poll_vars = [
        ("client_id", Some(client_id.as_str())),
        ("scope", scope.as_deref()),
        ("base", base.as_deref()),
        ("device_code", Some(device_code.as_str())),
    ];
    let poll_standard = [
        ("grant_type", Some("urn:ietf:params:oauth:grant-type:device_code")),
        ("client_id", Some(client_id.as_str())),
        ("device_code", Some(device_code.as_str())),
    ];
    let interval = seconds_at(&device.body, paths.interval.as_deref()).map(|seconds| pacing.unit.mul_f64(seconds.as_secs_f64()));
    let lifetime = expires_in.map(|seconds| pacing.unit.mul_f64(seconds.as_secs_f64()));
    let body = poll(interval, lifetime, pacing, ui, || {
        let response =
            common::post_request(provider, &token_url, &rule.token, &poll_standard, &poll_vars, &headers, RequestKind::DeviceAuth)?;
        Ok(classify(provider, &response))
    })?;
    if ui.cancelled() {
        return Err(LoginCancelled.into());
    }
    let credentials = common::map_credentials(&rule.credential, &body, provider, None)?;
    let credentials = common::apply_userinfo(rule.userinfo.as_ref(), credentials, &headers);
    if ui.cancelled() {
        return Err(LoginCancelled.into());
    }
    hooks.after_opt(rule.after_exchange.as_deref(), credentials, &body, Phase::Login, None)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use serde_json::json;

    use super::*;
    use crate::auth::{LoginPrompt, common::test_server};

    /// A login UI that records what it was shown and answers prompts.
    #[derive(Default)]
    pub(crate) struct TestUi {
        pub codes: Mutex<Vec<DeviceCode>>,
        pub progress: Mutex<Vec<String>>,
        pub opened: Mutex<Vec<String>>,
        pub answers: Mutex<Vec<Option<String>>>,
        pub prompts: Mutex<Vec<LoginPrompt>>,
        pub cancel: AtomicBool,
    }

    impl LoginUi for TestUi {
        fn open_url(&self, url: &str) {
            self.opened.lock().unwrap().push(url.to_owned());
        }
        fn prompt_paste(&self, _message: &str) -> Option<String> {
            None
        }
        fn device_code(&self, code: &DeviceCode) {
            self.codes.lock().unwrap().push(code.clone());
        }
        fn progress(&self, message: &str) {
            self.progress.lock().unwrap().push(message.to_owned());
        }
        fn prompt(&self, prompt: &LoginPrompt) -> Option<String> {
            self.prompts.lock().unwrap().push(prompt.clone());
            let mut answers = self.answers.lock().unwrap();
            if answers.is_empty() { None } else { answers.remove(0) }
        }
        fn cancelled(&self) -> bool {
            self.cancel.load(Ordering::SeqCst)
        }
    }

    /// Hooks for engine tests: a headers hook echoes its name as `x-hook`;
    /// an after hook records its name and phase in `extra`.
    pub(crate) struct FakeHooks;

    impl HookSet for FakeHooks {
        fn env(&self, _name: &str) -> Option<String> {
            None
        }
        fn headers(&self, name: &str) -> anyhow::Result<Vec<(String, String)>> {
            Ok(vec![("x-hook".into(), name.into())])
        }
        fn value(&self, name: &str) -> anyhow::Result<String> {
            bail!("unknown value hook {name}")
        }
        fn after(
            &self,
            name: &str,
            credentials: &mut OAuthCredentials,
            _raw: &Json,
            phase: Phase,
            _stored: Option<&OAuthCredentials>,
        ) -> anyhow::Result<()> {
            credentials.extra.insert("hook".into(), json!(name));
            credentials.extra.insert("phase".into(), json!(format!("{phase:?}")));
            Ok(())
        }
    }

    fn rule(base: &str) -> DeviceCodeLogin {
        serde_json::from_value(json!({
            "clientId": {"value": "cid"},
            "baseUrl": {"value": base},
            "scopes": ["openid", "offline_access"],
            "headersHook": "fingerprint",
            "device": {"url": {"value": "{base}/device"}, "headers": {"Accept": "application/json"}},
            "token": {"url": {"value": "{base}/token"}},
            "response": {"userCode": "user_code", "deviceCode": "device_code", "verificationUri": "verification_uri",
                "verificationUriComplete": "verification_uri_complete", "interval": "interval", "expiresIn": "expires_in"},
            "credential": {"access": {"path": "access_token"}, "refresh": {"path": "refresh_token"},
                "expires": {"mode": "seconds", "path": "expires_in", "skewMs": 0}, "accountId": {"claim": ["sub"]}},
            "afterExchange": "after"
        }))
        .unwrap()
    }

    fn login(base: &str, ui: &TestUi) -> anyhow::Result<OAuthCredentials> {
        run(&rule(base), "demo", ui, &FakeHooks, &Pacing::RFC_8628.fast())
    }

    #[test]
    fn rfc8628_login_polls_through_pending_and_slow_down() {
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = polls.clone();
        let (base, seen) = test_server::serve(move |request| match request.path.as_str() {
            "/device" => (
                200,
                json!({"device_code": "dev-1", "user_code": "ABCD-EFGH", "verification_uri": "https://v.example/device",
                    "verification_uri_complete": "https://v.example/device?c=ABCD-EFGH", "interval": 1, "expires_in": 600})
                .to_string(),
            ),
            "/token" => match counter.fetch_add(1, Ordering::SeqCst) {
                0 => (400, r#"{"error":"authorization_pending"}"#.into()),
                1 => (400, r#"{"error":"slow_down"}"#.into()),
                _ => (200, r#"{"access_token":"at","refresh_token":"rt","expires_in":3600}"#.into()),
            },
            _ => (404, String::new()),
        });
        let ui = TestUi::default();
        let credentials = login(&base, &ui).unwrap();
        assert_eq!((credentials.access.as_str(), credentials.refresh.as_str()), ("at", "rt"));
        assert_eq!(credentials.extra["hook"], "after");
        assert_eq!(credentials.extra["phase"], "Login");
        let code = ui.codes.lock().unwrap()[0].clone();
        assert_eq!(code.user_code, "ABCD-EFGH");
        assert_eq!(code.verification_uri, "https://v.example/device");
        assert_eq!(code.verification_uri_complete.as_deref(), Some("https://v.example/device?c=ABCD-EFGH"));
        assert_eq!(code.expires_in_secs, Some(600));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].param("client_id").as_deref(), Some("cid"));
        assert_eq!(requests[0].param("scope").as_deref(), Some("openid offline_access"));
        assert_eq!(requests[0].header("x-hook"), Some("fingerprint"));
        assert_eq!(requests[0].header("accept"), Some("application/json"));
        let token = &requests[3];
        assert_eq!(token.param("grant_type").as_deref(), Some("urn:ietf:params:oauth:grant-type:device_code"));
        assert_eq!(token.param("device_code").as_deref(), Some("dev-1"));
        assert_eq!(token.header("x-hook"), Some("fingerprint"));
    }

    #[test]
    fn denial_expiry_and_device_errors_fail_with_reasons() {
        for (error, expected) in [
            ("access_denied", "device authorization was denied"),
            ("expired_token", "device code expired"),
            ("invalid_client", "device token request failed: 400 invalid_client"),
        ] {
            let (base, _) = test_server::serve(move |request| match request.path.as_str() {
                "/device" => (200, r#"{"device_code":"d","user_code":"u","verification_uri":"https://v"}"#.into()),
                _ => (400, json!({"error": error}).to_string()),
            });
            let err = login(&base, &TestUi::default()).unwrap_err();
            assert!(err.to_string().contains(expected), "{error}: {err}");
        }
        let (base, _) = test_server::serve(|_| (503, "down".into()));
        let err = login(&base, &TestUi::default()).unwrap_err();
        assert!(err.to_string().contains("device authorization failed: 503"), "{err}");
        let (base, _) = test_server::serve(|_| (200, r#"{"user_code":"u"}"#.into()));
        let err = login(&base, &TestUi::default()).unwrap_err();
        assert!(err.to_string().contains("missing required fields"), "{err}");
    }

    #[test]
    fn polling_stops_on_cancel_and_on_expiry() {
        let ui = TestUi::default();
        let calls = AtomicUsize::new(0);
        let err = poll::<()>(None, None, &Pacing::RFC_8628.fast(), &ui, || {
            if calls.fetch_add(1, Ordering::SeqCst) == 2 {
                ui.cancel.store(true, Ordering::SeqCst);
            }
            Ok(Poll::Pending)
        })
        .unwrap_err();
        assert!(err.is::<LoginCancelled>(), "{err}");
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let ui = TestUi::default();
        let err = poll::<()>(Some(Duration::from_millis(5)), Some(Duration::from_millis(40)), &Pacing::RFC_8628.fast(), &ui, || {
            Ok(Poll::Pending)
        })
        .unwrap_err();
        assert_eq!(err.to_string(), TIMED_OUT);
        let err = poll::<()>(Some(Duration::from_millis(5)), Some(Duration::from_millis(40)), &Pacing::RFC_8628.fast(), &ui, || {
            Ok(Poll::SlowDown { interval: None })
        })
        .unwrap_err();
        assert!(err.to_string().contains("clock drift"), "{err}");
    }

    #[test]
    fn slow_down_grows_the_interval_or_takes_the_servers() {
        let ui = TestUi::default();
        let pacing = Pacing { tick: Duration::from_millis(1), ..Pacing::RFC_8628.fast() };
        let stamps = Mutex::new(Vec::new());
        poll(Some(Duration::from_millis(2)), None, &pacing, &ui, || {
            let mut stamps = stamps.lock().unwrap();
            stamps.push(Instant::now());
            Ok(match stamps.len() {
                1 => Poll::SlowDown { interval: None },
                2 => Poll::SlowDown { interval: Some(Duration::from_millis(30)) },
                _ => Poll::Complete(()),
            })
        })
        .unwrap();
        let stamps = stamps.lock().unwrap();
        // 2 ms + the 5 ms slow_down step, then the server's 30 ms.
        assert!(stamps[1] - stamps[0] >= Duration::from_millis(7));
        assert!(stamps[2] - stamps[1] >= Duration::from_millis(30));
    }

    #[test]
    fn catalog_device_logins_parse_and_have_their_hooks() {
        for id in ["kimi-code", "muse-code", "xai-oauth", "factory-droid"] {
            let spec = crate::catalog::spec::provider(id).unwrap();
            let Some(Login::DeviceCode(rule)) = spec.auth.iter().find(|login| matches!(login, Login::DeviceCode(_))) else {
                panic!("{id} has no device-code login");
            };
            if let Some(hook) = &rule.headers_hook {
                assert!(crate::auth::hooks::headers(hook).is_ok(), "{id}: headers hook {hook}");
            }
            if let Some(hook) = &rule.after_exchange {
                assert!(crate::auth::hooks::after_exchange(hook).is_ok(), "{id}: after-exchange hook {hook}");
            }
            if let Some(hook) = &rule.token.url.hook {
                assert!(crate::auth::hooks::value(hook).is_ok(), "{id}: value hook {hook}");
            }
        }
        for (id, hook) in [("github-copilot", "github-copilot"), ("openai-codex-device", "openai-codex-device")] {
            let spec = crate::catalog::spec::provider(id).unwrap();
            assert!(spec.auth.iter().any(|login| matches!(login, Login::Custom { hook: name } if name == hook)), "{id}");
            assert!(crate::auth::hooks::login(hook).is_ok(), "{id}: login hook");
        }
        assert_eq!(crate::catalog::spec::provider("openai-codex-device").unwrap().credential_provider(), "openai-codex");
        assert!(crate::auth::hooks::refresh("github-copilot").is_ok());
        for provider in ["github-copilot", "muse-code", "kimi-code", "factory-droid", "xai-oauth"] {
            assert!(crate::auth::hooks::request_auth(provider).is_some(), "{provider}: request auth");
        }
    }
}
