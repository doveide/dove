//! `web`: `search` the web through a search API the user has a key for
//! (Parallel, Exa, Kagi, Tavily), else the model provider's own server-side
//! search (Anthropic's `web_search` tool, Gemini's Google Search grounding;
//! absent where the provider has none), and `fetch` a URL as readable text.
//!
//! Both only read: a search is one request to that API or to the provider
//! the session already talks to, a fetch is a GET. A fetch of this machine
//! or the local network must say `local: true`, and that always asks the user.

mod fetch;
pub(crate) mod html;

use std::sync::Arc;

use dove_agent_model::{ImageSource, ToolCard, WebCard, WebSource};
use dove_llm::{AbortSignal, Json, SearchAnswer, ToolSpec};
use serde_json::json;

use super::{Tier, Tool, ToolCx, ToolOutput, ToolTier, image::image_output, read::artifact_path, util};

pub const NAME: &str = "web";

/// Characters of a page shown inline; the rest goes to an artifact.
const INLINE_CHARS: usize = 24_000;
/// The longest quote a fetch's card shows.
const QUOTE_CHARS: usize = 180;

/// A web search on a search API or the provider's servers, bound to the
/// model it runs on.
pub trait Searcher: Send + Sync {
    /// Who searches: `provider/id` of the model, or the search API's name.
    fn model(&self) -> String;
    /// Blocking; the error is the reason, for the model.
    fn search(&self, query: &str, abort: &AbortSignal) -> Result<SearchAnswer, String>;
}

pub struct WebTool {
    search: Option<Arc<dyn Searcher>>,
}

impl WebTool {
    /// `search` only when a search API or the session's provider can search.
    pub fn new(search: Option<Arc<dyn Searcher>>) -> Self {
        Self { search }
    }
}

impl Tool for WebTool {
    fn spec(&self) -> ToolSpec {
        let fetch = "`fetch`: GET `url` as text: HTML as Markdown (main content, links, code), JSON pretty-printed, \
                     images shown; a long page is cut with the rest saved as an artifact. http(s) only; local-network \
                     URLs need `local: true`, which asks the user.";
        let (description, ops, mut properties) = match &self.search {
            Some(_) => (
                format!(
                    "Web access. `search`: look `query` up on the web (current facts, releases, docs, errors); answers with \
                     numbered sources. {fetch}"
                ),
                json!(["search", "fetch"]),
                json!({ "query": { "type": "string", "description": "search: what to find out" } }),
            ),
            None => (format!("Web access. {fetch}"), json!(["fetch"]), json!({})),
        };
        properties["op"] = json!({ "type": "string", "enum": ops });
        properties["url"] = json!({ "type": "string", "description": "fetch: the http(s) URL" });
        properties["local"] = json!({ "type": "boolean", "description": "fetch: allow localhost or a private address" });
        ToolSpec {
            name: NAME.into(),
            description,
            parameters: json!({ "type": "object", "properties": properties, "required": ["op"], "additionalProperties": false }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        let local = util::bool_arg(args, "local") == Some(true);
        ToolTier {
            tier: Tier::Read,
            override_reason: local.then(|| "Fetches from this machine or the local network".to_owned()),
        }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let op = util::str_arg(&args, "op").unwrap_or_else(|| if args.get("url").is_some() { "fetch" } else { "search" });
        match op {
            "fetch" => match util::str_arg(&args, "url").map(str::trim).filter(|url| !url.is_empty()) {
                Some(url) => fetch_page(url, util::bool_arg(&args, "local") == Some(true), cx),
                None => util::err("fetch needs `url`."),
            },
            "search" => {
                let Some(search) = &self.search else {
                    return util::err("Web search isn't available with this model's provider; `fetch` a page instead.");
                };
                match util::str_arg(&args, "query").map(str::trim).filter(|query| !query.is_empty()) {
                    Some(query) => run_search(search.as_ref(), query, cx),
                    None => util::err("search needs `query`."),
                }
            }
            other => util::err(format!("Unknown op `{other}`; use search or fetch.")),
        }
    }
}

fn run_search(search: &dyn Searcher, query: &str, cx: &ToolCx) -> ToolOutput {
    let answer = match search.search(query, cx.abort) {
        Ok(answer) => answer,
        Err(error) => return util::err(format!("Web search failed: {error}")),
    };
    let model = search.model();
    let mut output = util::ok(render_answer(&answer, &model));
    output.details.card = Some(search_card(query, &answer, &model));
    output.details.usage = Some(answer.usage);
    output
}

/// A search's card: the answer, its sources, who searched and what it cost.
fn search_card(query: &str, answer: &SearchAnswer, model: &str) -> ToolCard {
    ToolCard::Web(WebCard::Search {
        query: query.to_owned(),
        answer: answer.text.trim().to_owned(),
        sources: answer.sources.iter().map(|source| WebSource { title: source.title.clone(), url: source.url.clone() }).collect(),
        model: model.rsplit('/').next().unwrap_or(model).to_owned(),
        cost: answer.usage.cost.total,
    })
}

/// The first sentence or so of a page's readable text: its first line of
/// prose (not a heading, a list mark, a table or code), cut short.
fn quote_of(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| {
        line.len() > 20 && !line.starts_with(['#', '|', '`', '-', '*', '>', '[', '!', '{', '<']) && line.contains(' ')
    })?;
    let end = line.find(". ").map_or(line.len(), |at| at + 1);
    let (quote, cut) = util::truncate_chars(&line[..end], QUOTE_CHARS);
    Some(if cut { format!("{quote}…") } else { quote.into_owned() })
}

/// The answer, then the sources it cites (all of them when it cites
/// none), numbered as in the answer, with the passages it quotes.
fn render_answer(answer: &SearchAnswer, model: &str) -> String {
    let queries: Vec<String> = answer.queries.iter().map(|query| util::json_quote(query)).collect();
    let mut text = match queries.is_empty() {
        true => format!("Answered by {model} without a search."),
        false => format!("Searched {} with {model}.", queries.join(", ")),
    };
    text.push_str("\n\n");
    text.push_str(if answer.text.is_empty() { "(No answer.)" } else { &answer.text });
    let cited = |number: usize| answer.text.contains(&format!("[{number}]"));
    let any_cited = (1..=answer.sources.len()).any(cited);
    let (mut uncited, mut listed) = (0, false);
    for (at, source) in answer.sources.iter().enumerate() {
        if any_cited && !cited(at + 1) {
            uncited += 1;
            continue;
        }
        if !listed {
            text.push_str("\n\nSources:");
            listed = true;
        }
        let title = if source.title.is_empty() { source.url.as_str() } else { source.title.as_str() };
        text.push_str(&format!("\n[{}] {title} — {}", at + 1, source.url));
        if let Some(age) = &source.age {
            text.push_str(&format!(" ({age})"));
        }
        for quote in &source.quotes {
            text.push_str(&format!("\n    \"{quote}\""));
        }
    }
    if uncited > 0 {
        text.push_str(&format!("\n({uncited} more result{} not cited.)", if uncited == 1 { "" } else { "s" }));
    }
    text
}

fn fetch_page(url: &str, local: bool, cx: &ToolCx) -> ToolOutput {
    let fetched = match fetch::get(url, local, cx.abort) {
        Ok(fetched) => fetched,
        Err(error) => return util::err(error),
    };
    let id = artifact_id(cx.call_id);
    let kind = fetched.content_type.as_str();
    let mut head = format!("{} (HTTP {}", fetched.url, fetched.status);
    if fetched.redirects > 0 {
        head.push_str(&format!(", after {} redirect{}", fetched.redirects, if fetched.redirects == 1 { "" } else { "s" }));
    }
    head.push_str(&format!(", {}, {})", if kind.is_empty() { "no content type" } else { kind }, util::format_bytes(fetched.body.len())));
    let failed = fetched.status >= 400;

    if let Some(extension) = image_extension(kind) {
        let path = cx.artifacts_dir.join(format!("{id}.{extension}"));
        if let Err(error) = std::fs::create_dir_all(cx.artifacts_dir).and_then(|()| std::fs::write(&path, &fetched.body)) {
            return util::err(format!("{head}\nCan't keep the image: {error}"));
        }
        let mut output = image_output(&path, Some(fetched.url.to_string()), ImageSource::File);
        if let Some(dove_llm::Content::Text { text, .. }) = output.content.first_mut() {
            *text = format!("{head}\n{text}");
        }
        output.details.card = Some(ToolCard::Web(WebCard::Fetch {
            url: fetched.url.to_string(),
            status: fetched.status,
            kind: "image".to_owned(),
            size: fetched.body.len() as u64,
            title: None,
            quote: None,
        }));
        return output;
    }

    let body = String::from_utf8_lossy(&fetched.body);
    let looks_html = || {
        let start = body.trim_start().get(..15).unwrap_or_default().to_ascii_lowercase();
        start.starts_with("<!doctype html") || start.starts_with("<html")
    };
    let mut title = None;
    let (text, label) = if kind == "text/html" || kind == "application/xhtml+xml" || (kind.is_empty() && looks_html()) {
        let page = html::to_markdown(&body, &fetched.url);
        title.clone_from(&page.title);
        let text = match page.title {
            Some(title) if !page.markdown.starts_with("# ") => format!("# {title}\n\n{}", page.markdown),
            _ => page.markdown,
        };
        (text, "readable text")
    } else if kind == "application/json" || kind.ends_with("+json") || matches!(body.trim_start().chars().next(), Some('{' | '[')) {
        let text = match serde_json::from_str::<Json>(&body) {
            Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| body.into_owned()),
            Err(_) => body.into_owned(),
        };
        (text, "JSON")
    } else if is_text(kind, &fetched.body) {
        (body.into_owned(), "text")
    } else {
        return util::err(format!("{head}\nBinary content ({kind}) isn't shown."));
    };
    let card = ToolCard::Web(WebCard::Fetch {
        url: fetched.url.to_string(),
        status: fetched.status,
        kind: label.to_owned(),
        size: text.chars().count() as u64,
        title,
        quote: if label == "JSON" { None } else { quote_of(&text) },
    });

    let mut shown = format!("{head}\n\n");
    let total = text.chars().count();
    let mut artifact = None;
    if total > INLINE_CHARS {
        let cut = cut_point(&text, INLINE_CHARS);
        shown.push_str(&text[..cut]);
        let path = artifact_path(cx.artifacts_dir, &id);
        let kept = text[..cut].chars().count();
        match util::write_file(&path, &text) {
            Ok(()) => {
                shown.push_str(&format!(
                    "\n\n[Cut at {kept} of {total} characters. The whole text: artifact://{id} — `read` it in line ranges.]"
                ));
                artifact = Some(path);
            }
            Err(_) => shown.push_str(&format!("\n\n[Cut at {kept} of {total} characters.]")),
        }
    } else {
        shown.push_str(&text);
    }
    if fetched.cut {
        shown.push_str(&format!("\n[The download stopped at {}.]", util::format_bytes(fetch::MAX_BODY)));
    }
    let mut output = if failed { util::err(shown) } else { util::ok(shown) };
    output.details.artifact = artifact;
    output.details.card = Some(card);
    output
}

/// The last line break before `max` characters, else `max` itself.
fn cut_point(text: &str, max: usize) -> usize {
    let end = text.char_indices().nth(max).map_or(text.len(), |(at, _)| at);
    match text[..end].rfind('\n') {
        Some(at) if at > end / 2 => at,
        _ => end,
    }
}

fn image_extension(kind: &str) -> Option<&'static str> {
    match kind {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// Text by its type (`text/*`, XML, JavaScript, YAML...), or untyped bytes
/// that are valid UTF-8 without NULs.
fn is_text(kind: &str, body: &[u8]) -> bool {
    kind.starts_with("text/")
        || kind.ends_with("+xml")
        || matches!(kind, "application/xml" | "application/javascript" | "application/x-yaml" | "application/yaml" | "application/toml")
        || ((kind.is_empty() || kind == "application/octet-stream") && !body.contains(&0) && std::str::from_utf8(body).is_ok())
}

fn artifact_id(call_id: &str) -> String {
    let cleaned: String = call_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("web-{cleaned}")
}

#[cfg(test)]
mod tests;
