//! Kagi's V1 Search API (`POST /api/v1/search`, the successor of the
//! sunset V0 endpoint): results in buckets (web, video, news, infobox) and
//! a direct answer for some queries.

use serde_json::{Value, json};

use super::{Engine, add_source, message_in, text_of};
use crate::{search::SearchAnswer, types::AbortSignal};

pub(super) const BASE_URL: &str = "https://kagi.com/api";
const LIMIT: usize = 10;

pub(super) fn search(base: &str, query: &str, key: &str, abort: &AbortSignal) -> Result<SearchAnswer, String> {
    let body = json!({ "query": query, "workflow": "search", "limit": LIMIT });
    let headers = vec![("Authorization".to_owned(), format!("Bearer {key}"))];
    let reply = Engine::Kagi.post(&format!("{base}/v1/search"), headers, &body, abort)?;
    answer_of(&reply)
}

/// A 200 reply may still carry an `error` list: the first entry's `code`
/// stands in for the status.
fn answer_of(reply: &Value) -> Result<SearchAnswer, String> {
    if !reply.is_object() {
        return Err("Kagi API returned an invalid response: expected an object envelope".into());
    }
    let errors = reply.get("error").or_else(|| reply.get("errors")).filter(|errors| !errors.is_null());
    if let Some((errors, message)) = errors.and_then(|errors| Some((errors, message_in(reply)?))) {
        let code = errors[0]["code"].as_u64().and_then(|code| u16::try_from(code).ok()).unwrap_or(200);
        let detail = format!("Kagi API error ({code}): {message}");
        return Err(Engine::Kagi.api_error(code, &detail, Some(&message)));
    }
    let data = &reply["data"];
    if !data.is_null() && !data.is_object() {
        return Err("Kagi API returned an invalid response: expected data to be an object".into());
    }
    let direct = data["direct_answer"].get(0).and_then(|item| text_of(item, &["snippet", "title"]));
    let mut answer = SearchAnswer { text: direct.unwrap_or_default().to_owned(), ..SearchAnswer::default() };
    for (bucket, tag) in [("search", ""), ("video", "[Video] "), ("news", "[News] "), ("infobox", "[Info] ")] {
        for item in data[bucket].as_array().into_iter().flatten() {
            if answer.sources.len() == LIMIT {
                return Ok(answer);
            }
            let Some(url) = text_of(item, &["url", "href", "link"]) else { continue };
            let title = format!("{tag}{}", text_of(item, &["title", "name"]).unwrap_or(url));
            let quotes: Vec<&str> = text_of(item, &["snippet", "description", "summary"]).into_iter().collect();
            add_source(&mut answer, url, &title, text_of(item, &["time"]), &quotes);
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::{
        providers::test_support::{api_key, serve},
        search::engines::Engine,
        types::{AbortSignal, ResolvedAuth},
    };

    fn auth(base: &str) -> ResolvedAuth {
        ResolvedAuth { base_url: Some(base.to_owned()), ..api_key("kagi-key") }
    }

    #[test]
    fn searches_v1_with_a_bearer_key_and_reads_every_bucket() {
        let reply = json!({
            "meta": { "trace": "t-1" },
            "data": {
                "search": [
                    { "url": "https://github.com/rust-lang/rust/releases", "title": "Releases", "snippet": "Version 1.99.1", "time": "2026-11-05T00:00:00Z" },
                    { "title": "no url" }
                ],
                "video": [{ "url": "https://youtu.be/x", "title": "Rust in 100 seconds" }],
                "news": [{ "link": "https://news.example/rust", "name": "Rust ships", "description": "A new release", "time": "2h ago" }],
                "adjacent_question": [{ "title": "What is Rust?" }],
                "direct_answer": [{ "snippet": "Rust 1.99.1" }]
            }
        });
        let (base, requests) = serve(vec![(200, "application/json", reply.to_string().into_bytes())]);
        let answer = Engine::Kagi.search("rust latest", &auth(&base), &AbortSignal::default()).unwrap();
        let sent = requests.recv().unwrap();
        assert_eq!(sent.path, "/v1/search");
        assert_eq!(sent.header("authorization"), Some("Bearer kagi-key"));
        assert_eq!(sent.header("accept"), Some("application/json"));
        assert_eq!(sent.body, json!({ "query": "rust latest", "workflow": "search", "limit": 10 }));
        assert_eq!(answer.text, "Rust 1.99.1");
        let titles: Vec<&str> = answer.sources.iter().map(|source| source.title.as_str()).collect();
        assert_eq!(titles, ["Releases", "[Video] Rust in 100 seconds", "[News] Rust ships"]);
        assert_eq!(answer.sources[0].age.as_deref(), Some("2026-11-05"));
        assert_eq!(answer.sources[0].quotes, ["Version 1.99.1"]);
        assert_eq!(answer.sources[2].url, "https://news.example/rust");
        assert_eq!(answer.sources[2].age.as_deref(), Some("2h ago"));
        assert_eq!(answer.sources[2].quotes, ["A new release"]);
    }

    #[test]
    fn error_statuses_and_in_band_errors_are_reported() {
        let (base, _requests) = serve(vec![
            (401, "application/json", br#"{"meta":{},"error":[{"code":401,"msg":"Unauthorized"}]}"#.to_vec()),
            (400, "application/json", br#"{"meta":{},"error":[{"code":400,"msg":"limit must be at most 100"}]}"#.to_vec()),
            (200, "application/json", br#"{"meta":{},"error":[{"code":402,"msg":"Insufficient credit"}]}"#.to_vec()),
            (200, "application/json", br#"{"meta":{},"data":[]}"#.to_vec()),
        ]);
        let abort = AbortSignal::default();
        let search = || Engine::Kagi.search("x", &auth(&base), &abort).unwrap_err();
        assert_eq!(search(), "kagi: 401 unauthorized");
        assert_eq!(search(), "Kagi API error (400): limit must be at most 100");
        assert_eq!(search(), "kagi: credits exhausted");
        assert_eq!(search(), "Kagi API returned an invalid response: expected data to be an object");
    }
}
