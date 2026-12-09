//! ChatGPT Plus/Pro (Codex) headless sign-in: the `openai-codex-device`
//! login hook, stored as `openai-codex` (same login, same refresh). OpenAI's
//! device authorization isn't RFC 8628: a user code at
//! `deviceauth/usercode`, polling `deviceauth/token` (403/404 = pending)
//! until it returns an authorization code and PKCE verifier, which are then
//! exchanged like the browser login's.

use std::time::Duration;

use anyhow::bail;

use super::{
    super::{
        DeviceCode, LoginOutcome, LoginUi, common,
        device::{self, Pacing, Poll},
        oauth::{self, OAuthCredentials, OAuthFlow},
        openai_codex,
    },
    LoginContext,
};
use crate::types::Json;

/// The catalog id of the login; it stores as [`openai_codex::PROVIDER`].
pub const PROVIDER: &str = "openai-codex-device";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Polls at most this often (with its interval, about ten minutes).
const MAX_POLLS: usize = 120;

#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    pub usercode: String,
    pub token: String,
    /// Shown to the user: where to enter the code.
    pub verify: String,
    pub redirect_uri: String,
    pub pacing: Pacing,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            usercode: "https://auth.openai.com/api/accounts/deviceauth/usercode".to_owned(),
            token: "https://auth.openai.com/api/accounts/deviceauth/token".to_owned(),
            verify: "https://auth.openai.com/codex/device".to_owned(),
            redirect_uri: "https://auth.openai.com/deviceauth/callback".to_owned(),
            // The stated interval plus a 3 s safety margin, the first
            // wait capped at 5 s.
            pacing: Pacing { wait_first: true, first_wait: Some(Duration::from_secs(5)), ..Pacing::RFC_8628 },
        }
    }
}

fn post_json(url: &str, body: Json) -> anyhow::Result<common::Response> {
    common::send("POST", url, &[], Some(("application/json", body.to_string())), REQUEST_TIMEOUT)
}

/// The login against `endpoints`, exchanging through `flow`.
pub(crate) fn login_with(endpoints: &Endpoints, flow: &OAuthFlow, ui: &dyn LoginUi) -> anyhow::Result<OAuthCredentials> {
    ui.progress("Initiating device authorization…");
    let init = post_json(&endpoints.usercode, serde_json::json!({ "client_id": CLIENT_ID }))?;
    if !init.ok() {
        bail!("Device authorization initiation failed: {}", init.status);
    }
    let text = |key: &str| init.body.get(key).and_then(Json::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
    let (Some(device_auth_id), Some(user_code)) = (text("device_auth_id"), text("user_code")) else {
        bail!("Device authorization response missing required fields");
    };
    let interval_secs = device::seconds_at(&init.body, Some("interval")).map_or(5.0, |interval| interval.as_secs_f64());
    let interval = endpoints.pacing.unit.mul_f64(interval_secs + 3.0);
    ui.device_code(&DeviceCode {
        user_code: user_code.clone(),
        verification_uri: endpoints.verify.clone(),
        verification_uri_complete: None,
        expires_in_secs: None,
    });
    ui.progress(&format!("Waiting for browser authorization (code: {user_code})…"));
    let mut polls = 0;
    let (code, verifier) = device::poll(Some(interval), None, &endpoints.pacing, ui, || {
        polls += 1;
        if polls > MAX_POLLS {
            return Ok(Poll::Failed("Device authorization timed out — user did not complete login in time".to_owned()));
        }
        let response = post_json(&endpoints.token, serde_json::json!({ "device_auth_id": device_auth_id, "user_code": user_code }))?;
        // 403/404: not authorized yet.
        if matches!(response.status, 403 | 404) {
            return Ok(Poll::Pending);
        }
        if !response.ok() {
            return Ok(Poll::Failed(format!("Device token polling failed: {}", response.status)));
        }
        let field = |key: &str| response.body.get(key).and_then(Json::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
        match (field("authorization_code"), field("code_verifier")) {
            (Some(code), Some(verifier)) => Ok(Poll::Complete((code, verifier))),
            _ => Ok(Poll::Failed("Device token response missing authorization_code or code_verifier".to_owned())),
        }
    })?;
    ui.progress("Exchanging authorization code for tokens…");
    oauth::exchange(flow, &code, &endpoints.redirect_uri, &verifier)
}

/// The registered `openai-codex-device` login hook.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_with(&Endpoints::default(), &openai_codex::flow(), cx.ui).map(LoginOutcome::OAuth)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use serde_json::json;

    use super::*;
    use crate::auth::{common::test_server, device::tests::TestUi, openai_codex::test_jwt};

    #[test]
    fn polls_until_the_code_arrives_then_exchanges_it() {
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = polls.clone();
        let access = test_jwt(&json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acct-9", "chatgpt_plan_type": "pro"},
            "https://api.openai.com/profile": {"email": "me@example.com"}}));
        let token_body = json!({"access_token": access, "refresh_token": "rt", "expires_in": 3600}).to_string();
        let (base, seen) = test_server::serve(move |request| match request.path.as_str() {
            "/usercode" => (200, r#"{"device_auth_id":"da-1","user_code":"CODE-1","interval":"1"}"#.into()),
            "/token" => match counter.fetch_add(1, Ordering::SeqCst) {
                0 => (403, String::new()),
                1 => (404, String::new()),
                _ => (200, r#"{"authorization_code":"ac","code_verifier":"cv"}"#.into()),
            },
            "/oauth/token" => (200, token_body.clone()),
            _ => (404, String::new()),
        });
        let endpoints = Endpoints {
            usercode: format!("{base}/usercode"),
            token: format!("{base}/token"),
            verify: "https://auth.openai.com/codex/device".into(),
            redirect_uri: "https://auth.openai.com/deviceauth/callback".into(),
            pacing: Endpoints::default().pacing.fast(),
        };
        let mut flow = openai_codex::flow();
        flow.token_url = format!("{base}/oauth/token");
        let ui = TestUi::default();
        let credentials = login_with(&endpoints, &flow, &ui).unwrap();
        assert_eq!(credentials.account_id.as_deref(), Some("acct-9"));
        assert_eq!(credentials.refresh, "rt");
        let code = ui.codes.lock().unwrap()[0].clone();
        assert_eq!((code.user_code.as_str(), code.verification_uri.as_str()), ("CODE-1", "https://auth.openai.com/codex/device"));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests[0].param("client_id").as_deref(), Some(CLIENT_ID));
        assert_eq!(requests[1].param("device_auth_id").as_deref(), Some("da-1"));
        let exchange = requests.iter().find(|request| request.path == "/oauth/token").unwrap();
        assert_eq!(exchange.param("code").as_deref(), Some("ac"));
        assert_eq!(exchange.param("code_verifier").as_deref(), Some("cv"));
        assert_eq!(exchange.param("redirect_uri").as_deref(), Some("https://auth.openai.com/deviceauth/callback"));
        assert_eq!(exchange.param("grant_type").as_deref(), Some("authorization_code"));
    }

    #[test]
    fn server_errors_fail_the_login() {
        let (base, _) = test_server::serve(|request| match request.path.as_str() {
            "/usercode" => (200, r#"{"device_auth_id":"da","user_code":"c","interval":1}"#.into()),
            _ => (500, String::new()),
        });
        let endpoints = Endpoints {
            usercode: format!("{base}/usercode"),
            token: format!("{base}/token"),
            pacing: Endpoints::default().pacing.fast(),
            ..Endpoints::default()
        };
        let err = login_with(&endpoints, &openai_codex::flow(), &TestUi::default()).unwrap_err();
        assert_eq!(err.to_string(), "Device token polling failed: 500");
        let endpoints = Endpoints { usercode: format!("{base}/missing"), ..endpoints };
        assert!(
            login_with(&endpoints, &openai_codex::flow(), &TestUi::default()).unwrap_err().to_string().contains("initiation failed: 500")
        );
    }
}
