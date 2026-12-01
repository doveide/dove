//! Cursor sign-in (`login "custom" hook="cursor"`, `refresh hook="cursor"`):
//! the browser opens `cursor.com/loginDeepControl` with a PKCE challenge and
//! a request uuid while dove polls `api2.cursor.sh/auth/poll` for the
//! tokens; renewal posts the IDE's refresh grant to `/oauth/token`.
//!
//! The client id is the Cursor IDE's.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::bail;
use serde_json::json;

use super::{Env, LoginContext};
use crate::{
    auth::{
        LoginOutcome, LoginUi,
        common::{self, decode_jwt_payload, jwt_expiry_ms},
        oauth::{OAuthCredentials, Pkce, TokenError, form_encode, now_ms},
    },
    catalog::spec::ProviderSpec,
    providers::uuid_v4,
    types::Json,
};

const LOGIN_URL: &str = "https://cursor.com/loginDeepControl";
const POLL_URL: &str = "https://api2.cursor.sh/auth/poll";
const REFRESH_URL: &str = "https://api2.cursor.sh/oauth/token";
/// The account profile the Cursor IDE and CLI read (Connect RPC, bearer).
/// cursor.com's `/api/auth/me` resolves only WorkOS ids.
const GET_ME_URL: &str = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetMe";
/// The OAuth client the Cursor IDE renews its login session with.
const CLIENT_ID: &str = "KbZUR41cY7W6zRSdpSUJ7I7mLYBKOCmB";

const POLL_MAX_ATTEMPTS: u32 = 150;
const POLL_BASE_DELAY: Duration = Duration::from_secs(1);
const POLL_MAX_DELAY: Duration = Duration::from_secs(10);
const POLL_BACKOFF: f64 = 1.2;
const PROFILE_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Stored expiry is the token's `exp` minus this.
const EXPIRY_SKEW_MS: i64 = 5 * 60 * 1000;

/// Where the flow talks to; tests point it at a fake.
struct Endpoints {
    login: String,
    poll: String,
    refresh: String,
    get_me: String,
    poll_base_delay: Duration,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            login: LOGIN_URL.into(),
            poll: POLL_URL.into(),
            refresh: REFRESH_URL.into(),
            get_me: GET_ME_URL.into(),
            poll_base_delay: POLL_BASE_DELAY,
        }
    }
}

pub(crate) fn login(ctx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_with(&Endpoints::default(), ctx.ui).map(LoginOutcome::OAuth)
}

pub(crate) fn refresh(_provider: &ProviderSpec, stored: &OAuthCredentials, _env: Env<'_>) -> anyhow::Result<OAuthCredentials> {
    refresh_with(&Endpoints::default(), stored)
}

fn login_with(endpoints: &Endpoints, ui: &dyn LoginUi) -> anyhow::Result<OAuthCredentials> {
    let pkce = Pkce::new();
    let uuid = uuid_v4();
    let query = form_encode([
        ("challenge", pkce.challenge.as_str()),
        ("uuid", uuid.as_str()),
        ("mode", "login"),
        ("redirectTarget", "cli"),
    ]);
    ui.open_url(&format!("{}?{query}", endpoints.login));
    ui.progress("Waiting for browser authentication...");
    let (access, refresh) = poll(endpoints, ui, &uuid, &pkce.verifier)?;
    let credentials = OAuthCredentials { expires: token_expiry(&access), access, refresh, ..Default::default() };
    Ok(with_email(endpoints, credentials))
}

/// Poll until the browser login lands: 404 means not yet; three failures
/// in a row (an error status or the network) end the login.
fn poll(endpoints: &Endpoints, ui: &dyn LoginUi, uuid: &str, verifier: &str) -> anyhow::Result<(String, String)> {
    let mut delay = endpoints.poll_base_delay;
    let mut consecutive_errors = 0;
    let url = format!("{}?{}", endpoints.poll, form_encode([("uuid", uuid), ("verifier", verifier)]));
    for _ in 0..POLL_MAX_ATTEMPTS {
        if !sleep_unless_cancelled(delay, ui) {
            bail!("Cursor login cancelled");
        }
        match common::send("GET", &url, &[], None, REQUEST_TIMEOUT) {
            Ok(response) if response.status == 404 => {
                consecutive_errors = 0;
                delay = delay.mul_f64(POLL_BACKOFF).min(POLL_MAX_DELAY);
                continue;
            }
            Ok(response) if response.ok() => {
                let field = |name: &str| response.body.get(name).and_then(Json::as_str).unwrap_or_default().to_owned();
                return Ok((field("accessToken"), field("refreshToken")));
            }
            Ok(response) => log::debug!("Cursor auth poll answered {}", response.status),
            Err(error) => log::debug!("Cursor auth poll failed: {error:#}"),
        }
        consecutive_errors += 1;
        if consecutive_errors >= 3 {
            bail!("Too many consecutive errors during Cursor auth polling");
        }
    }
    bail!("Cursor authentication polling timeout")
}

fn sleep_unless_cancelled(duration: Duration, ui: &dyn LoginUi) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if ui.cancelled() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

fn refresh_with(endpoints: &Endpoints, stored: &OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
    let body = json!({"grant_type": "refresh_token", "client_id": CLIENT_ID, "refresh_token": stored.refresh});
    let response = common::send("POST", &endpoints.refresh, &[], Some(("application/json", body.to_string())), REQUEST_TIMEOUT)?;
    if !response.ok() {
        let detail = match &response.body {
            Json::String(text) => text.clone(),
            other => other.to_string(),
        };
        return Err(TokenError { status: response.status, message: format!("Cursor token refresh failed: {detail}") }.into());
    }
    // Cursor answers a session it will not renew with 200, an empty token
    // and `shouldLogout`.
    if response.body.get("shouldLogout").and_then(Json::as_bool) == Some(true) {
        return Err(TokenError {
            status: 401,
            message: "invalid_grant: Cursor ended this session; sign in to Cursor again".to_owned(),
        }
        .into());
    }
    let Some(access) = response.body.get("access_token").and_then(Json::as_str).filter(|token| !token.is_empty()) else {
        bail!("Cursor token refresh returned no access token");
    };
    // The renewal answers only an access token; the IDE keeps its stored
    // refresh token unless a rotated one comes back.
    let refresh = response
        .body
        .get("refresh_token")
        .and_then(Json::as_str)
        .filter(|token| !token.is_empty())
        .unwrap_or(&stored.refresh)
        .to_owned();
    let refreshed = OAuthCredentials {
        access: access.to_owned(),
        refresh,
        expires: token_expiry(access),
        ..stored.clone()
    };
    // A login stored before email capture gains it here.
    Ok(if stored.email.is_some() { refreshed } else { with_email(endpoints, refreshed) })
}

/// `exp` minus five minutes, else an hour from now.
fn token_expiry(token: &str) -> i64 {
    jwt_expiry_ms(token, EXPIRY_SKEW_MS).unwrap_or_else(|| now_ms() + 3_600_000)
}

/// The full `sub` claim (`github|1245379`, `auth0|user_…`).
fn token_subject(token: &str) -> Option<String> {
    let sub = decode_jwt_payload(token)?.get("sub")?.as_str()?.trim().to_owned();
    (!sub.is_empty()).then_some(sub)
}

/// The account email from Cursor's profile; a failed or foreign lookup
/// leaves it off (a stalled lookup must not lose minted tokens).
fn with_email(endpoints: &Endpoints, mut credentials: OAuthCredentials) -> OAuthCredentials {
    match fetch_email(endpoints, &credentials.access) {
        Ok(Some(email)) => credentials.email = Some(email),
        Ok(None) => {}
        Err(error) => log::debug!("Cursor profile lookup failed: {error:#}"),
    }
    credentials
}

fn fetch_email(endpoints: &Endpoints, access: &str) -> anyhow::Result<Option<String>> {
    let Some(subject) = token_subject(access) else { return Ok(None) };
    let headers = [
        ("Accept".to_owned(), "application/json".to_owned()),
        ("Authorization".to_owned(), format!("Bearer {access}")),
        ("Connect-Protocol-Version".to_owned(), "1".to_owned()),
    ];
    let response = common::send("POST", &endpoints.get_me, &headers, Some(("application/json", "{}".to_owned())), PROFILE_TIMEOUT)?;
    if !response.ok() {
        bail!("Cursor profile request failed: {}", response.status);
    }
    if response.body.get("authId").and_then(Json::as_str) != Some(subject.as_str()) {
        return Ok(None);
    }
    Ok(response.body.get("email").and_then(Json::as_str).map(str::trim).filter(|email| !email.is_empty()).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    use super::*;
    use crate::auth::{common::test_server::serve, oauth::parse_query};

    const EMAIL: &str = "dev@example.com";

    fn access_token(label: &str) -> String {
        let claims = json!({"sub": "github|user_1", "exp": now_ms() / 1000 + 86_400, "label": label});
        format!("header.{}.signature", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    struct Ui {
        opened: Mutex<Vec<String>>,
    }

    impl LoginUi for Ui {
        fn open_url(&self, url: &str) {
            self.opened.lock().unwrap().push(url.to_owned());
        }
        fn prompt_paste(&self, _message: &str) -> Option<String> {
            None
        }
    }

    fn endpoints(base: &str) -> Endpoints {
        Endpoints {
            login: format!("{base}/loginDeepControl"),
            poll: format!("{base}/auth/poll"),
            refresh: format!("{base}/oauth/token"),
            get_me: format!("{base}/aiserver.v1.DashboardService/GetMe"),
            poll_base_delay: Duration::from_millis(5),
        }
    }

    #[test]
    fn login_polls_until_the_browser_finishes_and_reads_the_email() {
        let access = access_token("login");
        let polls = std::sync::Arc::new(AtomicUsize::new(0));
        let (base, seen) = {
            let access = access.clone();
            let polls = polls.clone();
            serve(move |request| {
                if request.path.starts_with("/auth/poll?") {
                    if polls.fetch_add(1, Ordering::SeqCst) < 2 {
                        return (404, String::new());
                    }
                    return (200, json!({"accessToken": access, "refreshToken": "refresh-1"}).to_string());
                }
                if request.path == "/aiserver.v1.DashboardService/GetMe" {
                    return (200, json!({"authId": "github|user_1", "email": EMAIL}).to_string());
                }
                (500, String::new())
            })
        };
        let ui = Ui { opened: Mutex::new(Vec::new()) };
        let credentials = login_with(&endpoints(&base), &ui).unwrap();
        assert_eq!(credentials.access, access);
        assert_eq!(credentials.refresh, "refresh-1");
        assert_eq!(credentials.email.as_deref(), Some(EMAIL));
        let exp = decode_jwt_payload(&access).unwrap()["exp"].as_i64().unwrap();
        assert_eq!(credentials.expires, exp * 1000 - EXPIRY_SKEW_MS);

        // The browser URL carries the challenge for the verifier the poll sends.
        let opened = ui.opened.lock().unwrap()[0].clone();
        let (url, query) = opened.split_once('?').unwrap();
        assert_eq!(url, format!("{base}/loginDeepControl"));
        let params = parse_query(query);
        let param = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).unwrap();
        assert_eq!((param("mode"), param("redirectTarget")), ("login".to_owned(), "cli".to_owned()));
        let seen = seen.lock().unwrap();
        let poll = seen.iter().find(|request| request.path.starts_with("/auth/poll?")).unwrap();
        let poll_params = parse_query(poll.path.split_once('?').unwrap().1);
        let verifier = &poll_params.iter().find(|(key, _)| key == "verifier").unwrap().1;
        assert_eq!(crate::auth::oauth::challenge(verifier), param("challenge"));
        assert_eq!(&poll_params.iter().find(|(key, _)| key == "uuid").unwrap().1, &param("uuid"));
        let get_me = seen.iter().find(|request| request.path.ends_with("GetMe")).unwrap();
        assert_eq!(get_me.header("authorization"), Some(format!("Bearer {access}").as_str()));
        assert_eq!(get_me.header("connect-protocol-version"), Some("1"));
        assert_eq!(get_me.body, "{}");
    }

    #[test]
    fn three_poll_failures_in_a_row_end_the_login() {
        let (base, _) = serve(|_| (500, String::new()));
        let ui = Ui { opened: Mutex::new(Vec::new()) };
        let error = login_with(&endpoints(&base), &ui).unwrap_err().to_string();
        assert!(error.contains("Too many consecutive errors"), "{error}");
    }

    #[test]
    fn a_foreign_profile_leaves_the_email_off() {
        let (base, _) = serve(|_| (200, json!({"authId": "google|other", "email": EMAIL}).to_string()));
        let credentials = with_email(&endpoints(&base), OAuthCredentials { access: access_token("x"), ..Default::default() });
        assert_eq!(credentials.email, None);
    }

    fn stored(access: &str, email: Option<&str>) -> OAuthCredentials {
        OAuthCredentials {
            access: access.into(),
            refresh: "session".into(),
            expires: now_ms() - 1,
            email: email.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn refresh_renews_the_access_token_and_keeps_the_refresh_token() {
        let fresh = access_token("fresh");
        let (base, seen) = {
            let fresh = fresh.clone();
            serve(move |request| {
                if request.path == "/oauth/token" {
                    let renewed = request.param("grant_type").as_deref() == Some("refresh_token")
                        && request.param("client_id").as_deref() == Some(CLIENT_ID)
                        && request.param("refresh_token").as_deref() == Some("session");
                    return if renewed {
                        (200, json!({"access_token": fresh, "id_token": "", "shouldLogout": false}).to_string())
                    } else {
                        (200, json!({"access_token": "", "shouldLogout": true}).to_string())
                    };
                }
                (200, json!({"authId": "github|user_1", "email": EMAIL}).to_string())
            })
        };
        let renewed = refresh_with(&endpoints(&base), &stored("stale", None)).unwrap();
        assert_eq!((renewed.access.as_str(), renewed.refresh.as_str()), (fresh.as_str(), "session"));
        assert_eq!(renewed.email.as_deref(), Some(EMAIL), "a login without an email gains it");
        assert!(seen.lock().unwrap().iter().any(|request| request.path.ends_with("GetMe")));
    }

    #[test]
    fn a_rotated_refresh_token_is_stored() {
        let fresh = access_token("fresh");
        let (base, seen) = {
            let fresh = fresh.clone();
            serve(move |_| (200, json!({"access_token": fresh, "refresh_token": "rotated"}).to_string()))
        };
        let renewed = refresh_with(&endpoints(&base), &stored("stale", Some(EMAIL))).unwrap();
        assert_eq!(renewed.refresh, "rotated");
        assert_eq!(renewed.email.as_deref(), Some(EMAIL));
        assert_eq!(seen.lock().unwrap().len(), 1, "a stored email skips the profile lookup");
    }

    #[test]
    fn should_logout_disables_the_login() {
        let (base, _) = serve(|_| (200, json!({"access_token": "", "id_token": "", "shouldLogout": true}).to_string()));
        let error = refresh_with(&endpoints(&base), &stored("stale", Some(EMAIL))).unwrap_err();
        let token_error = error.downcast_ref::<TokenError>().expect("a TokenError");
        assert_eq!(token_error.status, 401);
        assert!(token_error.message.starts_with("invalid_grant"));

        let (base, _) = serve(|_| (400, json!({"error": "invalid_grant"}).to_string()));
        let error = refresh_with(&endpoints(&base), &stored("stale", Some(EMAIL))).unwrap_err();
        assert_eq!(error.downcast_ref::<TokenError>().unwrap().status, 400);
    }

    #[test]
    fn an_opaque_token_expires_in_an_hour() {
        let before = now_ms();
        let expiry = token_expiry("not-a-jwt");
        assert!(expiry >= before + 3_600_000 - 1_000 && expiry <= now_ms() + 3_600_000);
    }
}
