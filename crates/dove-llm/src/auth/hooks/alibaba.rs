//! Alibaba Coding Plan and QwenCloud Token Plan: region-picking key logins.
//!
//! Both plans ship regionally separate keys (International vs China), so the
//! login asks for the region (or a custom base URL) before the key, checks
//! the key there, and keeps the chosen base URL with it so requests go to
//! the same region.

use anyhow::bail;

use super::{
    Env, LoginContext, Prepared,
    support::{ask, ask_required, validate_chat, validate_models},
};
use crate::{
    auth::{LoginOutcome, LoginPrompt as Prompt, LoginUi, oauth::OAuthCredentials},
    types::Json,
};

const CODING_AUTH_URL: &str = "https://modelstudio.console.alibabacloud.com/";
const CODING_CHINA_AUTH_URL: &str = "https://bailian.console.aliyun.com/?tab=model#/api-key";
pub const CODING_BASE_URL: &str = "https://coding-intl.dashscope.aliyuncs.com/v1";
pub const CODING_CHINA_BASE_URL: &str = "https://coding.dashscope.aliyuncs.com/v1";
const CODING_VALIDATION_MODEL: &str = "qwen3.5-plus";

const TOKEN_AUTH_URL: &str = "https://home.qwencloud.com/billing/subscription/token-plan-individual";
const TOKEN_CHINA_AUTH_URL: &str = "https://www.aliyun.com/benefit/scene/tokenplan";
/// International (Singapore); keys from one region fail in the other.
pub const TOKEN_PLAN_BASE_URL: &str = "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1";
pub const TOKEN_PLAN_CN_BASE_URL: &str = "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1";

/// JavaScript's `Number.MAX_SAFE_INTEGER`: "never" for these keys.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Where a login's validation goes; tests point it at a local server.
pub(crate) struct Validator<'a> {
    pub chat: &'a dyn Fn(&str, &str, &str, &str) -> anyhow::Result<()>,
    pub models: &'a dyn Fn(&str, &str, &str) -> anyhow::Result<()>,
}

const LIVE: Validator<'static> = Validator { chat: &validate_chat, models: &validate_models };

fn custom_url(ui: &dyn LoginUi, message: &str, placeholder: &str) -> anyhow::Result<String> {
    let url = ask(ui, Prompt::new(message).placeholder(placeholder))?;
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() {
        bail!("Custom URL is required for option 3");
    }
    Ok(url.to_owned())
}

/// `login "custom" hook="alibaba-coding-plan"`.
pub(crate) fn login_coding_plan(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    coding_plan_with(cx.ui, &LIVE)
}

pub(crate) fn coding_plan_with(ui: &dyn LoginUi, validator: &Validator<'_>) -> anyhow::Result<LoginOutcome> {
    let choice = ask(
        ui,
        Prompt::new("Select Alibaba Coding Plan endpoint: 1=International (default), 2=China, 3=Custom — enter 1, 2, or 3")
            .placeholder("1"),
    )?;
    let choice = choice.trim();
    let (base_url, auth_url, instructions) = match choice {
        "2" => (
            CODING_CHINA_BASE_URL.to_owned(),
            CODING_CHINA_AUTH_URL,
            "Copy your API key from the Alibaba Cloud Bailian console (China mainland)",
        ),
        "3" => (
            custom_url(ui, "Enter custom base URL", "https://your-proxy.com/v1")?,
            CODING_AUTH_URL,
            "Copy your API key from the Alibaba Cloud DashScope console",
        ),
        _ => (CODING_BASE_URL.to_owned(), CODING_AUTH_URL, "Copy your API key from the Alibaba Cloud DashScope console (International)"),
    };
    ui.open_url(auth_url);
    ui.progress(instructions);
    let key =
        ask_required(ui, Prompt::new("Paste your Alibaba Coding Plan API key").placeholder("sk-...").secret(), "An API key is required")?;
    ui.progress("Validating API key...");
    if choice == "3" {
        (validator.models)("Alibaba Coding Plan", &key, &format!("{base_url}/models"))?;
    } else {
        (validator.chat)("Alibaba Coding Plan", &key, &base_url, CODING_VALIDATION_MODEL)?;
    }
    let mut credentials = OAuthCredentials { access: key.clone(), refresh: key, expires: MAX_SAFE_INTEGER, ..Default::default() };
    credentials.extra.insert("enterpriseUrl".to_owned(), Json::String(base_url));
    Ok(LoginOutcome::OAuth(credentials))
}

/// `login "custom" hook="alibaba-token-plan"`.
pub(crate) fn login_token_plan(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    token_plan_with(cx.ui, &LIVE)
}

pub(crate) fn token_plan_with(ui: &dyn LoginUi, validator: &Validator<'_>) -> anyhow::Result<LoginOutcome> {
    let choice = ask(
        ui,
        Prompt::new("Select QwenCloud Token Plan region: 1=International (default), 2=China (Beijing), 3=Custom — enter 1, 2, or 3")
            .placeholder("1"),
    )?;
    let (base_url, auth_url, instructions) = match choice.trim() {
        "2" => (
            TOKEN_PLAN_CN_BASE_URL.to_owned(),
            TOKEN_CHINA_AUTH_URL,
            "Subscribe to the China (Beijing) 百炼 Token Plan and copy its dedicated API key",
        ),
        "3" => (
            custom_url(ui, "Enter custom Token Plan base URL", "https://token-plan.<region>.maas.aliyuncs.com/compatible-mode/v1")?,
            TOKEN_AUTH_URL,
            "Copy your Token Plan API key for the custom endpoint",
        ),
        _ => (
            TOKEN_PLAN_BASE_URL.to_owned(),
            TOKEN_AUTH_URL,
            "Subscribe to Token Plan Individual and copy its dedicated API key. Keep this page open; the next prompt explains how to enable optional quota reporting.",
        ),
    };
    ui.open_url(auth_url);
    ui.progress(instructions);
    let key = ask_required(
        ui,
        Prompt::new("Paste your QwenCloud Token Plan API key").placeholder("sk-sp-...").secret(),
        "An API key is required",
    )?;
    ui.progress("Validating API key...");
    (validator.models)("QwenCloud Token Plan", &key, &format!("{base_url}/models"))?;

    let china = base_url == TOKEN_PLAN_CN_BASE_URL;
    let host = if china { "bailian-cs.console.aliyun.com" } else { "cs-data.qwencloud.com" };
    let cookie = ask(
        ui,
        Prompt::new(format!(
            "Optional quota reporting: open browser DevTools → Network, reload the Token Plan page, filter for api.json, and select the {host}/data/api.json request whose api query ends in /tokenplan/personal/api/v2/usage. Copy Request Headers → Cookie, then paste the complete name=value; ... value here, or press Enter to skip."
        ))
        .placeholder("name=value; name=value; ...")
        .secret()
        .allow_empty(),
    )?;
    let cookie = cookie.trim();
    let cookie = cookie.get(..7).filter(|prefix| prefix.eq_ignore_ascii_case("cookie:")).map_or(cookie, |_| cookie[7..].trim());
    let well_formed = cookie
        .split(';')
        .any(|segment| segment.split_once('=').is_some_and(|(name, value)| !name.trim().is_empty() && !value.trim().is_empty()));
    if !cookie.is_empty() && !well_formed {
        bail!(
            "Invalid QwenCloud Cookie header. Copy the complete Cookie request header from the {host} usage request, not a single cookie value."
        );
    }
    // International logins keep the bare (or cookie) form; only another
    // region is stored, so it overrides the catalog base URL.
    let region = (base_url != TOKEN_PLAN_BASE_URL).then_some(base_url.as_str());
    Ok(LoginOutcome::ApiKey(serialize_token_plan(&key, cookie, region)))
}

fn valid_token(token: &str) -> bool {
    let body = token.strip_prefix("sk-").unwrap_or("");
    let body = body.trim_end_matches('=');
    token.len() - body.len() <= 5
        && !body.is_empty()
        && body.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._~+/-".contains(&byte))
        && token.starts_with("sk-")
}

/// A Token Plan credential: the key, optional quota cookie, optional region.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenPlanCredential {
    pub token: String,
    pub cookie: Option<String>,
    pub base_url: Option<String>,
}

/// A stored Token Plan key: the bare key, or `{token, cookie?, baseUrl?}`.
pub fn parse_token_plan(value: &str) -> Option<TokenPlanCredential> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.starts_with('{') {
        return valid_token(trimmed).then(|| TokenPlanCredential { token: trimmed.to_owned(), cookie: None, base_url: None });
    }
    let parsed: Json = serde_json::from_str(trimmed).ok()?;
    let token = parsed.get("token")?.as_str()?.trim();
    if !valid_token(token) {
        return None;
    }
    let optional = |field: &str| -> Option<Option<String>> {
        match parsed.get(field) {
            None => Some(None),
            Some(Json::String(text)) => Some(Some(text.trim().to_owned()).filter(|text| !text.is_empty())),
            Some(_) => None,
        }
    };
    Some(TokenPlanCredential { token: token.to_owned(), cookie: optional("cookie")?, base_url: optional("baseUrl")? })
}

/// The stored form of a Token Plan key: the bare key unless there is
/// a cookie or region to keep.
pub fn serialize_token_plan(token: &str, cookie: &str, base_url: Option<&str>) -> String {
    let cookie = cookie.trim();
    let base_url = base_url.map(str::trim).filter(|url| !url.is_empty());
    if cookie.is_empty() && base_url.is_none() {
        return token.to_owned();
    }
    let mut payload = serde_json::Map::new();
    payload.insert("token".into(), Json::String(token.to_owned()));
    if !cookie.is_empty() {
        payload.insert("cookie".into(), Json::String(cookie.to_owned()));
    }
    if let Some(base_url) = base_url {
        payload.insert("baseUrl".into(), Json::String(base_url.to_owned()));
    }
    Json::Object(payload).to_string()
}

/// The Token Plan key and region for a request (`PREPARE` hook).
pub(crate) fn prepare_token_plan(_api: &str, base_url: &str, token: &str, _env: Env<'_>) -> anyhow::Result<Option<Prepared>> {
    let Some(credential) = parse_token_plan(token) else { bail!("Invalid QwenCloud Token Plan credential") };
    Ok(Some(Prepared {
        base_url: credential.base_url.unwrap_or_else(|| base_url.to_owned()),
        token: credential.token,
        headers: Vec::new(),
        no_auth: false,
    }))
}

/// A Coding Plan login's structured key (`{"token", "enterpriseUrl"}`) picks
/// its region; a plain key keeps the catalog URL (`PREPARE` hook).
pub(crate) fn prepare_coding_plan(_api: &str, base_url: &str, token: &str, _env: Env<'_>) -> anyhow::Result<Option<Prepared>> {
    let parsed = token.trim().starts_with('{').then(|| serde_json::from_str::<Json>(token).ok()).flatten();
    let Some(parsed) = parsed else { return Ok(None) };
    let field = |name: &str| parsed.get(name).and_then(Json::as_str).map(str::to_owned);
    Ok(Some(Prepared {
        base_url: field("enterpriseUrl").unwrap_or_else(|| base_url.to_owned()),
        token: field("token").unwrap_or_else(|| token.to_owned()),
        headers: Vec::new(),
        no_auth: false,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::{super::support::test_support::ScriptUi, *};

    /// Records each validation; `sk-bad` fails.
    struct Recorder {
        log: Mutex<Vec<String>>,
    }

    impl Recorder {
        fn new() -> Self {
            Self { log: Mutex::default() }
        }

        fn chat(&self, _: &str, key: &str, base: &str, model: &str) -> anyhow::Result<()> {
            self.log.lock().unwrap().push(format!("chat {key} {base} {model}"));
            Ok(())
        }

        fn models(&self, _: &str, key: &str, url: &str) -> anyhow::Result<()> {
            self.log.lock().unwrap().push(format!("models {key} {url}"));
            if key == "sk-bad" { bail!("API key validation failed (401)") } else { Ok(()) }
        }

        fn line(&self, index: usize) -> String {
            self.log.lock().unwrap()[index].clone()
        }
    }

    macro_rules! validator {
        ($recorder:expr) => {
            Validator {
                chat: &|label: &str, key: &str, base: &str, model: &str| $recorder.chat(label, key, base, model),
                models: &|label: &str, key: &str, url: &str| $recorder.models(label, key, url),
            }
        };
    }

    #[test]
    fn coding_plan_regions() {
        let recorder = Recorder::new();
        let ui = ScriptUi::new(&["2", "  sk-cn  "]);
        let LoginOutcome::OAuth(credentials) = coding_plan_with(&ui, &validator!(recorder)).unwrap() else { panic!() };
        assert_eq!(credentials.access, "sk-cn");
        assert_eq!(credentials.extra["enterpriseUrl"], CODING_CHINA_BASE_URL);
        assert_eq!(ui.opened.lock().unwrap()[0], CODING_CHINA_AUTH_URL);
        assert_eq!(recorder.line(0), format!("chat sk-cn {CODING_CHINA_BASE_URL} qwen3.5-plus"));

        let ui = ScriptUi::new(&["3", "https://proxy.example/v1/", "sk-x"]);
        let LoginOutcome::OAuth(credentials) = coding_plan_with(&ui, &validator!(recorder)).unwrap() else { panic!() };
        assert_eq!(credentials.extra["enterpriseUrl"], "https://proxy.example/v1");
        assert_eq!(recorder.line(1), "models sk-x https://proxy.example/v1/models");

        let key = crate::auth::hooks::structured_api_key(&credentials);
        let prepared = prepare_coding_plan("", CODING_BASE_URL, &key, &|_| None).unwrap().unwrap();
        assert_eq!((prepared.base_url.as_str(), prepared.token.as_str()), ("https://proxy.example/v1", "sk-x"));
        assert_eq!(prepare_coding_plan("", CODING_BASE_URL, "sk-plain", &|_| None).unwrap(), None);

        assert!(coding_plan_with(&ScriptUi::new(&["1", "   "]), &validator!(recorder)).is_err());
        assert!(coding_plan_with(&ScriptUi::new(&[]), &validator!(recorder)).is_err());
    }

    #[test]
    fn token_plan_keeps_region_and_cookie() {
        let recorder = Recorder::new();
        let ui = ScriptUi::new(&["1", "sk-sp-intl", ""]);
        assert_eq!(token_plan_with(&ui, &validator!(recorder)).unwrap(), LoginOutcome::ApiKey("sk-sp-intl".into()));
        assert_eq!(recorder.line(0), format!("models sk-sp-intl {TOKEN_PLAN_BASE_URL}/models"));

        let ui = ScriptUi::new(&["2", "sk-sp-cn", "Cookie: a=1; b=2"]);
        let LoginOutcome::ApiKey(key) = token_plan_with(&ui, &validator!(recorder)).unwrap() else { panic!() };
        let parsed = parse_token_plan(&key).unwrap();
        assert_eq!(parsed.cookie.as_deref(), Some("a=1; b=2"));
        assert_eq!(parsed.base_url.as_deref(), Some(TOKEN_PLAN_CN_BASE_URL));
        let prepared = prepare_token_plan("", TOKEN_PLAN_BASE_URL, &key, &|_| None).unwrap().unwrap();
        assert_eq!((prepared.base_url.as_str(), prepared.token.as_str()), (TOKEN_PLAN_CN_BASE_URL, "sk-sp-cn"));

        assert!(token_plan_with(&ScriptUi::new(&["1", "sk-sp-x", "justavalue"]), &validator!(recorder)).is_err());
        assert!(token_plan_with(&ScriptUi::new(&["1", "sk-bad"]), &validator!(recorder)).is_err());
        assert!(prepare_token_plan("", TOKEN_PLAN_BASE_URL, "not-a-key", &|_| None).is_err());
        assert!(parse_token_plan("sk-a==").is_some());
        assert!(parse_token_plan("sk-a b").is_none());
    }
}
