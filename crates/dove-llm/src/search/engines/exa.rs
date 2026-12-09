//! Exa's search API: neural search whose per-result summaries make the
//! answer; the reply states its cost.

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{Engine, add_source, text_of};
use crate::{http, search::SearchAnswer, types::AbortSignal};

pub(super) const BASE_URL: &str = "https://api.exa.ai";
const NUM_RESULTS: usize = 10;
/// Summaries the answer is made of.
const ANSWER_SUMMARIES: usize = 3;
const MAX_SNIPPET_CHARS: usize = 500;
/// Requests start at least this far apart.
const SEARCH_DELAY: Duration = Duration::from_secs(1);

/// When the next request may start.
static NEXT_SLOT: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn search(base: &str, query: &str, key: &str, abort: &AbortSignal) -> Result<SearchAnswer, String> {
    wait_for_slot(abort)?;
    let body = json!({
        "query": query,
        "numResults": NUM_RESULTS,
        "type": "auto",
        "contents": { "summary": { "query": query } },
    });
    let headers = vec![("x-api-key".to_owned(), key.to_owned())];
    let reply = Engine::Exa.post(&format!("{base}/search"), headers, &body, abort)?;
    Ok(answer_of(&reply))
}

/// Pace requests [`SEARCH_DELAY`] apart, process-wide, in arrival order.
fn wait_for_slot(abort: &AbortSignal) -> Result<(), String> {
    let mut next = NEXT_SLOT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(wait) = next.map(|at| at.saturating_duration_since(Instant::now())).filter(|wait| !wait.is_zero())
        && !http::sleep_abortable(wait, abort)
    {
        return Err("aborted".into());
    }
    *next = Some(Instant::now() + SEARCH_DELAY);
    Ok(())
}

fn answer_of(reply: &Value) -> SearchAnswer {
    let results: Vec<&Value> =
        reply["results"].as_array().into_iter().flatten().filter(|result| text_of(result, &["url"]).is_some()).collect();
    let summaries: Vec<String> = results
        .iter()
        .filter_map(|result| {
            let summary = text_of(result, &["summary"])?;
            let title = text_of(result, &["title", "url"]).unwrap_or("Untitled");
            Some(format!("**{title}**: {summary}"))
        })
        .take(ANSWER_SUMMARIES)
        .collect();
    let mut answer = SearchAnswer { text: summaries.join("\n\n"), ..SearchAnswer::default() };
    answer.usage.cost.total = reply["costDollars"]["total"].as_f64().unwrap_or_default();
    for result in results.into_iter().take(NUM_RESULTS) {
        let url = text_of(result, &["url"]).unwrap_or_default();
        let title = text_of(result, &["title"]).unwrap_or(url);
        let highlights = result["highlights"].as_array().map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "));
        let snippet = text_of(result, &["summary", "text"]).map(str::to_owned).or(highlights).filter(|snippet| !snippet.trim().is_empty());
        let snippet = snippet.map(|snippet| snippet.chars().take(MAX_SNIPPET_CHARS).collect::<String>());
        let quotes: Vec<&str> = snippet.as_deref().into_iter().collect();
        add_source(&mut answer, url, title, text_of(result, &["publishedDate"]), &quotes);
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
        ResolvedAuth { base_url: Some(base.to_owned()), ..api_key("exa-key") }
    }

    #[test]
    fn searches_with_an_api_key_header_and_answers_from_the_summaries() {
        let reply = json!({
            "requestId": "r-1",
            "results": [
                { "title": "Releases", "url": "https://github.com/rust-lang/rust/releases", "publishedDate": "2026-11-05T00:00:00.000Z", "summary": "Rust 1.99.1 shipped." },
                { "url": "https://blog.rust-lang.org/", "text": "Announcing Rust 1.99.1" },
                { "title": "Forum", "url": "https://users.rust-lang.org/", "highlights": ["1.99.1 fixes", "a regression"] },
                { "title": "no url", "summary": "ignored" }
            ],
            "costDollars": { "total": 0.005 }
        });
        let (base, requests) = serve(vec![(200, "application/json", reply.to_string().into_bytes())]);
        let answer = Engine::Exa.search("rust latest", &auth(&base), &AbortSignal::default()).unwrap();
        let sent = requests.recv().unwrap();
        assert_eq!(sent.path, "/search");
        assert_eq!(sent.header("x-api-key"), Some("exa-key"));
        assert!(sent.header("authorization").is_none());
        assert_eq!(
            sent.body,
            json!({ "query": "rust latest", "numResults": 10, "type": "auto", "contents": { "summary": { "query": "rust latest" } } })
        );
        assert_eq!(answer.text, "**Releases**: Rust 1.99.1 shipped.");
        assert_eq!(answer.usage.cost.total, 0.005);
        let urls: Vec<&str> = answer.sources.iter().map(|source| source.url.as_str()).collect();
        assert_eq!(urls, ["https://github.com/rust-lang/rust/releases", "https://blog.rust-lang.org/", "https://users.rust-lang.org/"]);
        assert_eq!(answer.sources[0].age.as_deref(), Some("2026-11-05"));
        assert_eq!(answer.sources[1].title, "https://blog.rust-lang.org/");
        assert_eq!(answer.sources[1].quotes, ["Announcing Rust 1.99.1"]);
        assert_eq!(answer.sources[2].quotes, ["1.99.1 fixes a regression"]);
    }

    #[test]
    fn an_error_status_is_reported() {
        let (base, _requests) = serve(vec![
            (400, "application/json", br#"{"requestId":"r","error":"numResults must be at most 100"}"#.to_vec()),
            (402, "application/json", br#"{"error":"payment required"}"#.to_vec()),
        ]);
        let abort = AbortSignal::default();
        assert_eq!(Engine::Exa.search("x", &auth(&base), &abort).unwrap_err(), "Exa API error (400): numResults must be at most 100");
        assert_eq!(Engine::Exa.search("x", &auth(&base), &abort).unwrap_err(), "exa: 402 credits exhausted");
    }
}
