//! Xiaomi MiMo: one key login for pay-as-you-go keys and regional Token Plan
//! keys (`tp-…`, `ttp-…`), which it probes Singapore → Amsterdam → China.

use anyhow::bail;

use super::{
    LoginContext,
    support::{Http, VALIDATION_TIMEOUT, ask},
};
use crate::{
    auth::{LoginOutcome, LoginPrompt, LoginUi},
    catalog::spec::{self, Login, Validation},
};

const AUTH_URL: &str = "https://platform.xiaomimimo.com/#/console/api-keys";
const STANDARD_BASE_URL: &str = "https://api.xiaomimimo.com/v1";
/// The regional Token Plan logins whose probes the generic login borrows,
/// in fallback order.
const TOKEN_PLAN_PROVIDERS: [&str; 3] = ["xiaomi-token-plan-sgp", "xiaomi-token-plan-ams", "xiaomi-token-plan-cn"];

/// Token Plan keys go to the regional hosts, not pay-as-you-go.
pub fn is_token_plan_key(key: &str) -> bool {
    key.starts_with("tp-") || key.starts_with("ttp-")
}

/// `(base_url, model)` probes for `key`, from the catalog's regional rules.
fn endpoints(key: &str) -> anyhow::Result<Vec<(String, String)>> {
    if !is_token_plan_key(key) {
        let model = spec::provider("xiaomi").and_then(|provider| provider.default_model.clone()).unwrap_or_default();
        return Ok(vec![(STANDARD_BASE_URL.to_owned(), model)]);
    }
    TOKEN_PLAN_PROVIDERS
        .iter()
        .map(|id| {
            let probe = spec::provider(id).and_then(|provider| {
                provider.auth.iter().find_map(|login| match login {
                    Login::ApiKey(rule) => match &rule.validate {
                        Some(Validation::ChatCompletions { base_url, model, .. }) => Some((base_url.clone(), model.clone())),
                        _ => None,
                    },
                    _ => None,
                })
            });
            probe.ok_or_else(|| anyhow::anyhow!("Missing chat-completions validation policy for {id}"))
        })
        .collect()
}

/// `login "custom" hook="xiaomi"`.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_with(cx.ui, endpoints)
}

pub(crate) fn login_with(
    ui: &dyn LoginUi,
    endpoints: impl Fn(&str) -> anyhow::Result<Vec<(String, String)>>,
) -> anyhow::Result<LoginOutcome> {
    ui.open_url(AUTH_URL);
    ui.progress("Copy your API key from the Xiaomi MiMo console");
    let key = ask(
        ui,
        LoginPrompt::new("Paste your Xiaomi API key (sk-... or Token Plan tp-... / ttp-...)")
            .placeholder("sk-..., tp-..., or ttp-...")
            .secret(),
    )?;
    let key = key.trim();
    if key.is_empty() {
        bail!("An API key is required");
    }
    ui.progress("Validating xiaomi API key...");
    validate(key, &endpoints(key)?)?;
    Ok(LoginOutcome::ApiKey(key.to_owned()))
}

/// Each region in turn: a 401 means "not this region", a network failure
/// or timeout moves on too, and any other answer settles it.
fn validate(key: &str, endpoints: &[(String, String)]) -> anyhow::Result<()> {
    let mut last: Option<anyhow::Error> = None;
    for (base_url, model) in endpoints {
        // A fresh agent (and timeout) per region.
        let http = Http::new(VALIDATION_TIMEOUT);
        let bearer = format!("Bearer {key}");
        let body = serde_json::json!({ "model": model, "max_tokens": 1, "messages": [{"role": "user", "content": "ping"}] });
        let response =
            match http.post_json(&format!("{}/chat/completions", base_url.trim_end_matches('/')), &[("Authorization", &bearer)], &body) {
                Ok(response) => response,
                Err(err) => {
                    last = Some(err);
                    continue;
                }
            };
        if response.ok() {
            return Ok(());
        }
        let details = response.text();
        let error = if details.is_empty() {
            anyhow::anyhow!("Xiaomi MiMo API key validation failed ({})", response.status)
        } else {
            anyhow::anyhow!("Xiaomi MiMo API key validation failed ({}): {details}", response.status)
        };
        if response.status != 401 {
            return Err(error);
        }
        last = Some(error);
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("Xiaomi MiMo API key validation failed")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::support::test_support::*, *};

    #[test]
    fn token_plan_keys_fall_back_across_regions() {
        let (base, seen) = serve(|request| match request.path.as_str() {
            "/sgp/chat/completions" => Reply::json(401, json!({"error": "wrong region"})),
            "/ams/chat/completions" => {
                assert_eq!(request.header("authorization"), Some("Bearer tp-abc"));
                assert_eq!(request.json()["model"], "mimo-flash");
                Reply::json(200, json!({"choices": []}))
            }
            other => panic!("unexpected {other}"),
        });
        let regions = |key: &str| {
            assert!(is_token_plan_key(key));
            Ok(vec![
                (format!("{base}/sgp"), "mimo-flash".to_owned()),
                (format!("{base}/ams"), "mimo-flash".to_owned()),
                (format!("{base}/cn"), "m".to_owned()),
            ])
        };
        let ui = ScriptUi::new(&["tp-abc"]);
        assert_eq!(login_with(&ui, regions).unwrap(), LoginOutcome::ApiKey("tp-abc".into()));
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(ui.opened.lock().unwrap()[0], AUTH_URL);
    }

    #[test]
    fn other_failures_settle_and_the_catalog_has_the_regions() {
        let (base, _) = serve(|_| Reply::json(429, json!({"error": "quota"})));
        let one = |_: &str| Ok(vec![(base.clone(), "m".to_owned()), ("http://127.0.0.1:9/never".to_owned(), "m".to_owned())]);
        let err = login_with(&ScriptUi::new(&["sk-x"]), one).unwrap_err();
        assert!(err.to_string().starts_with("Xiaomi MiMo API key validation failed (429)"), "{err}");

        let regions = endpoints("ttp-1").unwrap();
        assert_eq!(regions.len(), 3);
        assert_eq!(regions[0].0, "https://token-plan-sgp.xiaomimimo.com/v1");
        assert_eq!(endpoints("sk-1").unwrap()[0].0, STANDARD_BASE_URL);
    }
}
