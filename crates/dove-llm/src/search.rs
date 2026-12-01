//! Web search run on a provider's own servers (Anthropic's `web_search`
//! server tool, Gemini's Google Search grounding): one request that searches
//! and answers, returned as cited text and its sources. Providers that offer
//! none say so through [`crate::Provider::supports_web_search`]. Search APIs
//! the user has a key for answer in the same shape ([`engines`]).

pub mod engines;

use crate::types::Usage;

/// What one search found: the model's answer with `[n]` markers after the
/// claims a source backs, and the sources, numbered from 1 in that order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchAnswer {
    /// The queries the provider ran.
    pub queries: Vec<String>,
    pub text: String,
    pub sources: Vec<Source>,
    /// Priced, the provider's per-search fee included where it has one.
    pub usage: Usage,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Source {
    pub title: String,
    pub url: String,
    /// How old the page is, as the provider says it (`"2 days ago"`).
    pub age: Option<String>,
    /// Passages of the page the answer quotes.
    pub quotes: Vec<String>,
}

/// Quotes kept per source, and their length in characters.
const MAX_QUOTES: usize = 2;
const MAX_QUOTE_CHARS: usize = 300;

impl SearchAnswer {
    /// The 1-based number of `url`, added (with `title`) when new.
    pub fn source(&mut self, url: &str, title: &str) -> usize {
        if let Some(at) = self.sources.iter().position(|source| source.url == url) {
            if self.sources[at].title.is_empty() && !title.is_empty() {
                self.sources[at].title = title.to_owned();
            }
            return at + 1;
        }
        self.sources.push(Source { title: title.to_owned(), url: url.to_owned(), ..Source::default() });
        self.sources.len()
    }

    /// Keep `quote` for source `number` (1-based), trimmed and capped.
    pub fn quote(&mut self, number: usize, quote: &str) {
        let Some(source) = number.checked_sub(1).and_then(|at| self.sources.get_mut(at)) else { return };
        let quote = quote.split_whitespace().collect::<Vec<_>>().join(" ");
        if quote.is_empty() || source.quotes.len() >= MAX_QUOTES || source.quotes.contains(&quote) {
            return;
        }
        let mut cut: String = quote.chars().take(MAX_QUOTE_CHARS).collect();
        if cut.len() < quote.len() {
            cut.push('…');
        }
        source.quotes.push(cut);
    }
}

/// `[1][3]` for the numbers, in order, each once.
pub fn markers(numbers: &[usize]) -> String {
    let mut seen = Vec::new();
    for &number in numbers {
        if !seen.contains(&number) {
            seen.push(number);
        }
    }
    seen.iter().map(|number| format!("[{number}]")).collect()
}

/// The instructions of the search request.
pub const SEARCH_SYSTEM: &str = "You search the web for another agent. Search for the query, then answer it from what you found: \
the facts, figures, versions and dates exactly as the sources state them, and where they disagree. Be brief and plain; no preamble \
and no offers of further help. If nothing relevant turns up, say so.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_numbered_once_and_quotes_are_capped() {
        let mut answer = SearchAnswer::default();
        assert_eq!(answer.source("https://a", ""), 1);
        assert_eq!(answer.source("https://b", "B"), 2);
        assert_eq!(answer.source("https://a", "A"), 1);
        assert_eq!(answer.sources[0].title, "A");
        answer.quote(1, "  one\n two ");
        answer.quote(1, "one two");
        answer.quote(1, &"x".repeat(400));
        answer.quote(1, "third");
        answer.quote(9, "nowhere");
        assert_eq!(answer.sources[0].quotes.len(), 2);
        assert_eq!(answer.sources[0].quotes[0], "one two");
        assert_eq!(answer.sources[0].quotes[1].chars().count(), 301);
        assert_eq!(markers(&[2, 1, 2]), "[2][1]");
    }
}
