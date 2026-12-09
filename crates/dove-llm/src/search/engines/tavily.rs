//! Tavily's search API: ranked results with a synthesized answer.

use serde_json::{Value, json};

use super::{Engine, add_source, text_of};
use crate::{search::SearchAnswer, types::AbortSignal};

pub(super) const BASE_URL: &str = "https://api.tavily.com";
const MAX_RESULTS: usize = 5;

pub(super) fn search(base: &str, query: &str, key: &str, abort: &AbortSignal) -> Result<SearchAnswer, String> {
    // `topic` stays the default `general`: `news` would narrow technical
    // queries to news sites.
    let body = json!({
        "query": query,
        "search_depth": "basic",
        "max_results": MAX_RESULTS,
        "include_answer": "advanced",
        "include_raw_content": false,
    });
    let headers = vec![("Authorization".to_owned(), format!("Bearer {key}"))];
    let reply = Engine::Tavily.post(&format!("{base}/search"), headers, &body, abort)?;
    Ok(answer_of(&reply))
}

fn answer_of(reply: &Value) -> SearchAnswer {
    let mut answer = SearchAnswer { text: text_of(reply, &["answer"]).unwrap_or_default().to_owned(), ..SearchAnswer::default() };
    for result in reply["results"].as_array().into_iter().flatten() {
        if answer.sources.len() == MAX_RESULTS {
            break;
        }
        let Some(url) = text_of(result, &["url"]) else { continue };
        let title = text_of(result, &["title"]).unwrap_or(url);
        let quotes: Vec<&str> = text_of(result, &["content"]).into_iter().collect();
        add_source(&mut answer, url, title, text_of(result, &["published_date"]), &quotes);
    }
    answer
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
        ResolvedAuth { base_url: Some(base.to_owned()), ..api_key("tvly-key") }
    }

    #[test]
    fn searches_with_a_bearer_key_and_reads_the_answer_and_results() {
        let reply = json!({
            "query": "rust latest",
            "answer": " Rust 1.99.1 is the latest stable release. ",
            "results": [
                { "title": "Releases", "url": "https://github.com/rust-lang/rust/releases", "content": "Version 1.99.1 (2026-11-05)", "published_date": "2026-11-05T10:00:00Z" },
                { "url": "https://blog.rust-lang.org/", "content": "Announcing Rust 1.99.1" },
                { "title": "no url" }
            ],
            "request_id": "req-1"
        });
        let (base, requests) = serve(vec![(200, "application/json", reply.to_string().into_bytes())]);
        let answer = Engine::Tavily.search(" rust latest ", &auth(&base), &AbortSignal::default()).unwrap();
        let sent = requests.recv().unwrap();
        assert_eq!(sent.path, "/search");
        assert_eq!(sent.header("authorization"), Some("Bearer tvly-key"));
        assert_eq!(sent.header("content-type"), Some("application/json"));
        assert_eq!(
            sent.body,
            json!({ "query": "rust latest", "search_depth": "basic", "max_results": 5, "include_answer": "advanced", "include_raw_content": false })
        );
        assert_eq!(answer.queries, ["rust latest"]);
        assert_eq!(answer.text, "Rust 1.99.1 is the latest stable release.");
        assert_eq!(answer.sources.len(), 2);
        assert_eq!(answer.sources[0].title, "Releases");
        assert_eq!(answer.sources[0].age.as_deref(), Some("2026-11-05"));
        assert_eq!(answer.sources[0].quotes, ["Version 1.99.1 (2026-11-05)"]);
        assert_eq!(
            (answer.sources[1].title.as_str(), answer.sources[1].url.as_str()),
            ("https://blog.rust-lang.org/", "https://blog.rust-lang.org/")
        );
    }

    #[test]
    fn an_error_status_is_reported_with_the_apis_message() {
        let (base, _requests) = serve(vec![
            (400, "application/json", br#"{"detail":{"error":"Query is missing."}}"#.to_vec()),
            (401, "application/json", br#"{"detail":{"error":"Unauthorized: missing or invalid API key."}}"#.to_vec()),
        ]);
        let abort = AbortSignal::default();
        assert_eq!(Engine::Tavily.search("x", &auth(&base), &abort).unwrap_err(), "Tavily API error (400): Query is missing.");
        assert_eq!(Engine::Tavily.search("x", &auth(&base), &abort).unwrap_err(), "tavily: 401 unauthorized");
    }
}
