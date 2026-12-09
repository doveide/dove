//! HTML as compact Markdown for `web` fetch: the main content (`<main>`,
//! else the largest `<article>`, else `<body>`) with its headings,
//! paragraphs, lists, quotes, tables, code blocks (with their language) and
//! links made absolute; scripts, styles, navigation, form controls and
//! hidden parts are dropped.
//!
//! And, for the readers of error pages and overlays (`service`,
//! `browser`), markup as the lines of text it shows ([`lines`]).

use html5ever::{parse_document, tendril::TendrilSink};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use url::Url;

pub struct Page {
    pub title: Option<String>,
    pub markdown: String,
}

/// Never shown.
const DROPPED: [&str; 17] = [
    "script", "style", "noscript", "template", "svg", "canvas", "iframe", "object", "embed", "nav", "footer", "button", "select", "input",
    "textarea", "dialog", "head",
];
/// ARIA roles of page chrome.
const CHROME_ROLES: [&str; 7] = ["navigation", "banner", "contentinfo", "search", "menu", "menubar", "toolbar"];
/// Class or id names of page chrome and of text meant for screen readers.
const CHROME_NAMES: [&str; 11] =
    ["navbar", "nav", "menu", "breadcrumb", "breadcrumbs", "toc", "skip-link", "sr-only", "visually-hidden", "screen-reader-text", "share"];

pub fn to_markdown(html: &str, url: &Url) -> Page {
    let dom = parse_document(RcDom::default(), Default::default()).one(html);
    let title = find(&dom.document, &|node| tag(node) == Some("title"))
        .map(|node| collapse(&text_content(&node)))
        .filter(|title| !title.is_empty());
    let base = find(&dom.document, &|node| tag(node) == Some("base"))
        .and_then(|node| attr(&node, "href"))
        .and_then(|href| url.join(&href).ok())
        .unwrap_or_else(|| url.clone());
    let (root, loose) = main_content(&dom.document);
    let mut writer = Writer::new(&base, loose);
    writer.children(&root);
    Page { title, markdown: writer.finish() }
}

/// `<main>` (or `role="main"`), else the `<article>` with the most text,
/// else `<body>`; `true` for the body, where headers and asides are chrome.
fn main_content(document: &Handle) -> (Handle, bool) {
    if let Some(main) = find(document, &|node| tag(node) == Some("main") || attr(node, "role").as_deref() == Some("main")) {
        return (main, false);
    }
    let mut articles = Vec::new();
    collect(document, &|node| tag(node) == Some("article"), &mut articles);
    if let Some(article) = articles.into_iter().max_by_key(|article| text_content(article).len()) {
        return (article, false);
    }
    (find(document, &|node| tag(node) == Some("body")).unwrap_or_else(|| document.clone()), true)
}

/// `html` parsed, a fragment as well as a whole page: its document node.
pub(crate) fn parse(html: &str) -> Handle {
    parse_document(RcDom::default(), Default::default()).one(html).document
}

pub(crate) fn tag(node: &Handle) -> Option<&str> {
    match &node.data {
        NodeData::Element { name, .. } => Some(&name.local),
        _ => None,
    }
}

pub(crate) fn attr(node: &Handle, key: &str) -> Option<String> {
    match &node.data {
        NodeData::Element { attrs, .. } => attrs.borrow().iter().find(|a| &*a.name.local == key).map(|a| a.value.to_string()),
        _ => None,
    }
}

pub(crate) fn find(node: &Handle, matches: &dyn Fn(&Handle) -> bool) -> Option<Handle> {
    for child in node.children.borrow().iter() {
        if matches(child) {
            return Some(child.clone());
        }
        if let Some(found) = find(child, matches) {
            return Some(found);
        }
    }
    None
}

fn collect(node: &Handle, matches: &dyn Fn(&Handle) -> bool, found: &mut Vec<Handle>) {
    for child in node.children.borrow().iter() {
        if matches(child) {
            found.push(child.clone());
        }
        collect(child, matches, found);
    }
}

/// Every text below `node`, scripts and styles left out.
fn text_content(node: &Handle) -> String {
    let mut text = String::new();
    fn walk(node: &Handle, text: &mut String) {
        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Text { contents } => text.push_str(&contents.borrow()),
                NodeData::Element { .. } if matches!(tag(child), Some("script" | "style")) => {}
                _ => walk(child, text),
            }
        }
    }
    walk(node, &mut text);
    text
}

/// Elements that start a line of their own in [`lines`].
const BLOCKS: [&str; 37] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "br",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "html",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tr",
    "ul",
];

/// The text below `node` as a reader sees it, line by line: every block (a
/// heading, a paragraph, a table row, a line of a `<pre>`) is a line of
/// its own with its whitespace collapsed. Scripts, styles, templates and
/// drawings are left out, and so are blank lines.
pub(crate) fn lines(node: &Handle) -> Vec<String> {
    text_lines(node, false)
}

/// [`lines`] of markup whose own line breaks show (styled
/// `white-space: pre-wrap`, which the markup alone doesn't say).
pub(crate) fn pre_lines(node: &Handle) -> Vec<String> {
    text_lines(node, true)
}

fn text_lines(node: &Handle, pre: bool) -> Vec<String> {
    fn walk(node: &Handle, pre: bool, text: &mut String) {
        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Text { contents } if pre => text.push_str(&contents.borrow()),
                // A line break in the source is a space on the page.
                NodeData::Text { contents } => text.extend(contents.borrow().chars().map(|c| if c.is_whitespace() { ' ' } else { c })),
                NodeData::Element { .. } => {
                    let name = tag(child).unwrap_or_default();
                    if matches!(name, "script" | "style" | "template" | "noscript" | "svg" | "head") {
                        continue;
                    }
                    let block = BLOCKS.contains(&name);
                    if block {
                        text.push('\n');
                    }
                    walk(child, pre || name == "pre", text);
                    if block {
                        text.push('\n');
                    } else if matches!(name, "td" | "th") {
                        // Cells of a row stay apart.
                        text.push(' ');
                    }
                }
                _ => walk(child, pre, text),
            }
        }
    }
    let mut text = String::new();
    walk(node, pre || tag(node) == Some("pre"), &mut text);
    text.lines().map(collapse).filter(|line| !line.is_empty()).collect()
}

/// Whitespace runs as one space, trimmed.
pub(crate) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Writer<'a> {
    out: String,
    base: &'a Url,
    /// The root is `<body>`: headers and asides are page chrome too.
    loose: bool,
    /// What each line starts with: `> ` per quote, spaces under list items.
    prefix: Vec<String>,
    /// Open lists: the next number of an ordered one.
    lists: Vec<Option<usize>>,
    /// Nothing written on the current line yet (its prefix neither).
    line_start: bool,
    /// A list marker was just written: the item's first block stays on its line.
    fresh_item: bool,
    /// Writing one line (a heading, link or table cell): no block markers.
    inline: bool,
}

impl<'a> Writer<'a> {
    fn new(base: &'a Url, loose: bool) -> Self {
        let (prefix, lists) = (Vec::new(), Vec::new());
        Self { out: String::new(), base, loose, prefix, lists, line_start: true, fresh_item: false, inline: false }
    }

    fn finish(self) -> String {
        let mut text = String::with_capacity(self.out.len());
        let mut blank = 0;
        for line in self.out.lines().map(str::trim_end) {
            if line.trim().is_empty() || line.trim() == ">" {
                blank += 1;
                continue;
            }
            if !text.is_empty() {
                text.push_str(if blank > 0 { "\n\n" } else { "\n" });
            }
            blank = 0;
            text.push_str(line);
        }
        text
    }

    fn write(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.line_start {
            for part in &self.prefix {
                self.out.push_str(part);
            }
            self.line_start = false;
        }
        self.fresh_item = false;
        self.out.push_str(text);
    }

    fn newline(&mut self) {
        let kept = self.out.trim_end_matches(' ').len();
        self.out.truncate(kept);
        self.out.push('\n');
        self.line_start = true;
    }

    fn ensure_line(&mut self) {
        if !self.line_start && !self.fresh_item {
            self.newline();
        }
    }

    fn blank(&mut self) {
        if self.fresh_item {
            return;
        }
        self.ensure_line();
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    /// Inline text: whitespace collapsed, none at a line's start.
    fn text(&mut self, raw: &str) {
        let mut collapsed = String::with_capacity(raw.len());
        let mut space = false;
        for c in raw.chars() {
            if c.is_whitespace() {
                space = true;
                continue;
            }
            if space {
                collapsed.push(' ');
                space = false;
            }
            collapsed.push(c);
        }
        if space {
            collapsed.push(' ');
        }
        let after_space = self.line_start || self.out.is_empty() || self.out.ends_with([' ', '\n']);
        let text = if after_space { collapsed.trim_start() } else { collapsed.as_str() };
        if !text.is_empty() {
            self.write(text);
        }
    }

    fn children(&mut self, node: &Handle) {
        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Text { contents } => self.text(&contents.borrow()),
                NodeData::Element { .. } => self.element(child),
                _ => {}
            }
        }
    }

    /// `node`'s content as one line.
    fn inline_of(&self, node: &Handle) -> String {
        let mut inner = Writer { inline: true, ..Writer::new(self.base, self.loose) };
        inner.children(node);
        collapse(&inner.out)
    }

    fn dropped(&self, node: &Handle, name: &str) -> bool {
        if DROPPED.contains(&name) || (self.loose && matches!(name, "header" | "aside")) {
            return true;
        }
        let NodeData::Element { attrs, .. } = &node.data else { return false };
        attrs.borrow().iter().any(|a| {
            let value = a.value.to_ascii_lowercase();
            match &*a.name.local {
                "hidden" => true,
                "aria-hidden" => value == "true",
                "role" => CHROME_ROLES.contains(&value.as_str()) || (self.loose && value == "complementary"),
                "style" => value.replace(' ', "").contains("display:none"),
                "class" | "id" => {
                    value.split_whitespace().any(|name| CHROME_NAMES.contains(&name) || name.contains("sidebar") || name.contains("cookie"))
                }
                _ => false,
            }
        })
    }

    fn element(&mut self, node: &Handle) {
        let Some(name) = tag(node) else { return };
        let name = name.to_ascii_lowercase();
        if self.dropped(node, &name) {
            return;
        }
        match name.as_str() {
            "br" => self.newline(),
            "hr" => {
                self.blank();
                self.write("---");
                self.blank();
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let text = self.inline_of(node);
                if !text.is_empty() && self.inline {
                    self.text(&format!(" {text} "));
                } else if !text.is_empty() {
                    self.blank();
                    let level = usize::from(name.as_bytes()[1] - b'0');
                    self.write(&format!("{} {text}", "#".repeat(level)));
                    self.blank();
                }
            }
            // A list item's first paragraph keeps the list tight.
            "p" if self.fresh_item => {
                self.children(node);
                self.ensure_line();
            }
            "p" => {
                self.blank();
                self.children(node);
                self.blank();
            }
            "pre" => self.code_block(node),
            "code" | "kbd" | "samp" | "tt" => {
                let code = self.inline_of(node);
                if !code.is_empty() {
                    let fence = if code.contains('`') { "``" } else { "`" };
                    self.write(&format!("{fence}{code}{fence}"));
                }
            }
            "a" => self.link(node),
            "strong" | "b" => {
                let text = self.inline_of(node);
                if !text.is_empty() {
                    self.write(&format!("**{text}**"));
                }
            }
            "ul" | "ol" | "menu" => {
                if self.lists.is_empty() {
                    self.blank()
                } else {
                    self.ensure_line()
                }
                let start = attr(node, "start").and_then(|start| start.trim().parse().ok()).unwrap_or(1);
                self.lists.push((name == "ol").then_some(start));
                self.children(node);
                self.lists.pop();
                if self.lists.is_empty() { self.blank() } else { self.ensure_line() }
            }
            "li" => {
                self.ensure_line();
                let marker = match self.lists.last_mut() {
                    Some(Some(next)) => {
                        *next += 1;
                        format!("{}. ", *next - 1)
                    }
                    _ => "- ".to_owned(),
                };
                self.write(&marker);
                self.fresh_item = true;
                self.prefix.push(" ".repeat(marker.len()));
                self.children(node);
                self.prefix.pop();
                self.fresh_item = false;
                self.ensure_line();
            }
            "blockquote" => {
                self.blank();
                self.prefix.push("> ".to_owned());
                self.children(node);
                self.prefix.pop();
                self.blank();
            }
            "table" => self.table(node),
            "dd" => {
                self.ensure_line();
                self.prefix.push("  ".to_owned());
                self.children(node);
                self.prefix.pop();
                self.ensure_line();
            }
            "div" | "section" | "article" | "main" | "header" | "aside" | "figure" | "figcaption" | "details" | "summary" | "address"
            | "dl" | "dt" | "form" | "fieldset" | "legend" | "center" | "tr" | "td" | "th" | "caption" | "tbody" | "thead" | "tfoot" => {
                self.ensure_line();
                self.children(node);
                self.ensure_line();
            }
            _ => self.children(node),
        }
    }

    fn link(&mut self, node: &Handle) {
        let mut text = self.inline_of(node);
        if text.is_empty() {
            text = find(node, &|child| tag(child) == Some("img"))
                .and_then(|image| attr(&image, "alt"))
                .map(|alt| collapse(&alt))
                .unwrap_or_default();
        }
        // Heading permalinks (`¶`, `#`, `🔗`) say nothing.
        if text.is_empty() || (text.chars().count() == 1 && !text.chars().all(char::is_alphanumeric)) {
            return;
        }
        match attr(node, "href").and_then(|href| self.resolve(&href)) {
            Some(target) if target == text => self.write(&target),
            Some(target) => self.write(&format!("[{text}]({target})")),
            None => self.text(&text),
        }
    }

    /// An absolute http(s) or mailto link; `None` for same-page anchors and
    /// scripts.
    fn resolve(&self, href: &str) -> Option<String> {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return None;
        }
        let target = self.base.join(href).ok()?;
        matches!(target.scheme(), "http" | "https" | "mailto").then(|| target.to_string())
    }

    fn code_block(&mut self, node: &Handle) {
        let mut code = String::new();
        self.raw_text(node, &mut code);
        let code = code.trim_start_matches(['\n', '\r']).trim_end();
        if code.is_empty() {
            return;
        }
        let language = language_of(node).unwrap_or_default();
        let fence = if code.contains("```") { "````" } else { "```" };
        self.blank();
        self.write(&format!("{fence}{language}"));
        for line in code.lines() {
            self.newline();
            self.write(line.trim_end_matches('\r'));
        }
        self.newline();
        self.write(fence);
        self.blank();
    }

    fn table(&mut self, node: &Handle) {
        let mut rows = Vec::new();
        collect(node, &|child| tag(child) == Some("tr"), &mut rows);
        let cells: Vec<Vec<String>> = rows
            .iter()
            .map(|row| {
                row.children
                    .borrow()
                    .iter()
                    .filter(|cell| matches!(tag(cell), Some("td" | "th")))
                    .map(|cell| self.inline_of(cell).replace('|', "\\|"))
                    .collect::<Vec<_>>()
            })
            .filter(|row| row.iter().any(|cell| !cell.is_empty()))
            .collect();
        let columns = cells.iter().map(Vec::len).max().unwrap_or(0);
        // A layout table (one column, or whole sections in a cell) reads as blocks.
        if columns <= 1 || cells.iter().flatten().any(|cell| cell.len() > 400) {
            self.ensure_line();
            self.children(node);
            self.ensure_line();
            return;
        }
        self.blank();
        for (at, row) in cells.iter().enumerate() {
            let mut line = String::from("|");
            for column in 0..columns {
                line.push(' ');
                line.push_str(row.get(column).map_or("", String::as_str));
                line.push_str(" |");
            }
            self.write(&line);
            self.newline();
            if at == 0 {
                self.write(&format!("|{}", " --- |".repeat(columns)));
                self.newline();
            }
        }
        self.blank();
    }
}

/// Class names, inside a `<pre>`, of what isn't code: copy buttons,
/// language labels, line numbers.
const CODE_CHROME: [&str; 6] = ["toolbar", "copy", "code-language", "lineno", "line-number", "gutter"];

impl Writer<'_> {
    /// The text of a `<pre>` as it stands, `<br>` as a line break, without
    /// its buttons, labels and line numbers.
    fn raw_text(&self, node: &Handle, out: &mut String) {
        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Text { contents } => out.push_str(&contents.borrow()),
                NodeData::Element { .. } => {
                    let name = tag(child).unwrap_or_default().to_ascii_lowercase();
                    let class = attr(child, "class").unwrap_or_default().to_ascii_lowercase();
                    if name == "br" {
                        out.push('\n');
                    } else if !self.dropped(child, &name) && !CODE_CHROME.iter().any(|chrome| class.contains(chrome)) {
                        self.raw_text(child, out);
                    }
                }
                _ => {}
            }
        }
    }
}

/// `language-rust`, `lang-rust`, `highlight-source-rust` or `data-lang` on
/// the `<pre>` or its `<code>`.
fn language_of(pre: &Handle) -> Option<String> {
    let code = pre.children.borrow().iter().find(|child| tag(child) == Some("code")).cloned();
    [Some(pre.clone()), code].into_iter().flatten().find_map(|node| {
        if let Some(lang) = attr(&node, "data-lang").filter(|lang| !lang.trim().is_empty()) {
            return Some(lang.trim().to_owned());
        }
        attr(&node, "class")?.split_whitespace().find_map(|class| {
            ["language-", "lang-", "highlight-source-"]
                .iter()
                .find_map(|prefix| class.strip_prefix(prefix))
                .filter(|lang| !lang.is_empty())
                .map(str::to_owned)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(html: &str) -> Page {
        to_markdown(html, &Url::parse("https://docs.example.com/guide/intro.html").unwrap())
    }

    #[test]
    fn keeps_the_main_content_as_markdown() {
        let page = convert(
            r##"<!doctype html><html><head><title> Intro &mdash; Guide </title><style>p{}</style></head><body>
            <nav><a href="/">Home</a></nav>
            <div class="sidebar-left">Chapters</div>
            <main>
              <h1>Getting  started</h1>
              <p>Install it with <code>cargo add demo</code>, then read
                 <a href="../api/index.html">the API</a> or <a href="#setup">setup</a>.</p>
              <script>alert(1)</script>
              <h2 id="setup">Setup<a class="headerlink" href="#setup">¶</a></h2>
              <ul><li>First <strong>step</strong><ul><li>nested</li></ul></li><li><p>Second</p></li><li><p>Third</p></li></ul>
              <ol start="3"><li>three</li><li>four</li></ol>
              <pre><code class="language-rust">fn main() {
    println!("hi");
}
</code><div class="code-toolbar"><span class="code-language">rust</span><button class="copy-button">copy</button></div></pre>
              <blockquote><p>Quoted words.</p></blockquote>
              <table><tr><th><h3>Flag</h3></th><th>Meaning</th></tr><tr><td>-v</td><td>verbose | loud</td></tr></table>
              <p hidden>secret</p><span aria-hidden="true">icon</span>
              <footer>Edit this page</footer>
            </main></body></html>"##,
        );
        assert_eq!(page.title.as_deref(), Some("Intro — Guide"));
        assert_eq!(
            page.markdown,
            "# Getting started\n\n\
             Install it with `cargo add demo`, then read [the API](https://docs.example.com/api/index.html) or setup.\n\n\
             ## Setup\n\n\
             - First **step**\n  - nested\n- Second\n- Third\n\n\
             3. three\n4. four\n\n\
             ```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n\
             > Quoted words.\n\n\
             | Flag | Meaning |\n| --- | --- |\n| -v | verbose \\| loud |"
        );
    }

    #[test]
    fn falls_back_to_the_largest_article_then_the_body() {
        let page = convert("<body><article><p>short</p></article><article><p>the longer one</p></article></body>");
        assert_eq!(page.markdown, "the longer one");
        let page = convert(
            "<body><header>Site</header><aside>Ads</aside><div>Body <a href=\"https://x.org/\">https://x.org/</a><br>next</div></body>",
        );
        assert_eq!(page.markdown, "Body https://x.org/\nnext");
        assert_eq!(page.title, None);
    }

    #[test]
    fn layout_tables_read_as_blocks_and_base_href_resolves_links() {
        let long = "word ".repeat(100);
        let page = convert(&format!(
            "<head><base href=\"https://cdn.example.org/v2/\"></head><body><table><tr><td><p>{long}</p><a href=\"page\">Next</a></td><td>x</td></tr></table></body>"
        ));
        assert!(page.markdown.starts_with("word word"), "{}", page.markdown);
        assert!(page.markdown.ends_with("[Next](https://cdn.example.org/v2/page)\nx"), "{}", page.markdown);
    }

    #[test]
    fn markup_reads_as_the_lines_of_text_it_shows() {
        let page = parse(
            "<title>T</title><style>p { color: red }</style><h1>Type  error\n at /</h1><p>one<br>two <b>bold</b>er</p>\
             <table><tr><th>Key:</th><td>value</td></tr></table><pre>fn a() {\n    b &amp; c\n}</pre>\
             <script>var no = 1</script><div><span>in</span><span>line</span></div>",
        );
        assert_eq!(lines(&page), ["Type error at /", "one", "two bolder", "Key: value", "fn a() {", "b & c", "}", "inline"]);
        // A `<pre>` itself, and markup styled to keep its line breaks.
        let pre = find(&page, &|node| tag(node) == Some("pre")).unwrap();
        assert_eq!(lines(&pre), ["fn a() {", "b & c", "}"]);
        let wrapped = parse("<div>Error: boom\n    at a (x.js:1:2)</div>");
        assert_eq!(lines(&wrapped), ["Error: boom at a (x.js:1:2)"]);
        assert_eq!(pre_lines(&wrapped), ["Error: boom", "at a (x.js:1:2)"]);
    }
}
