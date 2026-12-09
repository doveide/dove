use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

use dove_llm::{Source, Usage};

use super::*;
use crate::tools::testing::Harness;

/// Answer every request on a loopback port by path: `(path, status,
/// headers, body)`; unknown paths get a 404.
fn serve(routes: Vec<(&'static str, u16, Vec<(&'static str, String)>, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let path = request.split_whitespace().nth(1).unwrap_or_default().to_owned();
            let (status, headers, body) = routes
                .iter()
                .find(|(route, ..)| *route == path)
                .map(|(_, status, headers, body)| (*status, headers.clone(), body.clone()))
                .unwrap_or((404, vec![("content-type", "text/plain".into())], b"no such page".to_vec()));
            let mut head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n", body.len());
            for (name, value) in headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{address}")
}

fn html() -> Vec<(&'static str, String)> {
    vec![("content-type", "text/html; charset=utf-8".into())]
}

struct FakeSearch;

impl Searcher for FakeSearch {
    fn model(&self) -> String {
        "anthropic/claude-haiku-5-5".into()
    }

    fn search(&self, query: &str, _abort: &AbortSignal) -> Result<SearchAnswer, String> {
        Ok(SearchAnswer {
            queries: vec![query.to_owned()],
            text: "Rust 1.99.1 is the latest stable[1].".into(),
            sources: vec![
                Source {
                    title: "Releases".into(),
                    url: "https://github.com/rust-lang/rust/releases".into(),
                    age: Some("1 week ago".into()),
                    quotes: vec!["Version 1.99.1".into()],
                },
                Source { title: "Forum".into(), url: "https://users.rust-lang.org/".into(), ..Source::default() },
            ],
            usage: Usage { input: 9000, output: 120, ..Usage::default() },
        })
    }
}

#[test]
fn search_is_offered_only_with_a_searcher() {
    let without = WebTool::new(None).spec();
    assert_eq!(without.parameters["properties"]["op"]["enum"], json!(["fetch"]));
    assert!(without.parameters["properties"].get("query").is_none());
    assert!(!without.description.contains("`search`"));
    let with = WebTool::new(Some(Arc::new(FakeSearch))).spec();
    assert_eq!(with.parameters["properties"]["op"]["enum"], json!(["search", "fetch"]));
    assert!(with.description.contains("`search`"));

    let tool = WebTool::new(None);
    assert_eq!(tool.tier(&json!({ "op": "fetch", "url": "https://docs.rs/" })), ToolTier { tier: Tier::Read, override_reason: None });
    assert!(tool.tier(&json!({ "op": "fetch", "url": "http://localhost/", "local": true })).override_reason.is_some());

    let harness = Harness::new();
    let refused = harness.run(&tool, json!({ "op": "search", "query": "rust" }));
    assert!(refused.is_error);
    assert!(harness.text(&refused).contains("isn't available"));
}

#[test]
fn search_renders_the_answer_its_sources_and_reports_usage() {
    let harness = Harness::new();
    let output = harness.run(&WebTool::new(Some(Arc::new(FakeSearch))), json!({ "op": "search", "query": "latest rust" }));
    assert!(!output.is_error);
    assert_eq!(
        harness.text(&output),
        "Searched \"latest rust\" with anthropic/claude-haiku-5-5.\n\n\
         Rust 1.99.1 is the latest stable[1].\n\n\
         Sources:\n[1] Releases — https://github.com/rust-lang/rust/releases (1 week ago)\n    \"Version 1.99.1\"\n\
         (1 more result not cited.)"
    );
    assert_eq!(output.details.usage.as_ref().map(|usage| usage.input), Some(9000));
    let Some(ToolCard::Web(WebCard::Search { query, answer, sources, model, .. })) = &output.details.card else { panic!("no card") };
    assert_eq!(
        (query.as_str(), answer.as_str(), model.as_str()),
        ("latest rust", "Rust 1.99.1 is the latest stable[1].", "claude-haiku-5-5")
    );
    let urls: Vec<&str> = sources.iter().map(|source| source.url.as_str()).collect();
    assert_eq!(urls, ["https://github.com/rust-lang/rust/releases", "https://users.rust-lang.org/"]);
}

#[test]
fn fetch_follows_redirects_and_converts_html_json_and_text() {
    let page = br#"<html><head><title>Guide</title></head><body><nav>Menu</nav>
        <main><h2>Install</h2><p>Run <code>demo</code>. See <a href="/api">API</a>.</p></main></body></html>"#;
    let base = serve(vec![
        ("/old", 301, vec![("location", "/docs".into())], Vec::new()),
        ("/docs", 200, html(), page.to_vec()),
        ("/data", 200, vec![("content-type", "application/json".into())], br#"{"a":[1,2]}"#.to_vec()),
        ("/notes.txt", 200, vec![("content-type", "text/plain".into())], b"plain words".to_vec()),
        ("/blob", 200, vec![("content-type", "application/pdf".into())], b"%PDF-1.7\0\0".to_vec()),
    ]);
    let harness = Harness::new();
    let tool = WebTool::new(None);

    let refused = harness.run(&tool, json!({ "op": "fetch", "url": format!("{base}/docs") }));
    assert!(refused.is_error);
    assert!(harness.text(&refused).starts_with("Refused: 127.0.0.1"), "{}", harness.text(&refused));

    let output = harness.run(&tool, json!({ "op": "fetch", "url": format!("{base}/old"), "local": true }));
    assert!(!output.is_error, "{}", harness.text(&output));
    let text = harness.text(&output);
    assert!(text.starts_with(&format!("{base}/docs (HTTP 200, after 1 redirect, text/html, ")), "{text}");
    assert!(text.ends_with(&format!("# Guide\n\n## Install\n\nRun `demo`. See [API]({base}/api).")), "{text}");
    assert!(!text.contains("Menu"));
    let Some(ToolCard::Web(WebCard::Fetch { url, status, kind, size, title, quote })) = &output.details.card else { panic!("no card") };
    assert_eq!((url.as_str(), *status, kind.as_str()), (format!("{base}/docs").as_str(), 200, "readable text"));
    assert_eq!((title.as_deref(), quote.as_deref()), (Some("Guide"), Some("Run `demo`.")));
    assert_eq!(*size, text.split_once("\n\n").unwrap().1.chars().count() as u64);

    let json = harness.run(&tool, json!({ "op": "fetch", "url": format!("{base}/data"), "local": true }));
    assert!(matches!(&json.details.card, Some(ToolCard::Web(WebCard::Fetch { kind, quote: None, .. })) if kind == "JSON"));
    let json_text = harness.text(&json);
    assert!(json_text.ends_with("{\n  \"a\": [\n    1,\n    2\n  ]\n}"), "{json_text}");
    let plain = harness.text(&harness.run(&tool, json!({ "url": format!("{base}/notes.txt"), "local": true })));
    assert!(plain.ends_with("\n\nplain words"), "{plain}");
    let binary = harness.run(&tool, json!({ "op": "fetch", "url": format!("{base}/blob"), "local": true }));
    assert!(binary.is_error && harness.text(&binary).ends_with("Binary content (application/pdf) isn't shown."));

    let missing = harness.run(&tool, json!({ "op": "fetch", "url": format!("{base}/gone"), "local": true }));
    assert!(missing.is_error);
    assert!(harness.text(&missing).contains("(HTTP 404") && harness.text(&missing).ends_with("no such page"));

    let scheme = harness.run(&tool, json!({ "op": "fetch", "url": "file:///C:/Windows/win.ini" }));
    assert_eq!(harness.text(&scheme), "Only http and https URLs are fetched, not `file:`.");
}

#[test]
fn a_long_page_is_cut_with_the_whole_text_saved() {
    let line = "0123456789".repeat(9);
    let long: String = (0..400).map(|n| format!("{n:03} {line}\n")).collect();
    let base = serve(vec![("/long", 200, vec![("content-type", "text/plain".into())], long.clone().into_bytes())]);
    let harness = Harness::new();
    let output = harness.run(&WebTool::new(None), json!({ "op": "fetch", "url": format!("{base}/long"), "local": true }));
    let text = harness.text(&output);
    assert!(text.contains("\n\n[Cut at "), "{text}");
    assert!(text.ends_with(" characters. The whole text: artifact://web-call-test — `read` it in line ranges.]"), "{text}");
    assert!(text.chars().count() < INLINE_CHARS + 400);
    let saved = output.details.artifact.clone().unwrap();
    assert_eq!(std::fs::read_to_string(saved).unwrap(), long);
    // The cut falls on a line break.
    assert!(text.contains("\n[Cut") || text.contains(&format!("{line}\n\n[Cut")));
}

#[test]
fn cut_point_prefers_a_line_break() {
    assert_eq!(cut_point("abc\ndef", 10), 7);
    assert_eq!(cut_point("aaaa\nbbbbbbbb", 10), 10);
    assert_eq!(cut_point("ab\ncdefghijkl", 10), 10);
    assert_eq!(cut_point("aaaaaa\nbbbbbb", 10), 6);
    assert_eq!(cut_point("ééééé", 3), "ééé".len());
}
