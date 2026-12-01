//! Perplexity (Pro/Max) sign-in: borrow the legacy macOS app's session, or
//! email one-time code (plus an authenticator code when the account has
//! one). The session JWT is the credential; it has no `exp` as a rule, so it
//! never expires unless it says so, and it doesn't refresh.
//!
//! Browser SSO needs a host-managed browser that hands back cookies, which
//! dove doesn't have, so dove takes the email path.

use std::collections::BTreeMap;

use anyhow::{Context as _, bail};

use super::{
    LoginContext,
    support::{Http, HttpResponse, REQUEST_TIMEOUT, ask},
};
use crate::{
    auth::{LoginOutcome, LoginPrompt, LoginUi, common::NEVER_EXPIRES, oauth::OAuthCredentials},
    types::Json,
};

const API_VERSION: &str = "2.18";
const APP_USER_AGENT: &str = "Perplexity/641 CFNetwork/1568 Darwin/25.2.0";
const BASE_URL: &str = "https://www.perplexity.ai";

/// `login "custom" hook="perplexity"`.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    if (cx.env)("DOVE_AUTH_NO_BORROW").is_none() {
        cx.ui.progress("Checking for Perplexity desktop app...");
        if let Some(jwt) = native_app_token() {
            cx.ui.progress("Found Perplexity JWT from native app");
            return Ok(LoginOutcome::OAuth(jwt_credentials(&jwt, None)));
        }
    }
    email_login(cx.ui, BASE_URL).map(LoginOutcome::OAuth)
}

/// The legacy `ai.perplexity.mac` app's session (newer apps keep it in a
/// restricted Keychain).
#[cfg(target_os = "macos")]
fn native_app_token() -> Option<String> {
    let output = std::process::Command::new("defaults").args(["read", "ai.perplexity.mac", "authToken"]).output().ok()?;
    let token = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !token.is_empty() && token != "(null)").then_some(token)
}

#[cfg(not(target_os = "macos"))]
fn native_app_token() -> Option<String> {
    None
}

/// A JWT's `exp` minus five minutes, else never (Perplexity's sessions live
/// server-side).
fn jwt_credentials(jwt: &str, email: Option<String>) -> OAuthCredentials {
    let expires = crate::auth::common::jwt_expiry_ms(jwt, 5 * 60_000).unwrap_or(NEVER_EXPIRES);
    OAuthCredentials { access: jwt.to_owned(), refresh: jwt.to_owned(), expires, email, ..Default::default() }
}

/// The session's cookies, as a browser keeps them.
#[derive(Default)]
struct Cookies(BTreeMap<String, String>);

impl Cookies {
    fn header(&self) -> String {
        self.0.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ")
    }

    fn remember(&mut self, response: &HttpResponse) {
        for set_cookie in response.header_all("set-cookie") {
            let mut attributes = set_cookie.split(';');
            let Some((name, value)) = attributes.next().and_then(|pair| pair.split_once('=')) else { continue };
            let expired = attributes.any(|attribute| {
                let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                let key = key.trim().to_ascii_lowercase();
                (key == "max-age" && value.trim().parse::<i64>().is_ok_and(|age| age <= 0))
                    || (key == "expires" && value.contains("1970"))
            });
            let name = name.trim().to_owned();
            if expired {
                self.0.remove(&name);
            } else {
                self.0.insert(name, value.trim().to_owned());
            }
        }
    }
}

struct Session<'a> {
    http: Http,
    base: &'a str,
    cookies: Cookies,
}

impl Session<'_> {
    fn request(&mut self, method: &str, path: &str, body: Option<Json>) -> anyhow::Result<HttpResponse> {
        let cookie = self.cookies.header();
        let mut headers = vec![("User-Agent", APP_USER_AGENT), ("X-App-ApiVersion", API_VERSION)];
        if !cookie.is_empty() {
            headers.push(("Cookie", cookie.as_str()));
        }
        let url = format!("{}{path}", self.base);
        let response = match (method, body) {
            ("POST", Some(body)) => self.http.post_json(&url, &headers, &body)?,
            _ => self.http.get(&url, &headers)?,
        };
        self.cookies.remember(&response);
        Ok(response)
    }
}

fn reason(answer: &Json, fallback: &str) -> String {
    ["text", "error_code", "status"]
        .iter()
        .find_map(|field| answer.get(*field).and_then(Json::as_str))
        .unwrap_or(fallback)
        .to_owned()
}

/// Email a one-time code and trade it (and an authenticator code, when
/// asked) for the session JWT.
pub(crate) fn email_login(ui: &dyn LoginUi, base: &str) -> anyhow::Result<OAuthCredentials> {
    let email = ask(ui, LoginPrompt::new("Enter your Perplexity email address").placeholder("user@example.com"))?;
    let email = email.trim().to_owned();
    if email.is_empty() {
        bail!("Email is required for Perplexity login");
    }
    let mut session = Session { http: Http::new(REQUEST_TIMEOUT), base, cookies: Cookies::default() };

    ui.progress("Fetching Perplexity CSRF token...");
    let csrf = session.request("GET", "/api/auth/csrf", None)?;
    if !csrf.ok() {
        bail!("Perplexity CSRF request failed: {}", csrf.status);
    }
    let csrf_token = csrf
        .json()
        .and_then(|body| body.get("csrfToken").and_then(Json::as_str).map(str::to_owned))
        .context("Perplexity CSRF response missing csrfToken")?;

    ui.progress("Sending login code to your email...");
    let sent = session.request(
        "POST",
        "/api/auth/signin-email",
        Some(serde_json::json!({ "email": email, "csrfToken": csrf_token })),
    )?;
    if !sent.ok() {
        bail!("Perplexity send login code failed ({}): {}", sent.status, sent.text());
    }
    let otp = ask(ui, LoginPrompt::new("Enter the code sent to your email").placeholder("123456").secret())?;
    let otp = otp.trim();
    if otp.is_empty() {
        bail!("OTP code is required");
    }
    ui.progress("Verifying login code...");
    let verified = session.request(
        "POST",
        "/api/auth/signin-otp",
        Some(serde_json::json!({ "email": email, "otp": otp, "csrfToken": csrf_token })),
    )?;
    let mut answer = verified.json().unwrap_or_default();
    if !verified.ok() {
        bail!("Perplexity OTP verification failed: {}", reason(&answer, "OTP verification failed"));
    }

    let challenge = answer.get("challenge_token").and_then(Json::as_str).map(str::to_owned);
    if answer.get("status").and_then(Json::as_str) == Some("totp_challenge_required")
        && let Some(challenge) = challenge
    {
        let totp = ask(ui, LoginPrompt::new("Enter the code from your authenticator app").placeholder("123456").secret())?;
        let totp = totp.trim();
        if totp.is_empty() {
            bail!("Authenticator code is required");
        }
        ui.progress("Verifying authenticator code...");
        let verified = session.request(
            "POST",
            "/api/auth/totp/challenge-verify",
            Some(serde_json::json!({ "token": challenge, "code": totp })),
        )?;
        answer = verified.json().unwrap_or_default();
        if !verified.ok() {
            bail!("Perplexity authenticator verification failed: {}", reason(&answer, "TOTP verification failed"));
        }
        if answer.get("token").and_then(Json::as_str).is_none() {
            let cookie = ["__Secure-next-auth.session-token", "next-auth.session-token"]
                .iter()
                .find_map(|name| session.cookies.0.get(*name).cloned());
            answer = serde_json::json!({ "token": cookie, "status": "success" });
        }
    }

    let token = answer.get("token").or_else(|| answer.get("challenge_token")).and_then(Json::as_str).filter(|token| !token.is_empty());
    let status_ok = answer.get("status").and_then(Json::as_str).is_none_or(|status| status == "success");
    match token {
        Some(token) if answer.get("error_code").is_none_or(Json::is_null) && status_ok => Ok(jwt_credentials(token, Some(email))),
        _ => bail!("Perplexity OTP verification response rejected: {}", reason(&answer, "missing token")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::support::test_support::*, *};

    #[test]
    fn email_otp_with_authenticator_and_cookie_session() {
        let (base, seen) = serve(|request| match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/auth/csrf") => {
                assert_eq!(request.header("x-app-apiversion"), Some(API_VERSION));
                Reply::json(200, json!({"csrfToken": "csrf-1"})).header("set-cookie", "next-auth.csrf-token=abc; Path=/; HttpOnly")
            }
            ("POST", "/api/auth/signin-email") => {
                assert_eq!(request.header("cookie"), Some("next-auth.csrf-token=abc"));
                assert_eq!(request.json(), json!({"email": "me@example.com", "csrfToken": "csrf-1"}));
                Reply::json(200, json!({}))
            }
            ("POST", "/api/auth/signin-otp") => {
                assert_eq!(request.json()["otp"], "424242");
                Reply::json(200, json!({"status": "totp_challenge_required", "challenge_token": "ch"}))
                    .header("set-cookie", "next-auth.csrf-token=gone; Max-Age=0")
            }
            ("POST", "/api/auth/totp/challenge-verify") => {
                assert_eq!(request.header("cookie"), None, "the expired cookie is dropped");
                assert_eq!(request.json(), json!({"token": "ch", "code": "777777"}));
                Reply::json(200, json!({"status": "success"})).header("set-cookie", "__Secure-next-auth.session-token=sess-jwt; Secure")
            }
            other => panic!("unexpected {other:?}"),
        });
        let ui = ScriptUi::new(&[" me@example.com ", "424242", "777777"]);
        let credentials = email_login(&ui, &base).unwrap();
        assert_eq!(credentials.access, "sess-jwt");
        assert_eq!(credentials.email.as_deref(), Some("me@example.com"));
        assert_eq!(credentials.expires, NEVER_EXPIRES);
        assert!(ui.prompts.lock().unwrap()[1].secret);
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn jwt_expiry_and_failures() {
        let exp = crate::auth::openai_codex::test_jwt(&json!({"exp": 2_000_000_000}));
        assert_eq!(jwt_credentials(&exp, None).expires, 2_000_000_000_000 - 300_000);

        let (base, _) = serve(|request| match request.path.as_str() {
            "/api/auth/csrf" => Reply::json(200, json!({"csrfToken": "c"})),
            "/api/auth/signin-email" => Reply::json(200, json!({})),
            _ => Reply::json(401, json!({"error_code": "INVALID_OTP"})),
        });
        let err = email_login(&ScriptUi::new(&["a@b.c", "1"]), &base).unwrap_err();
        assert_eq!(err.to_string(), "Perplexity OTP verification failed: INVALID_OTP");
        assert!(email_login(&ScriptUi::new(&["  "]), &base).is_err());
    }
}
