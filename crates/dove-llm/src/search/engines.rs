//! Web search APIs the user holds a key for (the catalog's `web-search`
//! providers): one request returns ranked results, with an answer where
//! the API writes one, as a [`SearchAnswer`].

mod exa;
mod kagi;
mod parallel;
mod tavily;

use std::{io::Read, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

use super::SearchAnswer;
use crate::{
    http::{self, Failure},
    types::{AbortSignal, ResolvedAuth},
};

/// The largest reply read (2 MiB).
const REPLY_LIMIT: u64 = 2 * 1024 * 1024;

/// A search API, by its catalog provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Parallel,
    Exa,
    Kagi,
    Tavily,
}

impl Engine {
    /// The order a key is looked for: the default `web` chain puts
    /// Parallel first and Exa after the provider's own search; Kagi and
    /// Tavily, which it never picks unasked, follow in its registry order.
    pub const PREFERRED: [Self; 4] = [Self::Parallel, Self::Exa, Self::Kagi, Self::Tavily];

    /// The catalog provider whose credential the API takes.
    pub fn provider(self) -> &'static str {
        match self {
            Self::Parallel => "parallel",
            Self::Exa => "exa",
            Self::Kagi => "kagi",
            Self::Tavily => "tavily",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Parallel => "Parallel",
            Self::Exa => "Exa",
            Self::Kagi => "Kagi",
            Self::Tavily => "Tavily",
        }
    }

    /// The API host; `auth.base_url` stands in for it.
    fn default_base(self) -> &'static str {
        match self {
            Self::Parallel => parallel::BASE_URL,
            Self::Exa => exa::BASE_URL,
            Self::Kagi => kagi::BASE_URL,
            Self::Tavily => tavily::BASE_URL,
        }
    }

    /// Search for `query` with the key in `auth`. Blocking; the error is the
    /// reason, for the model.
    pub fn search(self, query: &str, auth: &ResolvedAuth, abort: &AbortSignal) -> Result<SearchAnswer, String> {
        let base = auth.base_url.as_deref().map(str::trim).filter(|base| !base.is_empty()).unwrap_or(self.default_base());
        let base = base.trim_end_matches('/');
        let query = query.trim();
        let mut answer = match self {
            Self::Parallel => parallel::search(base, query, &auth.token, abort),
            Self::Exa => exa::search(base, query, &auth.token, abort),
            Self::Kagi => kagi::search(base, query, &auth.token, abort),
            Self::Tavily => tavily::search(base, query, &auth.token, abort),
        }?;
        answer.queries = vec![query.to_owned()];
        Ok(answer)
    }

    /// POST `body` as JSON to `url` and parse the JSON reply.
    fn post(self, url: &str, mut headers: Vec<(String, String)>, body: &Value, abort: &AbortSignal) -> Result<Value, String> {
        headers.push(("Content-Type".into(), "application/json".into()));
        headers.push(("Accept".into(), "application/json".into()));
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        let response = http::post(url, &headers, &bytes, abort).map_err(|failure| match failure {
            Failure::Http { status, body, .. } => self.http_error(status, &body),
            other => other.message(),
        })?;
        let mut raw = String::new();
        response.into_reader().take(REPLY_LIMIT).read_to_string(&mut raw).map_err(|error| format!("network error: {error}"))?;
        serde_json::from_str(&raw).map_err(|error| format!("{} sent an unreadable reply: {error}", self.label()))
    }

    /// A failed request, for the model: running out of credits or a
    /// rejected key in a few words, else the API's own message.
    fn http_error(self, status: u16, body: &str) -> String {
        self.api_error(status, body, error_message(body).as_deref())
    }

    /// The error for a failed reply (`text`, the raw reply, may tell of
    /// spent credits), else `<Label> API error (<status>): <detail>`.
    fn api_error(self, status: u16, text: &str, detail: Option<&str>) -> String {
        static CREDITS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)credits?\s*(?:exhausted|exceeded)|quota|insufficient").expect("valid regex"));
        let id = self.provider();
        if CREDITS.is_match(text) {
            return format!("{id}: credits exhausted");
        }
        match (status, detail) {
            (402, _) => format!("{id}: 402 credits exhausted"),
            (401, _) => format!("{id}: 401 unauthorized"),
            (403, _) => format!("{id}: 403 forbidden"),
            (_, Some(detail)) => format!("{} API error ({status}): {detail}", self.label()),
            (_, None) => format!("{} API error ({status})", self.label()),
        }
    }
}

/// The message of an error body: `message`, `detail` or `error` (a string,
/// or an object or list of them with `message`/`msg`/`detail`/`code`), else
/// the trimmed text; `None` when empty.
fn error_message(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let found = serde_json::from_str::<Value>(trimmed).ok().and_then(|value| message_in(&value));
    Some(found.unwrap_or_else(|| http::error_body_detail(trimmed)))
}

fn message_in(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        Value::Array(items) => items.iter().find_map(message_in),
        Value::Object(fields) => {
            ["message", "msg", "detail", "error", "errors", "code"].iter().find_map(|key| fields.get(*key).and_then(message_in))
        }
        _ => None,
    }
}

/// The first non-empty, trimmed string among `keys` of `item`.
fn text_of<'a>(item: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| item[*key].as_str().map(str::trim).filter(|text| !text.is_empty()))
}

/// A publication date as the API gives it, an ISO timestamp cut to its day.
fn age_of(published: Option<&str>) -> Option<String> {
    let published = published?.trim();
    let bytes = published.as_bytes();
    let iso_day = bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..10].iter().enumerate().all(|(at, byte)| at == 4 || at == 7 || byte.is_ascii_digit());
    match published {
        "" => None,
        _ if iso_day => Some(published[..10].to_owned()),
        _ => Some(published.to_owned()),
    }
}

/// Add a result as the next source (a repeated URL keeps its first number),
/// with its age and passages.
fn add_source(answer: &mut SearchAnswer, url: &str, title: &str, published: Option<&str>, quotes: &[&str]) {
    let number = answer.source(url, title);
    let source = &mut answer.sources[number - 1];
    if source.age.is_none() {
        source.age = age_of(published);
    }
    for quote in quotes {
        answer.quote(number, quote);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_spent_credits_and_rejected_keys_else_quote_the_api() {
        let error = |engine: Engine, status, body: &str| engine.http_error(status, body);
        assert_eq!(error(Engine::Tavily, 432, r#"{"detail":{"error":"Your plan's quota is used up"}}"#), "tavily: credits exhausted");
        assert_eq!(error(Engine::Exa, 402, ""), "exa: 402 credits exhausted");
        assert_eq!(error(Engine::Kagi, 401, r#"{"error":[{"code":401,"msg":"bad token"}]}"#), "kagi: 401 unauthorized");
        assert_eq!(error(Engine::Parallel, 403, "nope"), "parallel: 403 forbidden");
        assert_eq!(
            error(Engine::Tavily, 400, r#"{"detail":{"error":"Query is too long."}}"#),
            "Tavily API error (400): Query is too long."
        );
        assert_eq!(
            error(Engine::Kagi, 400, r#"{"error":[{"code":400,"msg":"limit out of range"}]}"#),
            "Kagi API error (400): limit out of range"
        );
        assert_eq!(
            error(Engine::Parallel, 422, r#"{"error":{"message":"objective required"}}"#),
            "Parallel API error (422): objective required"
        );
        assert_eq!(error(Engine::Exa, 400, "  bad request \n"), "Exa API error (400): bad request");
        assert_eq!(error(Engine::Kagi, 404, ""), "Kagi API error (404)");
    }

    #[test]
    fn ages_keep_the_day_of_a_timestamp_and_other_wording_as_is() {
        assert_eq!(age_of(Some("2026-11-05T08:00:00.000Z")).as_deref(), Some("2026-11-05"));
        assert_eq!(age_of(Some("2h ago")).as_deref(), Some("2h ago"));
        assert_eq!(age_of(Some("  ")), None);
        assert_eq!(age_of(None), None);
    }
}
