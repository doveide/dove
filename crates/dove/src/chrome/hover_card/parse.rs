//! Language servers' hover text taken apart for the hover card.
//!
//! Every server writes hover as markdown in its own shape:
//!
//! - clangd: a `### kind \`name\`` heading, one paragraph per line
//!   (`provided by`, `Type:`, `Value =`, `→`, `Parameters:`, the
//!   documentation, `provides` for an include), `---` rulers, and the
//!   declaration in a fenced block led by `// In namespace x` or `// In X`.
//! - rust-analyzer: the module path and the signature as two fenced blocks,
//!   then `___` rulers before the layout (`size = 4, align = 4, no Drop`)
//!   and the documentation.
//! - gopls: the declaration in a fenced block, the documentation, and a
//!   `[\`render.Queue\` on pkg.go.dev](…)` link, sections split by `---`.
//! - pyright: `(class) Queue` / `(method) def …` in a fenced block, a ruler,
//!   the documentation.
//! - typescript-language-server: `(method) Queue.submit(…): void` or
//!   `class Queue` in a fenced block, then the documentation and `*@param*`
//!   tags.
//!
//! [`parse`] turns any of them into a [`HoverInfo`]: kind, qualified name,
//! signature, documentation, type, constant value and, for an include, the
//! header and what it provides. What fits none of the shapes is kept as
//! markdown in [`HoverInfo::fallback`].

use dove_lsp::lsp_types as lsp;

/// A hover as the card shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoverInfo {
    /// The kind chip: "class", "method", "function", "variable", "local",
    /// "field", "macro", "module", …
    pub kind: Option<String>,
    /// The qualified name (`kestrel::render::Queue`, `Queue.submit`); may be
    /// empty when the server gave none.
    pub name: String,
    /// The declaration, for the code well (clangd's scope comment kept).
    pub signature: Option<CodeBlock>,
    /// The documentation, in order.
    pub doc: Vec<DocBlock>,
    /// The type of a variable, field or parameter (`int`).
    pub type_: Option<String>,
    /// A constant value the server worked out (`16 (0x10)`).
    pub value: Option<String>,
    /// clangd's `provided by` header (`"render/queue.hpp"`).
    pub provider: Option<String>,
    /// Set when the hover is over an include, `use` or `import` path.
    pub include: Option<IncludeInfo>,
    /// The symbols an included header provides (clangd's `provides`).
    pub provides: Vec<String>,
    /// How many more the server left out ("and 2 more").
    pub more_provides: usize,
    /// The hover's markdown when it fits no known shape.
    pub fallback: Option<String>,
}

impl HoverInfo {
    /// Nothing to show.
    pub fn is_empty(&self) -> bool {
        self.name.is_empty()
            && self.kind.is_none()
            && self.signature.is_none()
            && self.doc.is_empty()
            && self.value.is_none()
            && self.include.is_none()
            && self.fallback.as_deref().is_none_or(|text| text.trim().is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    /// The fence's language ("cpp"); empty when it had none.
    pub language: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocBlock {
    /// A paragraph of markdown text (inline code and emphasis kept; see
    /// [`inline_spans`]). Lines the server broke hard are joined with `\n`.
    Text(String),
    Code(CodeBlock),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncludeInfo {
    /// The header as the server names it (`queue.hpp`, `render/queue.hpp`).
    pub name: String,
    /// The file on disk, when the server gives it.
    pub path: Option<String>,
}

/// What a name is, for its syntax colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRole {
    Type,
    Function,
    Constant,
    Module,
    Variable,
    Plain,
}

/// The role of a kind chip's label.
pub fn role_of(kind: &str) -> NameRole {
    match kind {
        "class" | "struct" | "union" | "enum" | "type" | "interface" | "trait" | "concept" | "template param"
        | "alias" => NameRole::Type,
        "function" | "method" | "constructor" | "destructor" => NameRole::Function,
        "const" | "constant" | "enumerator" | "macro" | "static" => NameRole::Constant,
        "namespace" | "module" | "package" | "crate" => NameRole::Module,
        "variable" | "local" | "field" | "param" | "property" => NameRole::Variable,
        _ => NameRole::Plain,
    }
}

/// `qualified` split at its last `::` or `.` outside brackets:
/// `("kestrel::render::", "Queue")`.
pub fn split_qualified(qualified: &str) -> (&str, &str) {
    let mut depth = 0i32;
    let mut cut = None;
    let bytes = qualified.as_bytes();
    let mut ix = 0;
    while ix < bytes.len() {
        match bytes[ix] {
            b'(' | b'<' | b'[' => depth += 1,
            b')' | b'>' | b']' => depth -= 1,
            b':' if depth == 0 && bytes.get(ix + 1) == Some(&b':') => {
                cut = Some(ix + 2);
                ix += 1;
            }
            b'.' if depth == 0 => cut = Some(ix + 1),
            _ => {}
        }
        ix += 1;
    }
    match cut {
        Some(at) if at < qualified.len() => qualified.split_at(at),
        _ => ("", qualified),
    }
}

/// `16 (0x10)` as `("16", Some("0x10"))`; an integer without the hex form
/// gets it worked out; anything else is kept whole.
pub fn split_value(value: &str) -> (String, Option<String>) {
    let value = value.trim();
    if let Some(open) = value.rfind(" (")
        && value.ends_with(')')
    {
        let inner = &value[open + 2..value.len() - 1];
        if inner.starts_with("0x") || inner.starts_with("-0x") {
            return (value[..open].to_owned(), Some(inner.to_owned()));
        }
    }
    match value.parse::<i128>() {
        Ok(number) if number < 0 => (value.to_owned(), Some(format!("-0x{:x}", -number))),
        Ok(number) => (value.to_owned(), Some(format!("0x{number:x}"))),
        Err(_) => (value.to_owned(), None),
    }
}

/// A hover's contents as one markdown text: language strings become
/// fenced blocks, so their language survives.
pub fn hover_markdown(hover: &lsp::Hover) -> (String, bool) {
    fn marked(item: &lsp::MarkedString) -> String {
        match item {
            lsp::MarkedString::String(text) => text.clone(),
            lsp::MarkedString::LanguageString(code) => format!("```{}\n{}\n```", code.language, code.value),
        }
    }
    match &hover.contents {
        lsp::HoverContents::Scalar(item) => (marked(item), false),
        lsp::HoverContents::Array(items) => (items.iter().map(marked).collect::<Vec<_>>().join("\n\n"), false),
        lsp::HoverContents::Markup(markup) => (markup.value.clone(), markup.kind == lsp::MarkupKind::PlainText),
    }
}

/// A server's hover, taken apart.
pub fn parse_hover(hover: &lsp::Hover) -> HoverInfo {
    let (text, plain) = hover_markdown(hover);
    if plain {
        let text = text.trim();
        return HoverInfo {
            fallback: (!text.is_empty()).then(|| text.to_owned()),
            ..Default::default()
        };
    }
    parse(&text)
}

/// Hover markdown, taken apart.
pub fn parse(markdown: &str) -> HoverInfo {
    let blocks = blocks(markdown);
    let parsed = match blocks.first() {
        Some(Block::Heading(_)) => parse_clangd(&blocks),
        Some(Block::Code(code)) => parse_signature_first(code, &blocks[1..]),
        _ => None,
    };
    match parsed {
        Some(info) if !info.is_empty() => info,
        _ => {
            let text = markdown.trim();
            HoverInfo {
                fallback: (!text.is_empty()).then(|| text.to_owned()),
                ..Default::default()
            }
        }
    }
}

// Markdown blocks.

#[derive(Clone, Debug, PartialEq, Eq)]
enum Block {
    Heading(String),
    Rule,
    Code(CodeBlock),
    /// Consecutive non-blank lines, each with its trailing hard-break
    /// spaces removed; `true` when the line ended with a hard break.
    Para(Vec<(String, bool)>),
}

fn blocks(markdown: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<(String, bool)> = Vec::new();
    let flush = |para: &mut Vec<(String, bool)>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            out.push(Block::Para(std::mem::take(para)));
        }
    };
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some((marker, count, info)) = fence_open(trimmed) {
            flush(&mut para, &mut out);
            let mut code = Vec::new();
            for line in lines.by_ref() {
                let close = line.trim();
                if close.len() >= count && close.chars().all(|c| c == marker) {
                    break;
                }
                code.push(line);
            }
            out.push(Block::Code(CodeBlock {
                language: info.split_whitespace().next().unwrap_or_default().to_owned(),
                text: code.join("\n").trim_end().to_owned(),
            }));
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        if is_rule(trimmed) {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
            continue;
        }
        if let Some(heading) = heading(trimmed) {
            flush(&mut para, &mut out);
            out.push(Block::Heading(heading.to_owned()));
            continue;
        }
        let hard = line.ends_with("  ") || line.ends_with('\\');
        let text = line.trim_end().trim_end_matches('\\').trim_end();
        para.push((text.to_owned(), hard));
    }
    flush(&mut para, &mut out);
    out
}

/// "```cpp" → ('`', 3, "cpp").
fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    let marker = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let count = line.chars().take_while(|c| *c == marker).count();
    if count < 3 {
        return None;
    }
    let info = line[count..].trim();
    // A backtick fence's info string has no backticks.
    (marker == '~' || !info.contains('`')).then_some((marker, count, info))
}

fn is_rule(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-') || compact.chars().all(|c| c == '*') || compact.chars().all(|c| c == '_'))
}

fn heading(line: &str) -> Option<&str> {
    let level = line.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &line[level..];
    (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim())
}

/// A paragraph's lines as one text: soft breaks become spaces, hard breaks
/// and list items keep their line.
fn join_lines(lines: &[(String, bool)]) -> String {
    let mut out = String::new();
    for (ix, (line, _)) in lines.iter().enumerate() {
        if ix > 0 {
            let hard = lines[ix - 1].1;
            let item = is_list_item(line.trim_start());
            out.push(if hard || item { '\n' } else { ' ' });
        }
        out.push_str(line.trim_start());
    }
    out
}

fn is_list_item(line: &str) -> bool {
    line.starts_with("- ")
        || line.starts_with("* ")
        || line.starts_with("+ ")
        || line.split_once(". ").is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// A single line that names a file (`C:\…\queue.hpp`, `/usr/include/span`).
fn looks_like_path(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && !text.contains('\n') && (text.contains('/') || text.contains('\\')) && !text.starts_with("//")
}

/// The text inside the first and last backtick of `text` (`` `Queue` ``).
fn backticked(text: &str) -> Option<&str> {
    let start = text.find('`')?;
    let end = text.rfind('`')?;
    (end > start).then(|| text[start + 1..end].trim_matches('`').trim())
}

/// Every backticked span of `text`, in order.
fn code_spans(text: &str) -> Vec<String> {
    inline_spans(text)
        .into_iter()
        .filter(|span| span.code)
        .map(|span| span.text)
        .collect()
}

fn push_doc(doc: &mut Vec<DocBlock>, text: String) {
    let text = text.trim().to_owned();
    if !text.is_empty() {
        doc.push(DocBlock::Text(text));
    }
}

// clangd.

fn parse_clangd(blocks: &[Block]) -> Option<HoverInfo> {
    let Some(Block::Heading(head)) = blocks.first() else {
        return None;
    };
    let tick = head.find('`')?;
    let raw_kind = head[..tick].trim();
    let name = backticked(head)?.to_owned();
    let mut info = HoverInfo::default();
    // The declaration: the last fenced block.
    let definition = blocks.iter().rposition(|block| matches!(block, Block::Code(_)));
    let mut in_params = false;
    for (ix, block) in blocks.iter().enumerate().skip(1) {
        match block {
            Block::Rule => in_params = false,
            Block::Heading(text) => push_doc(&mut info.doc, text.clone()),
            Block::Code(code) if Some(ix) == definition => info.signature = Some(code.clone()),
            Block::Code(code) => info.doc.push(DocBlock::Code(code.clone())),
            Block::Para(lines) => {
                let mut doc_lines: Vec<(String, bool)> = Vec::new();
                for (line, hard) in lines {
                    let text = line.trim();
                    if in_params && text.starts_with("- ") {
                        continue;
                    }
                    in_params = false;
                    if let Some(rest) = text.strip_prefix("provided by") {
                        info.provider = backticked(rest).map(str::to_owned);
                    } else if text.starts_with("→") {
                        // The return type: the signature shows it.
                    } else if text.starts_with("Parameters:") {
                        in_params = true;
                    } else if let Some(rest) = text.strip_prefix("Type:") {
                        info.type_ = backticked(rest)
                            .map(|ty| ty.split("` (aka `").next().unwrap_or(ty).to_owned())
                            .or_else(|| Some(rest.trim().to_owned()));
                    } else if let Some(rest) = text.strip_prefix("Value =") {
                        info.value = backticked(rest).map(str::to_owned).or_else(|| Some(rest.trim().to_owned()));
                    } else if text.starts_with("Offset:") || text.starts_with("Size:") || text.starts_with("Passed ") {
                        // Layout and how an argument is passed: left out.
                    } else if let Some(rest) = text.strip_prefix("provides ") {
                        info.provides = code_spans(rest);
                        if let Some((_, more)) = rest.rsplit_once(" and ")
                            && let Some(count) = more.trim().strip_suffix(" more")
                        {
                            info.more_provides = count.trim().parse().unwrap_or(0);
                        }
                    } else {
                        doc_lines.push((line.clone(), *hard));
                    }
                }
                if !doc_lines.is_empty() {
                    push_doc(&mut info.doc, join_lines(&doc_lines));
                }
            }
        }
    }

    // `// In namespace kestrel::render` or `// In Queue` leads the declaration.
    let mut scope: Option<(bool, String)> = None;
    if let Some(signature) = &mut info.signature {
        let mut lines: Vec<String> = signature.text.lines().map(str::to_owned).collect();
        if let Some(first) = lines.first() {
            if let Some(rest) = first.trim().strip_prefix("// In namespace ") {
                scope = Some((true, rest.trim().to_owned()));
            } else if let Some(rest) = first.trim().strip_prefix("// In ") {
                scope = Some((false, rest.trim().to_owned()));
            }
        }
        // The access specifier clangd puts before a member's declaration.
        let at = usize::from(scope.is_some());
        if let Some(line) = lines.get_mut(at) {
            for access in ["public: ", "protected: ", "private: "] {
                if let Some(rest) = line.strip_prefix(access) {
                    *line = rest.to_owned();
                    break;
                }
            }
        }
        signature.text = lines.join("\n");
    }

    let kind = clangd_kind(raw_kind, scope.as_ref());
    // An include: the heading names the header (no kind), a block its file.
    // A kindless heading without one is an expression (`### \`expression\``).
    let include_path = (kind.is_none() && info.signature.as_ref().is_some_and(|code| looks_like_path(&code.text)))
        .then(|| info.signature.take().map(|code| code.text.trim().to_owned()))
        .flatten();
    if let Some(path) = include_path {
        info.include = Some(IncludeInfo {
            name: name.clone(),
            path: Some(path),
        });
        info.name = name;
        return Some(info);
    }
    let qualify = match (&scope, kind.as_deref()) {
        (Some((true, _)), _) => true,
        // `// In end_frame` over a local names its function, not a scope.
        (Some((false, _)), Some("local" | "param")) => false,
        (Some((false, _)), _) => true,
        (None, _) => false,
    };
    info.name = match scope {
        Some((_, scope)) if qualify && !scope.is_empty() && !name.contains("::") => format!("{scope}::{name}"),
        _ => name,
    };
    info.kind = kind;
    Some(info)
}

/// clangd's symbol kind (`index::getSymbolKindString`) as the chip says it.
fn clangd_kind(raw: &str, scope: Option<&(bool, String)>) -> Option<String> {
    let kind = match raw {
        "" => return None,
        "instance-method" | "class-method" | "static-method" | "conversion-func" => "method",
        "instance-variable" | "instance-property" | "class-property" | "static-property" => "field",
        "type-alias" | "using" => "type",
        "enum-constant" | "enumerator" => "enumerator",
        "param" | "parameter" => "param",
        "template-type-param" | "template-template-param" | "non-type-template-param" => "template param",
        "namespace-alias" => "namespace",
        // A variable declared in a function: `// In end_frame`.
        "variable" if scope.is_some_and(|(namespace, _)| !namespace) => "local",
        other => other,
    };
    Some(kind.to_owned())
}

// Servers that lead with the signature.

fn parse_signature_first(first: &CodeBlock, rest: &[Block]) -> Option<HoverInfo> {
    let language = first.language.to_ascii_lowercase();
    match language.as_str() {
        "rust" => Some(parse_rust(first, rest)),
        "go" => Some(parse_go(first, rest)),
        "python" | "py" => Some(parse_python(first, rest)),
        "typescript" | "ts" | "javascript" | "js" | "tsx" | "jsx" | "typescriptreact" | "javascriptreact" => {
            Some(parse_typescript(first, rest))
        }
        _ => {
            let mut info = HoverInfo {
                signature: Some(first.clone()),
                ..Default::default()
            };
            collect_doc(rest, &mut info.doc, |_| false);
            Some(info)
        }
    }
}

/// The documentation in `blocks`; paragraphs `skip` answers true for are
/// left out.
fn collect_doc(blocks: &[Block], doc: &mut Vec<DocBlock>, skip: impl Fn(&str) -> bool) {
    for block in blocks {
        match block {
            Block::Rule => {}
            Block::Heading(text) => push_doc(doc, text.clone()),
            Block::Code(code) => doc.push(DocBlock::Code(code.clone())),
            Block::Para(lines) => {
                let text = join_lines(lines);
                if !skip(&text) {
                    push_doc(doc, text);
                }
            }
        }
    }
}

/// The identifier at the start of `text` (letters, digits, `_`, `$`).
fn ident(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_' || *c == '$'))
        .map_or(text.len(), |(ix, _)| ix);
    &text[..end]
}

/// A dotted path at the start of `text` (`Queue.submit`).
fn dotted(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|(_, c)| !(c.is_alphanumeric() || *c == '_' || *c == '$' || *c == '.' || *c == '#'))
        .map_or(text.len(), |(ix, _)| ix);
    text[..end].trim_end_matches('.')
}

/// The text after `name` and a `:` (`: int = 3` → `int`).
fn annotated_type(after_name: &str) -> Option<String> {
    let rest = after_name.trim_start().strip_prefix(':')?;
    let ty = rest.split(" = ").next().unwrap_or(rest).trim();
    (!ty.is_empty()).then(|| ty.to_owned())
}

/// rust-analyzer's extras between `___` rulers: the memory layout, drop
/// glue and dyn compatibility.
fn rust_layout(text: &str) -> bool {
    let text = text.trim_start();
    [
        "size = ",
        "align = ",
        "offset = ",
        "niches = ",
        "needs Drop",
        "no Drop",
        "Is dyn-compatible",
        "Is not dyn-compatible",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

fn parse_rust(first: &CodeBlock, rest: &[Block]) -> HoverInfo {
    // The container path, then the signature; locals have no container.
    let (container, signature, rest) = match rest.first() {
        Some(Block::Code(second)) if second.language == "rust" && !first.text.contains('\n') => {
            (Some(first.text.trim().to_owned()), second.clone(), &rest[1..])
        }
        _ => (None, first.clone(), rest),
    };
    let mut info = HoverInfo::default();
    collect_doc(rest, &mut info.doc, rust_layout);
    let decl = signature
        .text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("#[") && !line.starts_with("//"))
        .unwrap_or_default()
        .to_owned();
    let mut text = decl.as_str();
    // Visibility and qualifiers.
    loop {
        let before = text;
        if let Some(rest) = text.strip_prefix("pub(") {
            text = rest.split_once(')').map_or(rest, |(_, rest)| rest).trim_start();
        }
        for qualifier in ["pub ", "default ", "async ", "unsafe ", "extern \"C\" ", "extern "] {
            if let Some(rest) = text.strip_prefix(qualifier) {
                text = rest.trim_start();
            }
        }
        if let Some(rest) = text.strip_prefix("const ")
            && (rest.starts_with("fn ") || rest.starts_with("unsafe ") || rest.starts_with("async "))
        {
            text = rest;
        }
        if text == before {
            break;
        }
    }
    let keywords: [(&str, &str); 14] = [
        ("fn ", "function"),
        ("struct ", "struct"),
        ("enum ", "enum"),
        ("union ", "union"),
        ("trait ", "trait"),
        ("type ", "type"),
        ("mod ", "module"),
        ("crate ", "crate"),
        ("const ", "const"),
        ("static mut ", "static"),
        ("static ", "static"),
        ("let mut ", "local"),
        ("let ", "local"),
        ("macro_rules! ", "macro"),
    ];
    let mut kind = None;
    let mut name = String::new();
    for (keyword, label) in keywords {
        if let Some(rest) = text.strip_prefix(keyword) {
            let found = ident(rest.trim_start());
            name = found.to_owned();
            let after = &rest.trim_start()[found.len()..];
            let mut label = label;
            if label == "function" {
                let params = after.split_once('(').map_or("", |(_, params)| params).trim_start();
                let params = params.strip_prefix('&').unwrap_or(params).trim_start();
                let params = params.strip_prefix('\'').map_or(params, |rest| {
                    rest.split_once(' ').map_or(rest, |(_, rest)| rest)
                });
                let params = params.strip_prefix("mut ").unwrap_or(params);
                if params.starts_with("self") {
                    label = "method";
                }
            }
            if matches!(label, "const" | "static" | "local") {
                info.type_ = annotated_type(after);
                if let Some((_, value)) = after.split_once(" = ") {
                    info.value = Some(value.trim().trim_end_matches(';').to_owned());
                }
            }
            kind = Some(label.to_owned());
            break;
        }
    }
    if kind.is_none() {
        let found = ident(text);
        if !found.is_empty() {
            name = found.to_owned();
            let after = &text[found.len()..];
            if after.trim_start().starts_with(':') {
                kind = Some("field".to_owned());
                info.type_ = annotated_type(after);
            } else if container.is_some() {
                kind = Some("variant".to_owned());
            }
        }
    }
    info.name = match container {
        Some(container) if !name.is_empty() && kind.as_deref() != Some("local") => format!("{container}::{name}"),
        _ => name,
    };
    info.kind = kind;
    info.signature = Some(signature);
    info
}

/// gopls' documentation link, `[\`render.Queue\` on pkg.go.dev](…)` (or
/// `in gopls doc viewer`): `render.Queue`.
fn pkg_go_dev(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = text.strip_prefix("[`")?;
    let (symbol, rest) = rest.split_once("` ")?;
    let (caption, url) = rest.split_once("](")?;
    if !(caption.starts_with("on ") || caption.starts_with("in ")) || !url.ends_with(')') || url.contains(' ') {
        return None;
    }
    // `(render.Queue).Submit` → `render.Queue.Submit`.
    Some(symbol.replace(['(', ')', '*'], ""))
}

fn parse_go(first: &CodeBlock, rest: &[Block]) -> HoverInfo {
    let mut info = HoverInfo {
        signature: Some(first.clone()),
        ..Default::default()
    };
    let mut link = None;
    for block in rest {
        if let Block::Para(lines) = block
            && let Some(name) = pkg_go_dev(&join_lines(lines))
        {
            link = Some(name);
        }
    }
    collect_doc(rest, &mut info.doc, |text| pkg_go_dev(text).is_some());
    let decl = first.text.lines().next().unwrap_or_default().trim();
    let (kind, name) = if let Some(rest) = decl.strip_prefix("func (") {
        // A method: `func (q *Queue) Submit(…)`.
        let (receiver, rest) = rest.split_once(')').unwrap_or((rest, ""));
        let receiver_type = receiver.split_whitespace().last().unwrap_or_default().trim_start_matches('*');
        let receiver_type = receiver_type.split('[').next().unwrap_or(receiver_type);
        let method = ident(rest.trim_start());
        ("method", format!("{receiver_type}.{method}"))
    } else if let Some(rest) = decl.strip_prefix("func ") {
        ("function", ident(rest).to_owned())
    } else if let Some(rest) = decl.strip_prefix("type ") {
        let name = ident(rest);
        let after = rest[name.len()..].trim_start();
        let after = after.strip_prefix('[').map_or(after, |generic| {
            generic.split_once(']').map_or(generic, |(_, rest)| rest).trim_start()
        });
        let kind = if after.starts_with("struct") {
            "struct"
        } else if after.starts_with("interface") {
            "interface"
        } else {
            "type"
        };
        (kind, name.to_owned())
    } else if let Some((keyword, label)) =
        [("var ", "variable"), ("const ", "const"), ("field ", "field"), ("package ", "package")]
            .into_iter()
            .find(|(keyword, _)| decl.starts_with(keyword))
    {
        let rest = &decl[keyword.len()..];
        let name = ident(rest);
        let after = rest[name.len()..].trim();
        if label != "package" {
            let ty = after.split(" = ").next().unwrap_or(after).trim();
            if !ty.is_empty() {
                info.type_ = Some(ty.to_owned());
            }
            if let Some((_, value)) = after.split_once(" = ") {
                info.value = Some(value.trim().to_owned());
            }
        }
        (label, name.to_owned())
    } else {
        ("", String::new())
    };
    info.kind = (!kind.is_empty()).then(|| kind.to_owned());
    info.name = link.unwrap_or(name);
    if info.kind.as_deref() == Some("package") {
        info.include = Some(IncludeInfo {
            name: info.name.clone(),
            path: None,
        });
    }
    info
}

/// pyright's and typescript-language-server's `(kind) ` prefix.
fn paren_kind(decl: &str) -> Option<(&str, &str)> {
    let rest = decl.strip_prefix('(')?;
    let (kind, rest) = rest.split_once(") ")?;
    (kind.chars().all(|c| c.is_ascii_lowercase() || c == ' ')).then(|| (kind, rest.trim_start()))
}

fn parse_python(first: &CodeBlock, rest: &[Block]) -> HoverInfo {
    let mut info = HoverInfo::default();
    collect_doc(rest, &mut info.doc, |_| false);
    let mut signature = first.clone();
    let decl = first.text.lines().next().unwrap_or_default().trim().to_owned();
    let (raw_kind, body) = match paren_kind(&decl) {
        Some((kind, body)) => (kind.to_owned(), body.to_owned()),
        None if decl.starts_with("class ") => ("class".to_owned(), decl.clone()),
        None if decl.starts_with("def ") || decl.starts_with("async def ") => ("function".to_owned(), decl.clone()),
        None => (String::new(), decl.clone()),
    };
    // The well shows the declaration; the chip says the kind.
    if paren_kind(&decl).is_some() {
        let mut lines: Vec<&str> = first.text.lines().collect();
        if let Some(line) = lines.first_mut() {
            *line = &body;
        }
        signature.text = lines.join("\n");
    }
    let kind = match raw_kind.as_str() {
        "constant" => "const",
        "parameter" => "param",
        "type alias" | "type" => "type",
        "" => "",
        other => other,
    };
    let mut text = body.as_str();
    for keyword in ["async def ", "def ", "class "] {
        if let Some(rest) = text.strip_prefix(keyword) {
            text = rest;
            break;
        }
    }
    let name = dotted(text).to_owned();
    if matches!(kind, "variable" | "const" | "param" | "property") {
        info.type_ = annotated_type(&text[name.len()..]);
    }
    // `self: Self@Queue` names the class a method is in.
    let class = text
        .split_once("Self@")
        .map(|(_, rest)| ident(rest).to_owned())
        .filter(|class| !class.is_empty() && kind == "method");
    info.name = match class {
        Some(class) if !name.contains('.') => format!("{class}.{name}"),
        _ => name,
    };
    info.kind = (!kind.is_empty()).then(|| kind.to_owned());
    if kind == "module" {
        info.include = Some(IncludeInfo {
            name: info.name.clone(),
            path: None,
        });
    }
    info.signature = Some(signature);
    info
}

fn parse_typescript(first: &CodeBlock, rest: &[Block]) -> HoverInfo {
    let mut info = HoverInfo::default();
    collect_doc(rest, &mut info.doc, |_| false);
    let mut signature = first.clone();
    let decl = first.text.lines().next().unwrap_or_default().trim().to_owned();
    let (paren, body) = match paren_kind(&decl) {
        Some((kind, body)) => (Some(kind.to_owned()), body.to_owned()),
        None => (None, decl.clone()),
    };
    if paren.is_some() {
        let mut lines: Vec<&str> = first.text.lines().collect();
        if let Some(line) = lines.first_mut() {
            *line = &body;
        }
        signature.text = lines.join("\n");
    }
    let keywords: [(&str, &str); 14] = [
        ("class ", "class"),
        ("interface ", "interface"),
        ("function ", "function"),
        ("const ", "const"),
        ("let ", "variable"),
        ("var ", "variable"),
        ("type ", "type"),
        ("enum ", "enum"),
        ("namespace ", "namespace"),
        ("module ", "module"),
        ("import ", "alias"),
        ("constructor ", "constructor"),
        ("abstract class ", "class"),
        ("declare ", ""),
    ];
    let mut text = body.as_str();
    let mut keyword_kind = None;
    for _ in 0..2 {
        if let Some((keyword, label)) = keywords.iter().find(|(keyword, _)| text.starts_with(keyword)) {
            text = &text[keyword.len()..];
            if !label.is_empty() {
                keyword_kind = Some(*label);
                break;
            }
        }
    }
    let kind = match paren.as_deref() {
        Some("local var") => "local",
        Some("local function") => "function",
        Some("parameter") => "param",
        Some("enum member") => "enumerator",
        Some("getter" | "setter") => "property",
        Some("alias") => keyword_kind.unwrap_or("alias"),
        Some(other) => other,
        None => keyword_kind.unwrap_or(""),
    };
    let module_path = (kind == "module").then(|| text.trim().trim_matches('"').to_owned());
    let name = match &module_path {
        Some(path) => path.clone(),
        None => dotted(text).to_owned(),
    };
    if matches!(kind, "const" | "variable" | "local" | "param" | "property") {
        info.type_ = annotated_type(&text[name.len().min(text.len())..]);
    }
    info.name = name;
    info.kind = (!kind.is_empty()).then(|| kind.to_owned());
    if let Some(path) = module_path {
        info.include = Some(IncludeInfo {
            name: path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned(),
            path: Some(path),
        });
    }
    info.signature = Some(signature);
    info
}

// Inline markdown.

/// A run of a paragraph: plain text or inline code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub code: bool,
}

/// A paragraph of markdown as plain runs and inline code: escapes are
/// resolved, emphasis markers dropped and links reduced to their text.
pub fn inline_spans(text: &str) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let push = |spans: &mut Vec<Span>, text: &str, code: bool| {
        if text.is_empty() {
            return;
        }
        match spans.last_mut() {
            Some(last) if last.code == code && !code => last.text.push_str(text),
            _ => spans.push(Span {
                text: text.to_owned(),
                code,
            }),
        }
    };
    let chars: Vec<char> = text.chars().collect();
    let mut plain = String::new();
    let mut ix = 0;
    while ix < chars.len() {
        let c = chars[ix];
        match c {
            '\\' if chars.get(ix + 1).is_some_and(|next| next.is_ascii_punctuation()) => {
                plain.push(chars[ix + 1]);
                ix += 2;
            }
            '`' => {
                let run = chars[ix..].iter().take_while(|c| **c == '`').count();
                // The closing run of the same length.
                let mut end = None;
                let mut at = ix + run;
                while at < chars.len() {
                    if chars[at] == '`' {
                        let close = chars[at..].iter().take_while(|c| **c == '`').count();
                        if close == run {
                            end = Some(at);
                            break;
                        }
                        at += close;
                    } else {
                        at += 1;
                    }
                }
                match end {
                    Some(end) => {
                        push(&mut spans, &std::mem::take(&mut plain), false);
                        let code: String = chars[ix + run..end].iter().collect();
                        let code = if code.starts_with(' ') && code.ends_with(' ') && code.trim() != "" {
                            code[1..code.len() - 1].to_owned()
                        } else {
                            code
                        };
                        push(&mut spans, &code, true);
                        ix = end + run;
                    }
                    None => {
                        plain.extend(&chars[ix..ix + run]);
                        ix += run;
                    }
                }
            }
            '*' => {
                // Emphasis markers.
                ix += chars[ix..].iter().take_while(|c| **c == '*').count();
            }
            '_' if (ix == 0 || !chars[ix - 1].is_alphanumeric())
                != (ix + 1 >= chars.len() || !chars[ix + 1].is_alphanumeric()) =>
            {
                // `_emphasis_` at a word's edge; snake_case keeps its `_`.
                ix += 1;
            }
            '[' => {
                // `[text](url)` → text; a `[text]` intra-doc link → text.
                let close = chars[ix + 1..].iter().position(|c| *c == ']').map(|at| ix + 1 + at);
                match close {
                    Some(close) => {
                        let inner: String = chars[ix + 1..close].iter().collect();
                        let mut next = close + 1;
                        if chars.get(next) == Some(&'(')
                            && let Some(end) = chars[next..].iter().position(|c| *c == ')')
                        {
                            next += end + 1;
                        }
                        push(&mut spans, &std::mem::take(&mut plain), false);
                        for span in inline_spans(&inner) {
                            push(&mut spans, &span.text, span.code);
                        }
                        ix = next;
                    }
                    None => {
                        plain.push(c);
                        ix += 1;
                    }
                }
            }
            _ => {
                plain.push(c);
                ix += 1;
            }
        }
    }
    push(&mut spans, &plain, false);
    spans
}

/// rustc's "nothing by that name" headline said the way the cards say it
/// (13675, 16802: "No function on_save on GutterWatcher"); any other
/// message as it is.
pub fn problem_title(message: &str) -> String {
    let kinds = [("no associated function or constant named `", "function"), ("no function or associated item named `", "function"), ("no method named `", "method"), ("no field `", "field")];
    for (lead, what) in kinds {
        let Some(rest) = message.strip_prefix(lead) else { continue };
        let Some((name, rest)) = rest.split_once('`') else { continue };
        let Some(owner) = rest.split_once(" `").and_then(|(_, owner)| owner.split_once('`')).map(|(owner, _)| owner) else { continue };
        let owner = owner.split('<').next().unwrap_or(owner);
        return format!("No {what} {name} on {owner}");
    }
    message.to_owned()
}

/// What 13675's card says under an unknown function's title: "Self::on_save(cx)
/// calls a function that doesn't exist yet.", the call read from `line`
/// around the name at byte range `name`. `None` for any other problem, or
/// where the name is not called.
pub fn missing_call_detail(message: &str, line: &str, name: std::ops::Range<usize>) -> Option<String> {
    let first = message.lines().next()?.trim();
    let what = if first.starts_with("no associated function or constant named `") || first.starts_with("no function or associated item named `") {
        "function"
    } else if first.starts_with("no method named `") {
        "method"
    } else {
        return None;
    };
    let bytes = line.as_bytes();
    let end = name.end.min(bytes.len());
    let mut start = name.start.min(end);
    // The path or receiver before the name: `Self::`, `watcher.`.
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || matches!(bytes[start - 1], b'_' | b':' | b'.')) {
        start -= 1;
    }
    if bytes.get(end) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let close = bytes[end..].iter().position(|&byte| {
        match byte {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        depth == 0
    })?;
    Some(format!("{} calls a {what} that doesn't exist yet.", &line[start..=end + close]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn rustc_unknown_names_read_short() {
        assert_eq!(
            problem_title("no associated function or constant named `on_save` found for struct `GutterWatcher` in the current scope"),
            "No function on_save on GutterWatcher"
        );
        assert_eq!(problem_title("no method named `len` found for reference `&Foo<u8>` in the current scope"), "No method len on &Foo");
        assert_eq!(problem_title("mismatched types"), "mismatched types");
    }

    #[test]
    fn an_unknown_function_is_said_by_its_call() {
        let message = "no associated function or constant named `on_save` found for struct `GutterWatcher` in the current scope\nassociated function or constant not found in `GutterWatcher`";
        let line = "            return Self::on_save(cx);";
        assert_eq!(
            missing_call_detail(message, line, 25..32).as_deref(),
            Some("Self::on_save(cx) calls a function that doesn't exist yet.")
        );
        let line = "    w.flush(f(a), b);";
        assert_eq!(
            missing_call_detail("no method named `flush` found for struct `W`", line, 6..11).as_deref(),
            Some("w.flush(f(a), b) calls a method that doesn't exist yet.")
        );
        // Not called, or another problem: the server's own words stay.
        assert_eq!(missing_call_detail(message, "    let f = Self::on_save;", 18..25), None);
        assert_eq!(missing_call_detail("mismatched types", line, 6..11), None);
    }

    fn markup(value: &str) -> lsp::Hover {
        lsp::Hover {
            contents: lsp::HoverContents::Markup(lsp::MarkupContent {
                kind: lsp::MarkupKind::Markdown,
                value: value.to_owned(),
            }),
            range: None,
        }
    }

    fn text_doc(info: &HoverInfo) -> Vec<String> {
        info.doc
            .iter()
            .map(|block| match block {
                DocBlock::Text(text) => text.clone(),
                DocBlock::Code(code) => format!("[{}] {}", code.language, code.text),
            })
            .collect()
    }

    // clangd 22.1.8 on kestrel-dbg (captured over LSP): one paragraph per
    // block, `---` rulers, the declaration last.

    #[test]
    fn clangd_class_with_provider() {
        let info = parse_hover(&markup(
            "### class `Queue`\n\nprovided by `\"render/queue.h\"`\n\n---\nBatches draw commands and submits them once per frame.\n\n---\n```cpp\n// In namespace render\nclass Queue {}\n```",
        ));
        assert_eq!(info.kind.as_deref(), Some("class"));
        assert_eq!(info.name, "render::Queue");
        assert_eq!(split_qualified(&info.name), ("render::", "Queue"));
        assert_eq!(info.kind.as_deref().map(role_of), Some(NameRole::Type));
        assert_eq!(info.provider.as_deref(), Some("\"render/queue.h\""));
        assert_eq!(text_doc(&info), ["Batches draw commands and submits them once per frame."]);
        let signature = info.signature.unwrap();
        assert_eq!(signature.language, "cpp");
        assert_eq!(signature.text, "// In namespace render\nclass Queue {}");
        assert!(info.fallback.is_none() && info.include.is_none());
    }

    #[test]
    fn clangd_method_drops_return_and_parameters() {
        let info = parse(
            "### instance-method `submit`\n\nprovided by `\"render/queue.h\"`\n\n---\n→ `void`\n\nParameters:\n\n- `Cmd cmd`\n\n---\n```cpp\n// In Queue\npublic: void submit(Cmd cmd)\n```",
        );
        assert_eq!(info.kind.as_deref(), Some("method"));
        assert_eq!(info.name, "Queue::submit");
        assert_eq!(info.kind.as_deref().map(role_of), Some(NameRole::Function));
        assert!(info.doc.is_empty(), "{:?}", info.doc);
        assert_eq!(info.signature.unwrap().text, "// In Queue\nvoid submit(Cmd cmd)");
    }

    #[test]
    fn clangd_function_with_system_provider() {
        let info = parse(
            "### function `printf`\n\nprovided by `<cstdio>`\n\n---\n→ `int`\n\nParameters:\n\n- `const char *__restrict _Format`\n\n---\n```cpp\nint printf(const char *__restrict _Format, ...)\n```",
        );
        assert_eq!(info.kind.as_deref(), Some("function"));
        assert_eq!(info.name, "printf");
        assert_eq!(info.provider.as_deref(), Some("<cstdio>"));
        assert!(info.doc.is_empty());
    }

    #[test]
    fn clangd_local_variable_type_and_value() {
        let info = parse(
            "### variable `unused_budget`\n\n---\nType: `int`\n\nValue = `16 (0x10)`\n\nwarning: unused variable\n\n---\n```cpp\n// In Queue::end_frame\nint unused_budget = 16\n```",
        );
        assert_eq!(info.kind.as_deref(), Some("local"));
        assert_eq!(info.name, "unused_budget");
        assert_eq!(info.type_.as_deref(), Some("int"));
        assert_eq!(info.value.as_deref(), Some("16 (0x10)"));
        assert_eq!(split_value(info.value.as_deref().unwrap()), ("16".to_owned(), Some("0x10".to_owned())));
        // The trailing comment is the variable's documentation.
        assert_eq!(text_doc(&info), ["warning: unused variable"]);
        assert_eq!(info.signature.unwrap().text, "// In Queue::end_frame\nint unused_budget = 16");
        let loop_variable = parse("### variable `i`\n\n---\nType: `int`\n\nValue = `0`\n\n---\n```cpp\n// In main\nint i = 0\n```");
        assert_eq!(loop_variable.kind.as_deref(), Some("local"));
        assert_eq!(loop_variable.value.as_deref(), Some("0"));
    }

    #[test]
    fn clangd_field() {
        let info = parse(
            "### field `pending_`\n\nprovided by `\"render/queue.h\"`\n\n---\nType: `std::vector<Cmd>`\n\n---\n```cpp\n// In Queue\nprivate: std::vector<Cmd> pending_\n```",
        );
        assert_eq!(info.kind.as_deref(), Some("field"));
        assert_eq!(info.name, "Queue::pending_");
        assert_eq!(info.type_.as_deref(), Some("std::vector<Cmd>"));
        assert_eq!(info.signature.unwrap().text, "// In Queue\nstd::vector<Cmd> pending_");
    }

    #[test]
    fn clangd_include_real() {
        let info = parse(
            "### `queue.h`\n\n---\n```\nC:/Users/dev/code/_scratch/kestrel-dbg/src/render/queue.h\n```\n\n---\nprovides `Queue`",
        );
        let include = info.include.clone().unwrap();
        assert_eq!(include.name, "queue.h");
        assert_eq!(include.path.as_deref(), Some("C:/Users/dev/code/_scratch/kestrel-dbg/src/render/queue.h"));
        assert_eq!(info.provides, ["Queue"]);
        assert_eq!(info.more_provides, 0);
    }

    // Older clangd (≤ 19) ended every paragraph with a hard break and kept
    // consecutive paragraphs on consecutive lines.

    #[test]
    fn clangd_hard_break_paragraphs() {
        let info = parse(
            "### instance-method `flush_locked`  \n\n---\n→ `void`  \nParameters:  \n- `bool force`\n\nSubmits everything pending to the device and clears the batch.  \nCall with the queue's mutex held.  \n\n---\n```cpp\n// In Queue\npublic: void flush_locked(bool force)\n```",
        );
        assert_eq!(info.name, "Queue::flush_locked");
        assert_eq!(
            text_doc(&info),
            ["Submits everything pending to the device and clears the batch.\nCall with the queue's mutex held."]
        );
        let local = parse(
            "### variable `unused_budget`  \n\n---\nType: `int`  \nValue = `16 (0x10)`  \n\n---\n```cpp\n// In end_frame\nint unused_budget = 16\n```",
        );
        assert_eq!(local.value.as_deref(), Some("16 (0x10)"));
        assert!(local.doc.is_empty());
    }

    #[test]
    fn clangd_field_layout_left_out() {
        let info = parse(
            "### field `pending_`  \n\n---\nType: `std::vector<CommandBuffer>` (aka `vector<kestrel::render::CommandBuffer>`)  \nOffset: 8 bytes  \nSize: 24 bytes, alignment 8 bytes  \n\n---\n```cpp\n// In Queue\nprivate: std::vector<CommandBuffer> pending_\n```",
        );
        assert_eq!(info.kind.as_deref(), Some("field"));
        assert_eq!(info.name, "Queue::pending_");
        assert_eq!(info.type_.as_deref(), Some("std::vector<CommandBuffer>"));
        assert!(info.doc.is_empty());
        assert_eq!(info.signature.unwrap().text, "// In Queue\nstd::vector<CommandBuffer> pending_");
    }

    #[test]
    fn clangd_include_with_provides() {
        let info = parse(
            "### `queue.hpp`  \n\n---\n```\nC:\\Users\\dev\\code\\kestrel\\src\\render\\queue.hpp\n```\n\n---\nprovides `Queue`, `CommandBuffer`, `kMaxBatch`, `Queue::submit`, `Queue::flush_locked` and 2 more  ",
        );
        let include = info.include.clone().unwrap();
        assert_eq!(include.name, "queue.hpp");
        assert_eq!(include.path.as_deref(), Some("C:\\Users\\dev\\code\\kestrel\\src\\render\\queue.hpp"));
        assert_eq!(info.provides, ["Queue", "CommandBuffer", "kMaxBatch", "Queue::submit", "Queue::flush_locked"]);
        assert_eq!(info.more_provides, 2);
        assert!(info.signature.is_none() && info.kind.is_none());
    }

    #[test]
    fn clangd_include_without_provides() {
        let info = parse("### `span`  \n\n---\n```\nC:/llvm/include/c++/v1/span\n```");
        assert_eq!(info.include.unwrap().path.as_deref(), Some("C:/llvm/include/c++/v1/span"));
        assert!(info.provides.is_empty());
    }

    #[test]
    fn clangd_macro_keeps_expansion() {
        let info = parse("### macro `KESTREL_ASSERT`  \n\n---\n```cpp\n#define KESTREL_ASSERT(x) assert(x)\n\n// Expands to\nassert(x)\n```");
        assert_eq!(info.kind.as_deref(), Some("macro"));
        assert_eq!(info.kind.as_deref().map(role_of), Some(NameRole::Constant));
        assert!(info.signature.unwrap().text.contains("// Expands to"));
    }

    // rust-analyzer (`crates/ide/src/hover/render.rs` `markup`): the module
    // path and the declaration as two blocks, then each extra (layout, drop
    // glue) and the docs after a `___` ruler.

    #[test]
    fn rust_analyzer_struct() {
        let info = parse(
            "```rust\nkestrel::render\n```\n\n```rust\npub struct Queue {\n    pending: Vec<CommandBuffer>,\n}\n```\n___\nsize = 24 (0x18), align = 0x8, niches = 1, needs Drop\n___\n\nBatches command buffers and submits them once per frame, or as soon as\n[`K_MAX_BATCH`] are pending.",
        );
        assert_eq!(info.kind.as_deref(), Some("struct"));
        assert_eq!(info.name, "kestrel::render::Queue");
        assert_eq!(
            text_doc(&info),
            ["Batches command buffers and submits them once per frame, or as soon as [`K_MAX_BATCH`] are pending."]
        );
        assert!(info.signature.unwrap().text.starts_with("pub struct Queue {"));
    }

    #[test]
    fn rust_analyzer_method_and_local() {
        let method = parse(
            "```rust\nkestrel::render::Queue\n```\n\n```rust\npub fn flush_locked(&mut self)\n```\n___\n\nSubmits everything pending to the device.",
        );
        assert_eq!(method.kind.as_deref(), Some("method"));
        assert_eq!(method.name, "kestrel::render::Queue::flush_locked");
        let function = parse("```rust\nkestrel::render\n```\n\n```rust\npub(crate) async fn submit_all(queues: &[Queue]) -> usize\n```");
        assert_eq!(function.kind.as_deref(), Some("function"));
        assert_eq!(function.name, "kestrel::render::submit_all");
        let local = parse("```rust\nlet unused_budget: i32\n```\n___\nsize = 4, align = 4, no Drop");
        assert_eq!(local.kind.as_deref(), Some("local"));
        assert_eq!(local.name, "unused_budget");
        assert_eq!(local.type_.as_deref(), Some("i32"));
        assert!(local.doc.is_empty());
    }

    #[test]
    fn rust_analyzer_const_value_and_field() {
        let constant = parse("```rust\nkestrel::render\n```\n\n```rust\npub const K_MAX_BATCH: usize = 16 (0x10)\n```");
        assert_eq!(constant.kind.as_deref(), Some("const"));
        assert_eq!(constant.type_.as_deref(), Some("usize"));
        assert_eq!(constant.value.as_deref(), Some("16 (0x10)"));
        let field = parse("```rust\nkestrel::render::Queue\n```\n\n```rust\npending: Vec<CommandBuffer>\n```\n___\nsize = 24 (0x18), align = 8, offset = 0, needs Drop");
        assert_eq!(field.kind.as_deref(), Some("field"));
        assert_eq!(field.name, "kestrel::render::Queue::pending");
        assert_eq!(field.type_.as_deref(), Some("Vec<CommandBuffer>"));
    }

    // gopls (`gopls/internal/golang/hover.go` `formatHover`): sections joined
    // by `---`, the declaration, the docs, the link.

    #[test]
    fn gopls_method_with_link() {
        let info = parse(
            "```go\nfunc (q *Queue) Submit(buffers []CommandBuffer)\n```\n\nSubmit records buffers for the next flush.\n\n\n---\n\n[`(render.Queue).Submit` on pkg.go.dev](https://pkg.go.dev/example.com/kestrel/render#Queue.Submit)",
        );
        assert_eq!(info.kind.as_deref(), Some("method"));
        assert_eq!(info.name, "render.Queue.Submit");
        assert_eq!(split_qualified(&info.name), ("render.Queue.", "Submit"));
        assert_eq!(text_doc(&info), ["Submit records buffers for the next flush."]);
    }

    #[test]
    fn gopls_doc_viewer_link() {
        let info = parse(
            "```go\nfunc NewQueue() *Queue\n```\n\n---\n\nNewQueue returns an empty queue.\n\n---\n\n[`render.NewQueue` in gopls doc viewer](http://127.0.0.1:49152/gopls/abc/pkg/example.com/render#NewQueue)",
        );
        assert_eq!(info.kind.as_deref(), Some("function"));
        assert_eq!(info.name, "render.NewQueue");
        assert_eq!(text_doc(&info), ["NewQueue returns an empty queue."]);
    }

    #[test]
    fn gopls_type_var_and_const() {
        let ty = parse("```go\ntype Queue struct {\n\tpending []CommandBuffer\n}\n```\n\nQueue batches command buffers.");
        assert_eq!(ty.kind.as_deref(), Some("struct"));
        assert_eq!(ty.name, "Queue");
        let var = parse("```go\nvar unusedBudget int\n```");
        assert_eq!(var.kind.as_deref(), Some("variable"));
        assert_eq!(var.type_.as_deref(), Some("int"));
        let constant = parse("```go\nconst kMaxBatch untyped int = 16\n```");
        assert_eq!(constant.kind.as_deref(), Some("const"));
        assert_eq!(constant.value.as_deref(), Some("16"));
        let package = parse("```go\npackage render\n```\n\nPackage render submits command buffers.");
        assert_eq!(package.kind.as_deref(), Some("package"));
        assert_eq!(package.include.unwrap().name, "render");
    }

    // pyright: `(kind) …` in a python block, a ruler, the docs.

    #[test]
    fn pyright_class_method_variable() {
        let class = parse("```python\n(class) Queue\n```\n---\nBatches command buffers and submits them once per frame.");
        assert_eq!(class.kind.as_deref(), Some("class"));
        assert_eq!(class.name, "Queue");
        assert_eq!(class.signature.as_ref().unwrap().text, "Queue");
        assert_eq!(text_doc(&class), ["Batches command buffers and submits them once per frame."]);
        let method = parse("```python\n(method) def flush_locked(self: Self@Queue) -> None\n```\n---\nSubmits everything pending.");
        assert_eq!(method.kind.as_deref(), Some("method"));
        assert_eq!(method.name, "Queue.flush_locked");
        assert_eq!(method.signature.unwrap().text, "def flush_locked(self: Self@Queue) -> None");
        let variable = parse("```python\n(variable) unused_budget: int\n```");
        assert_eq!(variable.kind.as_deref(), Some("variable"));
        assert_eq!(variable.type_.as_deref(), Some("int"));
        let module = parse("```python\n(module) queue\n```\n---\nQueues for the renderer.");
        assert_eq!(module.include.unwrap().name, "queue");
    }

    // typescript-language-server: a typescript block, then the docs and tags.

    #[test]
    fn typescript_method_class_and_module() {
        let method = parse(
            "\n```typescript\n(method) Queue.submit(buffers: readonly CommandBuffer[]): void\n```\nRecords buffers for the next flush.\n\n*@param* `buffers` — the recorded buffers",
        );
        assert_eq!(method.kind.as_deref(), Some("method"));
        assert_eq!(method.name, "Queue.submit");
        assert_eq!(method.signature.as_ref().unwrap().text, "Queue.submit(buffers: readonly CommandBuffer[]): void");
        assert_eq!(text_doc(&method), ["Records buffers for the next flush.", "*@param* `buffers` — the recorded buffers"]);
        let class = parse("\n```typescript\nclass Queue\n```\nBatches command buffers.");
        assert_eq!(class.kind.as_deref(), Some("class"));
        assert_eq!(class.name, "Queue");
        let constant = parse("\n```typescript\nconst kMaxBatch: 16\n```\n");
        assert_eq!(constant.kind.as_deref(), Some("const"));
        assert_eq!(constant.type_.as_deref(), Some("16"));
        let module = parse("\n```typescript\nmodule \"c:/code/kestrel/src/render/queue\"\n```\n");
        let include = module.include.unwrap();
        assert_eq!(include.name, "queue");
        assert_eq!(include.path.as_deref(), Some("c:/code/kestrel/src/render/queue"));
    }

    #[test]
    fn marked_string_array() {
        let hover = lsp::Hover {
            contents: lsp::HoverContents::Array(vec![
                lsp::MarkedString::LanguageString(lsp::LanguageString {
                    language: "typescript".to_owned(),
                    value: "let unusedBudget: number".to_owned(),
                }),
                lsp::MarkedString::String("Budget left over.".to_owned()),
            ]),
            range: None,
        };
        let info = parse_hover(&hover);
        assert_eq!(info.kind.as_deref(), Some("variable"));
        assert_eq!(info.name, "unusedBudget");
        assert_eq!(info.type_.as_deref(), Some("number"));
        assert_eq!(text_doc(&info), ["Budget left over."]);
    }

    #[test]
    fn unknown_shapes_fall_back_to_markdown() {
        let info = parse("Some **text** a server wrote.");
        assert_eq!(info.fallback.as_deref(), Some("Some **text** a server wrote."));
        let plain = parse_hover(&lsp::Hover {
            contents: lsp::HoverContents::Markup(lsp::MarkupContent {
                kind: lsp::MarkupKind::PlainText,
                value: "int x".to_owned(),
            }),
            range: None,
        });
        assert_eq!(plain.fallback.as_deref(), Some("int x"));
        assert!(parse("   ").is_empty());
        let heading = parse("# Title\n\nno backticks");
        assert_eq!(heading.fallback.as_deref(), Some("# Title\n\nno backticks"));
    }

    #[test]
    fn inline_code_escapes_emphasis_and_links() {
        let spans = inline_spans("Call `flush_locked()` with the **queue's** mutex\\_held, see [`Queue`](file:///q.hpp#L14) and snake_case.");
        assert_eq!(
            spans,
            [
                Span { text: "Call ".into(), code: false },
                Span { text: "flush_locked()".into(), code: true },
                Span { text: " with the queue's mutex_held, see ".into(), code: false },
                Span { text: "Queue".into(), code: true },
                Span { text: " and snake_case.".into(), code: false },
            ]
        );
        assert_eq!(inline_spans("``a`b``"), [Span { text: "a`b".into(), code: true }]);
        assert_eq!(inline_spans("unclosed `tick"), [Span { text: "unclosed `tick".into(), code: false }]);
    }

    #[test]
    fn qualified_names_and_values() {
        assert_eq!(split_qualified("std::vector<a::b>::push_back"), ("std::vector<a::b>::", "push_back"));
        assert_eq!(split_qualified("Queue.submit"), ("Queue.", "submit"));
        assert_eq!(split_qualified("plain"), ("", "plain"));
        assert_eq!(split_value("42"), ("42".to_owned(), Some("0x2a".to_owned())));
        assert_eq!(split_value("-16"), ("-16".to_owned(), Some("-0x10".to_owned())));
        assert_eq!(split_value("\"text\""), ("\"text\"".to_owned(), None));
        assert_eq!(split_value("1.5"), ("1.5".to_owned(), None));
    }
}
