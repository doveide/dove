//! Kilo Gateway sign-in: Kilo's own device authorization.
//!
//! `POST /codes` answers `{code, verificationUrl, expiresIn}`; the user
//! enters the code at the URL while `GET /codes/{code}` answers 202 until
//! approved, then `{status: "approved", token}`. The token lasts a year.

use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};

use super::{
    LoginContext,
    support::{Http, REQUEST_TIMEOUT, encode_uri_component},
};
use crate::{
    auth::{
        DeviceCode, LoginOutcome, LoginUi,
        oauth::{OAuthCredentials, now_ms},
    },
    types::Json,
};

const DEVICE_AUTH_BASE_URL: &str = "https://api.kilo.ai/api/device-auth";
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const ONE_YEAR_MS: i64 = 365 * 24 * 60 * 60 * 1000;

/// `login "custom" hook="kilo"`.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_at(cx.ui, DEVICE_AUTH_BASE_URL, POLL_INTERVAL)
}

pub(crate) fn login_at(ui: &dyn LoginUi, base: &str, interval: Duration) -> anyhow::Result<LoginOutcome> {
    let http = Http::new(REQUEST_TIMEOUT);
    let started = http.post_json(&format!("{base}/codes"), &[], &Json::Object(Default::default()))?;
    if started.status == 429 {
        bail!("Too many pending authorization requests. Please try again later.");
    }
    if !started.ok() {
        bail!("Failed to initiate device authorization: {}", started.status);
    }
    let body = started.json().unwrap_or_default();
    let code = body.get("code").and_then(Json::as_str).filter(|code| !code.is_empty());
    let url = body.get("verificationUrl").and_then(Json::as_str).filter(|url| !url.is_empty());
    let expires_in = body.get("expiresIn").and_then(Json::as_f64).filter(|seconds| *seconds > 0.0);
    let (Some(code), Some(url), Some(expires_in)) = (code, url, expires_in) else {
        bail!("Kilo device authorization response missing required fields");
    };
    ui.device_code(&DeviceCode {
        user_code: code.to_owned(),
        verification_uri: url.to_owned(),
        verification_uri_complete: None,
        expires_in_secs: Some(expires_in as u64),
    });
    ui.progress(&format!("Enter code: {code}"));
    let poll_url = format!("{base}/codes/{}", encode_uri_component(code));
    let deadline = Instant::now() + Duration::from_secs_f64(expires_in);
    while Instant::now() < deadline {
        if ui.cancelled() {
            bail!("login cancelled");
        }
        let response = http.get(&poll_url, &[])?;
        match response.status {
            202 => {
                std::thread::sleep(interval);
                continue;
            }
            403 => bail!("Authorization was denied"),
            410 => bail!("Authorization code expired. Please try again."),
            status if !response.ok() => bail!("Failed to poll device authorization: {status}"),
            _ => {}
        }
        let answer = response.json().context("Kilo device authorization poll isn't JSON")?;
        match answer.get("status").and_then(Json::as_str) {
            Some("approved") => {
                if let Some(token) = answer.get("token").and_then(Json::as_str).filter(|token| !token.is_empty()) {
                    return Ok(LoginOutcome::OAuth(OAuthCredentials {
                        access: token.to_owned(),
                        expires: now_ms() + ONE_YEAR_MS,
                        ..Default::default()
                    }));
                }
            }
            Some("denied") => bail!("Authorization was denied"),
            Some("expired") => bail!("Authorization code expired. Please try again."),
            _ => {}
        }
        std::thread::sleep(interval);
    }
    bail!("Authentication timed out. Please try again.")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::{super::support::test_support::*, *};

    #[test]
    fn polls_until_approved() {
        let polls = AtomicUsize::new(0);
        let (base, seen) = serve(move |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/codes") => {
                Reply::json(200, json!({"code": "AB-12", "verificationUrl": "https://kilo.example/device", "expiresIn": 60}))
            }
            ("GET", "/codes/AB-12") => match polls.fetch_add(1, Ordering::SeqCst) {
                0 => Reply::status(202),
                1 => Reply::json(200, json!({"status": "pending"})),
                _ => Reply::json(200, json!({"status": "approved", "token": "kilo-token"})),
            },
            other => panic!("unexpected {other:?}"),
        });
        let ui = ScriptUi::default();
        let LoginOutcome::OAuth(credentials) = login_at(&ui, &base, Duration::from_millis(5)).unwrap() else { panic!() };
        assert_eq!(credentials.access, "kilo-token");
        assert!(credentials.expires > now_ms() + ONE_YEAR_MS - 60_000);
        assert_eq!(ui.opened.lock().unwrap().as_slice(), ["https://kilo.example/device"]);
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn denial_expiry_and_rate_limits_fail() {
        for (reply, message) in [
            (403, "Authorization was denied"),
            (410, "Authorization code expired. Please try again."),
            (500, "Failed to poll device authorization: 500"),
        ] {
            let (base, _) = serve(move |request| match request.method.as_str() {
                "POST" => Reply::json(200, json!({"code": "C", "verificationUrl": "https://k/d", "expiresIn": 60})),
                _ => Reply::status(reply),
            });
            let err = login_at(&ScriptUi::default(), &base, Duration::from_millis(1)).unwrap_err();
            assert_eq!(err.to_string(), message);
        }
        let (base, _) = serve(|_| Reply::status(429));
        assert!(login_at(&ScriptUi::default(), &base, Duration::from_millis(1)).unwrap_err().to_string().starts_with("Too many"));
        let (base, _) = serve(|_| Reply::json(200, json!({"code": "C"})));
        assert!(login_at(&ScriptUi::default(), &base, Duration::from_millis(1)).is_err());
    }
}
