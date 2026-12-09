//! Mistral Vibe browser sign-in, mirroring the Vibe Code CLI: it mints a
//! regular Mistral API key billed against the plan's Vibe Code quota.
//!
//! 1. `POST /api/vibe/sign-in {code_challenge, code_challenge_method}` →
//!    `{process_id, sign_in_url, poll_url, expires_at}`.
//! 2. The user approves at `sign_in_url`; `poll_url` answers
//!    `{status, exchange_token?}` (410 once expired, 429 when polled too
//!    often).
//! 3. `POST /api/vibe/sign-in/{process_id}/exchange {exchange_token,
//!    code_verifier}` → `{api_key}`.

use std::time::{Duration, Instant, SystemTime};

use anyhow::bail;

use super::{
    LoginContext,
    support::{Http, HttpResponse, REQUEST_TIMEOUT, encode_uri_component},
};
use crate::{
    auth::{LoginOutcome, LoginUi, oauth::Pkce},
    types::Json,
};

const CONSOLE_ORIGIN: &str = "https://console.mistral.ai";
/// The Vibe CLI's poll cadence and failure budget.
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_CONSECUTIVE_POLL_FAILURES: u32 = 3;
/// The longest `Retry-After` honoured, so one big value can't hide an approval.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
/// The console's `error_code` when the workspace may not mint keys.
const WORKSPACE_DENIED_ERROR_CODE: i64 = 9004;
const EXPIRED_MESSAGE: &str = "Mistral sign-in expired; sign in again";

/// `login "custom" hook="mistral-vibe-sign-in"`: the minted key, stored as
/// a plain API key.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_at(cx.ui, CONSOLE_ORIGIN, POLL_INTERVAL)
}

/// Only console URLs at or below `base_path` (segment-aware).
fn console_url(origin: &str, value: &str, base_path: &str, message: &str) -> anyhow::Result<String> {
    let path = value.strip_prefix(origin).filter(|rest| rest.is_empty() || rest.starts_with('/'));
    let ok = path.is_some_and(|path| {
        let path = path.split(['?', '#']).next().unwrap_or(path);
        let path = if path.is_empty() { "/" } else { path };
        base_path.is_empty() || path == base_path || path.starts_with(&format!("{base_path}/"))
    });
    if !ok {
        bail!("{message}: unexpected URL {value}");
    }
    Ok(value.to_owned())
}

/// RFC 3339 → Unix seconds (`Date.parse` for the console's `expires_at`).
fn parse_rfc3339(text: &str) -> Option<f64> {
    let (date, time) = text.trim().split_once(['T', ' '])?;
    let mut date_parts = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date_parts.next()??, date_parts.next()??, date_parts.next()??);
    let (clock, offset_seconds) = if let Some(clock) = time.strip_suffix(['Z', 'z']) {
        (clock, 0)
    } else {
        let at = time.rfind(['+', '-'])?;
        let (clock, offset) = time.split_at(at);
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let (hours, minutes) = offset[1..].split_once(':').unwrap_or((&offset[1..3.min(offset.len())], "0"));
        (clock, sign * (hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().ok()? * 60))
    };
    let mut clock_parts = clock.splitn(3, ':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next()?.parse().ok()?;
    let second: f64 = clock_parts.next().unwrap_or("0").parse().ok()?;
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hour * 3600 + minute * 60 - offset_seconds) as f64 + second)
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// `Retry-After` in seconds or as an HTTP date (seconds only here, as the
/// console sends).
fn retry_after(response: &HttpResponse) -> Option<Duration> {
    let value = response.header_all("retry-after").next()?;
    let seconds: f64 = value.trim().parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds).min(MAX_RETRY_AFTER))
}

pub(crate) fn login_at(ui: &dyn LoginUi, origin: &str, interval: Duration) -> anyhow::Result<LoginOutcome> {
    let http = Http::new(REQUEST_TIMEOUT);
    let pkce = Pkce::new();
    let message = "Failed to start Mistral browser sign-in";
    let started = http.post_json(
        &format!("{origin}/api/vibe/sign-in"),
        &[],
        &serde_json::json!({ "code_challenge": pkce.challenge, "code_challenge_method": "S256" }),
    )?;
    if !started.ok() {
        bail!("{message}: HTTP {}", started.status);
    }
    let body = started.json().unwrap_or_default();
    let field = |name: &str| body.get(name).and_then(Json::as_str);
    let (Some(process_id), Some(sign_in_url), Some(poll_url), Some(expires_at)) =
        (field("process_id").filter(|id| !id.is_empty()), field("sign_in_url"), field("poll_url"), field("expires_at"))
    else {
        bail!("{message}: malformed response");
    };
    let Some(expires_at) = parse_rfc3339(expires_at) else { bail!("{message}: invalid expires_at") };
    let sign_in_url = console_url(origin, sign_in_url, "", message)?;
    let poll_url = console_url(origin, poll_url, "/api", message)?;

    ui.open_url(&sign_in_url);
    ui.progress("Sign in with your Mistral account and approve Mistral Vibe access, then return here.");
    ui.progress("Waiting for Mistral sign-in to complete...");
    let deadline = Instant::now() + Duration::from_secs_f64((expires_at - unix_now()).max(0.0));
    let mut failures = 0;
    let mut wait = interval;
    let exchange_token = loop {
        if Instant::now() >= deadline {
            bail!(EXPIRED_MESSAGE);
        }
        if ui.cancelled() {
            bail!("login cancelled");
        }
        std::thread::sleep(wait);
        wait = interval;
        let response = http.get(&poll_url, &[]);
        if let Ok(response) = &response {
            if response.status == 410 {
                bail!(EXPIRED_MESSAGE);
            }
            if response.status == 429 {
                failures = 0;
                wait = retry_after(response).map_or(interval * 2, |after| after.max(interval));
                continue;
            }
        }
        let answer = response.as_ref().ok().filter(|response| response.ok()).and_then(HttpResponse::json);
        let status = answer.as_ref().and_then(|answer| answer.get("status")).and_then(Json::as_str).map(str::to_owned);
        let Some(status) = status else {
            failures += 1;
            if failures < MAX_CONSECUTIVE_POLL_FAILURES {
                continue;
            }
            let reason = match &response {
                Err(_) => "request failed".to_owned(),
                Ok(response) if response.ok() => "malformed response".to_owned(),
                Ok(response) => format!("HTTP {}", response.status),
            };
            bail!("Mistral sign-in status unavailable: {reason}");
        };
        failures = 0;
        let answer = answer.unwrap_or_default();
        match status.as_str() {
            "pending" => continue,
            "completed" => match answer.get("exchange_token").and_then(Json::as_str) {
                Some(token) if !token.is_empty() => break token.to_owned(),
                _ => bail!("Mistral sign-in completed without an exchange token"),
            },
            "expired" => bail!(EXPIRED_MESSAGE),
            "denied" => bail!("Mistral sign-in was denied"),
            "error" => match answer.get("message").and_then(Json::as_str).filter(|text| !text.is_empty()) {
                Some(text) => bail!("{text}"),
                None => bail!("Mistral sign-in failed"),
            },
            other => bail!("Mistral sign-in returned unknown state \"{other}\""),
        }
    };

    ui.progress("Exchanging sign-in for a Mistral API key...");
    let message = "Failed to exchange Mistral sign-in for an API key";
    let exchanged = http.post_json(
        &format!("{origin}/api/vibe/sign-in/{}/exchange", encode_uri_component(process_id)),
        &[],
        &serde_json::json!({ "exchange_token": exchange_token, "code_verifier": pkce.verifier }),
    )?;
    let body = exchanged.json();
    if exchanged.status == 403
        && body.as_ref().and_then(|body| body.get("error_code")).and_then(Json::as_i64) == Some(WORKSPACE_DENIED_ERROR_CODE)
    {
        bail!(
            "Your Mistral workspace can't be used for Mistral Vibe; sign in again and pick another workspace in the browser, or ask your administrator"
        );
    }
    if !exchanged.ok() {
        bail!("{message}: HTTP {}", exchanged.status);
    }
    match body.as_ref().and_then(|body| body.get("api_key")).and_then(Json::as_str) {
        Some(key) if !key.is_empty() => Ok(LoginOutcome::ApiKey(key.to_owned())),
        _ => bail!("{message}: no api_key"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use serde_json::json;

    use super::{super::support::test_support::*, *};
    use crate::auth::oauth::challenge;

    #[test]
    fn rfc3339_dates() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_rfc3339("2026-11-13T10:00:00+01:00"), parse_rfc3339("2026-11-13T09:00:00Z"));
        assert_eq!(parse_rfc3339("2000-03-01T00:00:00.5Z"), Some(951_868_800.5));
        assert_eq!(parse_rfc3339("not a date"), None);
    }

    fn expires_soon() -> String {
        // An hour from now, in UTC.
        let seconds = unix_now() as i64 + 3600;
        let days = seconds.div_euclid(86_400);
        let rem = seconds.rem_euclid(86_400);
        // civil_from_days
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
    }

    #[test]
    fn signs_in_and_exchanges_for_a_key() {
        let polls = Arc::new(AtomicUsize::new(0));
        let challenge_seen = Arc::new(std::sync::Mutex::new(String::new()));
        let expires = expires_soon();
        let (origin, seen) = {
            let polls = polls.clone();
            let challenge_seen = challenge_seen.clone();
            let origin_cell: Arc<std::sync::OnceLock<String>> = Arc::default();
            let cell = origin_cell.clone();
            let served = serve(move |request| {
                let origin = cell.get().cloned().unwrap_or_default();
                match (request.method.as_str(), request.path.as_str()) {
                    ("POST", "/api/vibe/sign-in") => {
                        assert_eq!(request.json()["code_challenge_method"], "S256");
                        *challenge_seen.lock().unwrap() = request.json()["code_challenge"].as_str().unwrap().to_owned();
                        Reply::json(
                            200,
                            json!({
                                "process_id": "p 1",
                                "sign_in_url": format!("{origin}/vibe/sign-in/p1"),
                                "poll_url": format!("{origin}/api/vibe/sign-in/p1"),
                                "expires_at": expires,
                            }),
                        )
                    }
                    ("GET", "/api/vibe/sign-in/p1") => match polls.fetch_add(1, Ordering::SeqCst) {
                        0 => Reply::status(429).header("retry-after", "0"),
                        1 => Reply::status(502),
                        2 => Reply::json(200, json!({"status": "pending"})),
                        _ => Reply::json(200, json!({"status": "completed", "exchange_token": "xt"})),
                    },
                    ("POST", "/api/vibe/sign-in/p%201/exchange") => {
                        let body = request.json();
                        assert_eq!(body["exchange_token"], "xt");
                        let verifier = body["code_verifier"].as_str().unwrap();
                        assert_eq!(challenge(verifier), *challenge_seen.lock().unwrap());
                        Reply::json(200, json!({"api_key": "mistral-key"}))
                    }
                    other => panic!("unexpected {other:?}"),
                }
            });
            origin_cell.set(served.0.clone()).unwrap();
            served
        };
        let ui = ScriptUi::default();
        let outcome = login_at(&ui, &origin, Duration::from_millis(5)).unwrap();
        assert_eq!(outcome, LoginOutcome::ApiKey("mistral-key".into()));
        assert_eq!(ui.opened.lock().unwrap()[0], format!("{origin}/vibe/sign-in/p1"));
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[test]
    fn foreign_urls_and_denials_fail() {
        let (origin, _) = serve(|_| {
            Reply::json(
                200,
                json!({"process_id": "p", "sign_in_url": "https://evil.example/x", "poll_url": "https://evil.example/api", "expires_at": "2099-01-01T00:00:00Z"}),
            )
        });
        let err = login_at(&ScriptUi::default(), &origin, Duration::from_millis(1)).unwrap_err();
        assert!(err.to_string().contains("unexpected URL"), "{err}");
        assert!(console_url("https://c", "https://c/api-x/1", "/api", "m").is_err());
        assert!(console_url("https://c", "https://c/api/1", "/api", "m").is_ok());
        assert!(console_url("https://c", "https://c.evil/api", "/api", "m").is_err());
    }
}
