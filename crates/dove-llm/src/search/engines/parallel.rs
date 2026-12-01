//! Parallel's Search API (beta): results with the excerpts of each page
//! that bear on the objective; no answer.

use serde_json::{Value, json};

use super::{Engine, add_source, text_of};
use crate::{search::SearchAnswer, types::AbortSignal};

pub(super) const BASE_URL: &str = "https://api.parallel.ai";
const BETA_HEADER: &str = "search-extract-2025-10-10";
const NUM_RESULTS: usize = 10;
const MAX_CHARS_PER_RESULT: u32 = 10_000;

pub(super) fn search(base: &str, query: &str, key: &str, abort: &AbortSignal) -> Result<SearchAnswer, String> {
    let body = json!({
        "objective": query,
        "search_queries": [query],
        "mode": "fast",
        "excerpts": { "max_chars_per_result": MAX_CHARS_PER_RESULT },
    });
    let headers = vec![("x-api-key".to_owned(), key.to_owned()), ("parallel-beta".to_owned(), BETA_HEADER.to_owned())];
    let reply = Engine::Parallel.post(&format!("{base}/v1beta/search"), headers, &body, abort)?;
    answer_of(&reply)
}

fn answer_of(reply: &Value) -> Result<SearchAnswer, String> {
    if !reply.is_object() {
        return Err("Parallel search returned an invalid response payload.".into());
    }
    let mut answer = SearchAnswer::default();
    for result in reply["results"].as_array().into_iter().flatten() {
        if answer.sources.len() == NUM_RESULTS {
            break;
        }
        let Some(url) = result["url"].as_str().filter(|url| !url.is_empty()) else { continue };
        let title = text_of(result, &["title"]).unwrap_or(url);
        let excerpts: Vec<&str> = result["excerpts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        add_source(&mut answer, url, title, text_of(result, &["publish_date"]), &excerpts);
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
        ResolvedAuth { base_url: Some(base.to_owned()), ..api_key("par-key") }
    }

    #[test]
    fn searches_the_beta_api_with_its_headers_and_keeps_the_excerpts() {
        let reply = json!({
            "search_id": "search_1",
            "results": [
                { "url": "https://github.com/rust-lang/rust/releases", "title": "Releases", "publish_date": "2026-11-05", "excerpts": ["Version 1.99.1 (2026-11-05)", "Compatibility notes", "third"] },
                { "url": "https://blog.rust-lang.org/", "excerpts": [] },
                { "title": "no url" }
            ],
            "warnings": null,
            "usage": [{ "name": "sku_search", "count": 1 }]
        });
        let (base, requests) = serve(vec![(200, "application/json", reply.to_string().into_bytes())]);
        let answer = Engine::Parallel.search("rust latest", &auth(&base), &AbortSignal::default()).unwrap();
        let sent = requests.recv().unwrap();
        assert_eq!(sent.path, "/v1beta/search");
        assert_eq!(sent.header("x-api-key"), Some("par-key"));
        assert_eq!(sent.header("parallel-beta"), Some("search-extract-2025-10-10"));
        assert_eq!(
            sent.body,
            json!({ "objective": "rust latest", "search_queries": ["rust latest"], "mode": "fast", "excerpts": { "max_chars_per_result": 10000 } })
        );
        assert_eq!(answer.text, "");
        assert_eq!(answer.queries, ["rust latest"]);
        assert_eq!(answer.sources.len(), 2);
        assert_eq!(answer.sources[0].quotes, ["Version 1.99.1 (2026-11-05)", "Compatibility notes"]);
        assert_eq!(answer.sources[0].age.as_deref(), Some("2026-11-05"));
        assert_eq!(answer.sources[1].title, "https://blog.rust-lang.org/");
    }

    #[test]
    fn error_statuses_and_bad_payloads_are_reported() {
        let (base, _requests) = serve(vec![
            (422, "application/json", br#"{"type":"error","error":{"ref_id":"x","message":"objective too long"}}"#.to_vec()),
            (401, "application/json", br#"{"error":{"message":"invalid api key"}}"#.to_vec()),
            (200, "application/json", b"[]".to_vec()),
        ]);
        let abort = AbortSignal::default();
        let search = || Engine::Parallel.search("x", &auth(&base), &abort).unwrap_err();
        assert_eq!(search(), "Parallel API error (422): objective too long");
        assert_eq!(search(), "parallel: 401 unauthorized");
        assert_eq!(search(), "Parallel search returned an invalid response payload.");
    }
}
