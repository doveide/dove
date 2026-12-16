//! A prompt about code: the question, and the code it carries as typed
//! parts.
//!
//! The editor's Ask actions (hover › Ask AI, a problem's Explain, the
//! quick fix's Explain, Ask about the selection) and the chat box's quotes
//! build their message from [`Part`]s: the question as text, the language
//! server's declaration, the lines of a file. The model gets [`text`] of
//! them, the markdown dove always sent.
//!
//! That text is what the chat history keeps, so [`parse`] reads the same
//! parts back from a user message: the declaration and "Lines a-b of
//! `path`:" blocks, and a fence right after a "`path:a-b`:" that names its
//! lines. Any other fenced block is a [`Part::Code`]; the rest stays text.
//! [`sent`] turns them back into the words and the quotes, which the chat
//! shows as chips.

/// What leads the declaration's fence.
const DECLARATION_LABEL: &str = "\nThe language server's declaration:\n\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// The question, as markdown.
    Text(String),
    /// The language server's declaration of the symbol asked about
    /// (clangd's `// In main` scope line kept).
    Declaration {
        language: String,
        code: String,
    },
    Lines(Excerpt),
    /// Any other fenced block.
    Code {
        language: String,
        code: String,
    },
}

/// Lines `first..=last` (1-based) of the file at `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Excerpt {
    /// The path as the question names it (relative to the project).
    pub path: String,
    pub first: usize,
    pub last: usize,
    /// The fence's language ("cpp").
    pub language: String,
    /// The lines, without their line breaks.
    pub code: String,
    /// The line the question points at (`used at path:6`), when it does.
    pub marked: Option<usize>,
    /// Led by its own "Lines a-b of `path`:"; otherwise the text before it
    /// names it ("Explain this code from `path:4-9`:").
    pub labelled: bool,
}

/// A `path:line` the question names in inline code: `src/main.cpp:6`,
/// `src/main.cpp:6:3`, `src/main.cpp:4-9`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileRef {
    pub path: String,
    pub line: usize,
    /// 1-based; 0 when not given.
    pub col: usize,
    /// The range's last line, for `path:4-9`.
    pub last: Option<usize>,
}

/// A piece of a line of text: plain, or inline code (a `FileRef` when it
/// names one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Inline<'a> {
    Plain(&'a str),
    Code(&'a str),
    File(FileRef),
}

/// The fence for `code`: four backticks when it holds three.
fn fence(code: &str) -> &'static str {
    if code.contains("```") { "````" } else { "```" }
}

impl Part {
    /// `lines` of the file at `path` from 0-based row `first_row`, as the
    /// agent gets them ("Lines a-b of `path`:").
    pub(crate) fn lines(path: &str, first_row: usize, lines: Vec<String>, language: &str) -> Part {
        Part::Lines(Excerpt {
            path: path.to_owned(),
            first: first_row + 1,
            last: first_row + lines.len().max(1),
            language: language.to_owned(),
            code: lines.join("\n"),
            marked: None,
            labelled: true,
        })
    }

    fn write(&self, out: &mut String) {
        match self {
            Part::Text(text) => out.push_str(text),
            Part::Declaration { language, code } => {
                let fence = fence(code);
                out.push_str(&format!("{DECLARATION_LABEL}{fence}{language}\n{code}\n{fence}\n"));
            }
            Part::Lines(excerpt) => {
                let Excerpt { path, first, last, language, code, labelled, .. } = excerpt;
                let fence = fence(code);
                if *labelled {
                    out.push_str(&format!("\nLines {first}-{last} of `{path}`:\n\n"));
                }
                out.push_str(&format!("{fence}{language}\n{code}\n{fence}\n"));
            }
            Part::Code { language, code } => {
                let fence = fence(code);
                out.push_str(&format!("{fence}{language}\n{code}\n{fence}\n"));
            }
        }
    }
}

/// The message the model gets for `parts`.
pub(crate) fn text(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        part.write(&mut out);
    }
    out
}

/// What a quote in the chat box holds: its chip and the words the agent
/// gets before it follow from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Source {
    /// Lines of a file.
    #[default]
    File,
    /// A terminal's last output; the excerpt's `path` names what ran
    /// ("cargo check").
    Output,
    /// The problems the editor reports, one a line.
    Problems,
    /// The code of the symbol called this, lines of its file.
    Symbol(String),
    /// The language server's declaration of what an editor Ask was about.
    Declaration,
    /// A place in a binary the Binary view asks about: what it is called
    /// ("detect_encoding", "0x14000ca62") and where in it ("line 10",
    /// "cmp"); the excerpt's path is the binary's, its code the place's C
    /// or instructions.
    Binary { name: String, detail: String },
}

/// Lines picked in a diff to ask an agent about: lines of a file as a change
/// left it, or as they were before it (lines the change removed, which the
/// file no longer holds). Also a terminal's output, the problems, or a
/// symbol's code put in the chat box ([`Source`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Quote {
    pub excerpt: Excerpt,
    /// The lines are the file's before the change.
    pub before: bool,
    pub source: Source,
}

impl Quote {
    /// Lines `rows` (0-based) of `text`: what `path` holds after the change,
    /// or held `before` it. `None` when `text` has no such lines. The tests'
    /// way to make the quote a chat reads back from lines it was sent.
    #[cfg(test)]
    pub(crate) fn of(path: &str, text: &str, rows: std::ops::Range<usize>, before: bool, language: &str) -> Option<Self> {
        let lines: Vec<&str> = text.lines().skip(rows.start).take(rows.len()).collect();
        if lines.is_empty() || lines.len() < rows.len() {
            return None;
        }
        Some(Self {
            excerpt: Excerpt {
                path: path.to_owned(),
                first: rows.start + 1,
                last: rows.end,
                language: language.to_owned(),
                code: lines.join("\n"),
                marked: None,
                labelled: !before,
            },
            before,
            source: Source::File,
        })
    }

    /// `text` that something other than a file gave (`source`, named by
    /// `name`: the command that printed it).
    pub(crate) fn text(name: &str, text: &str, source: Source) -> Self {
        let code = text.trim_end_matches('\n');
        Self {
            excerpt: Excerpt {
                path: name.to_owned(),
                first: 1,
                last: code.lines().count().max(1),
                language: String::new(),
                code: code.to_owned(),
                marked: None,
                labelled: false,
            },
            before: false,
            source,
        }
    }

    /// As the agent gets it: "Lines a-b of `path`:" and the lines, or for
    /// removed ones "Before the change, `path:a-b`:"; a terminal's output,
    /// the problems and a symbol say what they are.
    pub(crate) fn parts(&self) -> Vec<Part> {
        let Excerpt { path, first, last, language, code, .. } = &self.excerpt;
        let block = |language: &str| Part::Code { language: language.to_owned(), code: code.clone() };
        match &self.source {
            Source::Output => vec![Part::Text(format!("\nThe last output of `{path}` in the terminal:\n\n")), block("text")],
            Source::Problems => vec![Part::Text("\nThe problems the editor reports:\n\n".into()), block("text")],
            Source::Symbol(name) => vec![Part::Text(format!("\n`{name}`, lines {first}-{last} of `{path}`:\n\n")), block(language)],
            Source::File if self.before => {
                vec![Part::Text(format!("\nBefore the change, `{path}:{first}-{last}`:\n\n")), Part::Lines(self.excerpt.clone())]
            }
            Source::File => vec![Part::Lines(self.excerpt.clone())],
            Source::Declaration => vec![Part::Declaration { language: language.clone(), code: code.clone() }],
            Source::Binary { name, detail } => {
                vec![Part::Text(format!("\n`{name}` ({detail}) in the binary `{path}`:\n\n")), block(language)]
            }
        }
    }
}

/// `typed` with `quotes` under it, as it is sent.
pub(crate) fn with_quotes(mut typed: String, quotes: &[Quote]) -> String {
    for quote in quotes {
        if !typed.is_empty() && !typed.ends_with('\n') {
            typed.push('\n');
        }
        typed.push_str(&text(&quote.parts()));
    }
    typed
}

/// What a line before a quote's code says it is, as [`Quote::parts`] wrote it.
enum Lead {
    Output(String),
    Problems,
    Symbol { name: String, path: String, first: usize, last: usize },
    Binary { name: String, detail: String, path: String },
    Before,
}

/// `text` split before its last line when that line is a quote's lead
/// ("The last output of `cargo check` in the terminal:"): the words before
/// it and what it leads.
fn lead_in(text: &str) -> Option<(&str, Lead)> {
    let trimmed = text.trim_end_matches('\n');
    let start = trimmed.rfind('\n').map_or(0, |ix| ix + 1);
    let line = &trimmed[start..];
    let lead = if line == "The problems the editor reports:" {
        Lead::Problems
    } else if let Some(name) = line.strip_prefix("The last output of `").and_then(|rest| rest.strip_suffix("` in the terminal:")) {
        Lead::Output(name.to_owned())
    } else if let Some(file) = line.strip_prefix("Before the change, `").and_then(|rest| rest.strip_suffix("`:")) {
        file_ref(file)?;
        Lead::Before
    } else if let Some((name, rest)) = line.strip_prefix('`').and_then(|rest| rest.split_once("` ("))
        && let Some((detail, path)) = rest.strip_suffix("`:").and_then(|rest| rest.rsplit_once(") in the binary `"))
    {
        Lead::Binary { name: name.to_owned(), detail: detail.to_owned(), path: path.to_owned() }
    } else {
        let (name, rest) = line.strip_prefix('`')?.split_once("`, lines ")?;
        let (range, path) = rest.strip_suffix("`:")?.split_once(" of `")?;
        let (first, last) = range.split_once('-')?;
        Lead::Symbol { name: name.to_owned(), path: path.to_owned(), first: first.parse().ok()?, last: last.parse().ok()? }
    };
    Some((&text[..start], lead))
}

/// A sent message read back as it was put together: the words typed, and
/// the quotes [`with_quotes`] put under them (lines of a file, a
/// terminal's output, the problems, a symbol, a declaration), so the chat
/// shows each as a chip rather than as its code. A block the words
/// themselves held stays in the words.
pub(crate) fn sent(text: &str) -> (String, Vec<Quote>) {
    let parts = parse(text);
    let mut said = String::new();
    let mut quotes = Vec::new();
    let mut lead = None;
    for (ix, part) in parts.iter().enumerate() {
        match part {
            Part::Text(text) => {
                let quoted = matches!(parts.get(ix + 1), Some(Part::Code { .. } | Part::Lines(_)));
                match quoted.then(|| lead_in(text)).flatten() {
                    Some((words, found)) => {
                        said.push_str(words);
                        lead = Some(found);
                    }
                    None => said.push_str(text),
                }
            }
            Part::Lines(excerpt) => quotes.push(Quote {
                excerpt: Excerpt { marked: None, ..excerpt.clone() },
                before: matches!(lead.take(), Some(Lead::Before)),
                source: Source::File,
            }),
            Part::Declaration { language, code } => quotes.push(Quote {
                excerpt: Excerpt { language: language.clone(), ..Quote::text("declaration", code, Source::Declaration).excerpt },
                before: false,
                source: Source::Declaration,
            }),
            Part::Code { language, code } => match lead.take() {
                Some(Lead::Output(name)) => quotes.push(Quote::text(&name, code, Source::Output)),
                Some(Lead::Problems) => quotes.push(Quote::text("Problems", code, Source::Problems)),
                Some(Lead::Symbol { name, path, first, last }) => quotes.push(Quote {
                    excerpt: Excerpt { path, first, last, language: language.clone(), code: code.clone(), marked: None, labelled: false },
                    before: false,
                    source: Source::Symbol(name),
                }),
                Some(Lead::Binary { name, detail, path }) => {
                    let first = detail.strip_prefix("line ").and_then(|line| line.parse().ok()).unwrap_or(1);
                    let last = first + code.lines().count().max(1) - 1;
                    quotes.push(Quote {
                        excerpt: Excerpt {
                            path,
                            first,
                            last,
                            language: language.clone(),
                            code: code.clone(),
                            marked: None,
                            labelled: false,
                        },
                        before: false,
                        source: Source::Binary { name, detail },
                    })
                }
                Some(Lead::Before) | None => part.write(&mut said),
            },
        }
    }
    (said.trim().to_owned(), quotes)
}

/// Mark in each excerpt the line the question names (`used at
/// tests/queue_test.cpp:6`), when it names one inside it.
fn mark(parts: &mut [Part]) {
    let refs: Vec<FileRef> = parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .flat_map(|text| text.lines().flat_map(inlines))
        .filter_map(|inline| match inline {
            Inline::File(file) if file.last.is_none() => Some(file),
            _ => None,
        })
        .collect();
    for part in parts {
        if let Part::Lines(excerpt) = part {
            excerpt.marked = refs
                .iter()
                .find(|file| file.path == excerpt.path && (excerpt.first..=excerpt.last).contains(&file.line))
                .map(|file| file.line);
        }
    }
}

/// `parts` with their marks set, as [`parse`] reads them back.
#[cfg(test)]
fn marked(mut parts: Vec<Part>) -> Vec<Part> {
    mark(&mut parts);
    parts
}

/// A fence opener: its character, its length and its info string.
fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = trimmed.chars().take_while(|c| *c == marker).count();
    (len >= 3).then(|| (marker, len, trimmed[len..].trim()))
}

/// Whether `line` closes a fence opened by `len` of `marker`.
fn fence_closes(line: &str, marker: char, len: usize) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= len && trimmed.chars().all(|c| c == marker)
}

/// The parts of a user message: see the module docs.
pub(crate) fn parse(text: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    // Where the text not yet in a part starts.
    let mut pending = 0;
    let mut at = 0;
    while at < text.len() {
        let line_end = text[at..].find('\n').map_or(text.len(), |ix| at + ix + 1);
        let line = text[at..line_end].trim_end_matches(['\n', '\r']);
        let Some((marker, len, info)) = fence_open(line) else {
            at = line_end;
            continue;
        };
        if marker == '`' && info.contains('`') {
            // An inline code span, not a fence.
            at = line_end;
            continue;
        }
        // The block's lines, up to its closing fence or the end.
        let body = line_end;
        let mut cursor = body;
        let mut close = None;
        while cursor < text.len() {
            let end = text[cursor..].find('\n').map_or(text.len(), |ix| cursor + ix + 1);
            if fence_closes(text[cursor..end].trim_end_matches(['\n', '\r']), marker, len) {
                close = Some((cursor, end));
                break;
            }
            cursor = end;
        }
        let (code_end, next) = close.unwrap_or((text.len(), text.len()));
        let code = text[body.min(code_end)..code_end].strip_suffix('\n').unwrap_or(&text[body.min(code_end)..code_end]);
        let code = code.strip_suffix('\r').unwrap_or(code).to_owned();
        let language = info.split_whitespace().next().unwrap_or_default().to_owned();
        let before = &text[pending..at];
        let (kept, part) = classify(before, language, code, close.is_some());
        if !kept.is_empty() {
            parts.push(Part::Text(kept.to_owned()));
        }
        parts.push(part);
        pending = next;
        at = next;
    }
    if pending < text.len() {
        parts.push(Part::Text(text[pending..].to_owned()));
    }
    mark(&mut parts);
    parts
}

/// What a fenced block is, by the text before it: that text (less the
/// block's own label) and the part.
fn classify(before: &str, language: String, code: String, closed: bool) -> (&str, Part) {
    let count = code.split('\n').count();
    if closed {
        if let Some(kept) = before.strip_suffix(DECLARATION_LABEL) {
            return (kept, Part::Declaration { language, code });
        }
        if let Some((kept, path, first, last)) = lines_label(before)
            && last + 1 == first + count
        {
            let excerpt = Excerpt { path: path.to_owned(), first, last, language, code, marked: None, labelled: true };
            return (kept, Part::Lines(excerpt));
        }
        if let Some(file) = named_before(before) {
            let last = file.last.unwrap_or(file.line);
            if file.col == 0 && last + 1 == file.line + count {
                let excerpt = Excerpt { path: file.path, first: file.line, last, language, code, marked: None, labelled: false };
                return (before, Part::Lines(excerpt));
            }
        }
    }
    (before, Part::Code { language, code })
}

/// `before` ending in "\nLines a-b of `path`:\n\n": the text before that
/// label, the path and the lines.
fn lines_label(before: &str) -> Option<(&str, &str, usize, usize)> {
    let head = before.strip_suffix("`:\n\n")?;
    let start = head.rfind("\nLines ")?;
    let label = &head[start + "\nLines ".len()..];
    let (range, path) = label.split_once(" of `")?;
    let (first, last) = range.split_once('-')?;
    let (first, last) = (first.parse().ok()?, last.parse().ok()?);
    (!path.is_empty() && !path.contains(['`', '\n']) && first >= 1 && last >= first).then_some((&before[..start], path, first, last))
}

/// The file range `before` names right before a block: "… `path:4-9`:\n\n".
fn named_before(before: &str) -> Option<FileRef> {
    let head = before.strip_suffix("`:\n\n")?;
    let open = head.rfind('`')?;
    file_ref(&head[open + 1..])
}

/// `code` as a file reference: a path with an extension or a folder, then
/// `:line`, `:line:col` or `:first-last`.
pub(crate) fn file_ref(code: &str) -> Option<FileRef> {
    let number = |text: &str| text.parse::<usize>().ok().filter(|n| *n >= 1 && text.bytes().all(|b| b.is_ascii_digit()));
    let (rest, tail) = code.rsplit_once(':')?;
    let (path, line, col, last) = if let Some((first, last)) = tail.split_once('-') {
        let (first, last) = (number(first)?, number(last)?);
        (rest, first, 0, (last >= first).then_some(last))
    } else {
        let tail = number(tail)?;
        match rest.rsplit_once(':').and_then(|(path, line)| Some((path, number(line)?))) {
            Some((path, line)) => (path, line, tail, None),
            None => (rest, tail, 0, None),
        }
    };
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let looks_like_file = name.contains('.') || path.contains(['/', '\\']);
    (looks_like_file && !path.is_empty() && !path.starts_with(' ') && !path.contains(['\n', '`'])).then(|| FileRef {
        path: path.to_owned(),
        line,
        col,
        last,
    })
}

/// `line` split at its inline code spans.
pub(crate) fn inlines(line: &str) -> Vec<Inline<'_>> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        let ticks = rest[open..].bytes().take_while(|b| *b == b'`').count();
        let marker = &rest[open..open + ticks];
        let after = &rest[open + ticks..];
        let Some(close) = after.find(marker) else { break };
        if !rest[..open].is_empty() {
            out.push(Inline::Plain(&rest[..open]));
        }
        let code = &after[..close];
        let trimmed = if ticks > 1 { code.trim() } else { code };
        out.push(match file_ref(trimmed) {
            Some(file) => Inline::File(file),
            None => Inline::Code(trimmed),
        });
        rest = &after[close + ticks..];
    }
    if !rest.is_empty() {
        out.push(Inline::Plain(rest));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const QUEUE_TEST: [&str; 9] = [
        "",
        "#include \"render/queue.h\"",
        "",
        "int main() {",
        "    render::Queue queue;",
        "    for (int i = 0; i < 10; ++i) {",
        "        queue.submit({i, 1.0f});",
        "    }",
        "    queue.end_frame();",
    ];

    fn hover_parts() -> Vec<Part> {
        marked(vec![
            Part::Text("Explain `queue` (local), used at `tests/queue_test.cpp:6`.\n".into()),
            Part::Declaration { language: "cpp".into(), code: "// In main\nrender::Queue queue".into() },
            Part::lines("tests/queue_test.cpp", 1, QUEUE_TEST.map(String::from).to_vec(), "cpp"),
        ])
    }

    #[test]
    fn the_parts_make_the_prompt_dove_always_sent_and_read_back_the_same() {
        let parts = hover_parts();
        let prompt = text(&parts);
        assert_eq!(
            prompt,
            "Explain `queue` (local), used at `tests/queue_test.cpp:6`.\n\
             \nThe language server's declaration:\n\n```cpp\n// In main\nrender::Queue queue\n```\n\
             \nLines 2-10 of `tests/queue_test.cpp`:\n\n```cpp\n\n#include \"render/queue.h\"\n\nint main() {\n    render::Queue queue;\n    for (int i = 0; i < 10; ++i) {\n        queue.submit({i, 1.0f});\n    }\n    queue.end_frame();\n```\n"
        );
        assert!(matches!(&parts[2], Part::Lines(excerpt) if excerpt.marked == Some(6)));
        assert_eq!(parse(&prompt), parts);
    }

    #[test]
    fn a_problem_its_documentation_and_a_selection_read_back_the_same() {
        let problem = marked(vec![
            Part::Text(
                "Explain this error E0308 from rustc at `src/main.rs:3:9` and how to fix it:\n\n> mismatched types\n> expected `u32`\n"
                    .into(),
            ),
            Part::lines(
                "src/main.rs",
                0,
                ["fn main() {", "    let a = 1;", "    let b: u32 = \"x\";", "}", ""].map(String::from).to_vec(),
                "rust",
            ),
        ]);
        assert!(matches!(&problem[1], Part::Lines(excerpt) if excerpt.marked == Some(3)));
        assert_eq!(parse(&text(&problem)), problem);

        // The documentation sits between the declaration and the lines.
        let documented = marked(vec![
            Part::Text("Explain `Queue` (class), used at `a.cpp:1`.\n".into()),
            Part::Declaration { language: "cpp".into(), code: "class Queue {}".into() },
            Part::Text("\nIts documentation:\n\n> Batches draw commands.\n".into()),
            Part::lines("a.cpp", 0, vec!["Queue q;".to_owned()], "cpp"),
        ]);
        assert_eq!(parse(&text(&documented)), documented);

        let selection = "Explain this code from `src/lib.rs:4-5`:\n\n```rust\nlet a = 1;\nlet b = 2;\n```\n";
        let parts = parse(selection);
        assert_eq!(
            parts,
            [
                Part::Text("Explain this code from `src/lib.rs:4-5`:\n\n".into()),
                Part::Lines(Excerpt {
                    path: "src/lib.rs".into(),
                    first: 4,
                    last: 5,
                    language: "rust".into(),
                    code: "let a = 1;\nlet b = 2;".into(),
                    marked: None,
                    labelled: false,
                }),
            ]
        );
        assert_eq!(text(&parts), selection);
    }

    #[test]
    fn code_with_backtick_fences_gets_four() {
        let parts = vec![Part::Declaration { language: "md".into(), code: "```\nx\n```".into() }];
        let prompt = text(&parts);
        assert!(prompt.contains("````md\n```\nx\n```\n````\n"), "{prompt}");
        assert_eq!(parse(&prompt), parts);
    }

    #[test]
    fn other_fences_are_code_blocks_with_their_language() {
        let parts = parse("Why does this fail?\n\n```rust title=x\nfn a() {}\n```\nand this:\n~~~\nplain\n~~~\n");
        assert_eq!(
            parts,
            [
                Part::Text("Why does this fail?\n\n".into()),
                Part::Code { language: "rust".into(), code: "fn a() {}".into() },
                Part::Text("and this:\n".into()),
                Part::Code { language: String::new(), code: "plain".into() },
            ]
        );
        // Text without a fence, and inline code that opens with backticks, stay text.
        assert_eq!(parse("just `this`"), [Part::Text("just `this`".into())]);
        assert_eq!(parse("```inline``` code"), [Part::Text("```inline``` code".into())]);
    }

    #[test]
    fn an_unterminated_fence_runs_to_the_end() {
        assert_eq!(
            parse("Look:\n```cpp\nint a;\nint b;\n"),
            [Part::Text("Look:\n".into()), Part::Code { language: "cpp".into(), code: "int a;\nint b;".into() },]
        );
        // Its label alone doesn't make it a declaration or lines of a file.
        let cut = "x\n\nLines 1-2 of `a.rs`:\n\n```rust\nfn a() {}";
        assert!(matches!(parse(cut).last(), Some(Part::Code { .. })));
        // Lines whose count doesn't match their label are a plain block.
        let wrong = "\nLines 1-3 of `a.rs`:\n\n```rust\nfn a() {}\n```\n";
        assert!(matches!(parse(wrong).last(), Some(Part::Code { .. })));
    }

    #[test]
    fn file_references() {
        let file = |path: &str, line, col, last| Some(FileRef { path: path.into(), line, col, last });
        assert_eq!(file_ref("tests/queue_test.cpp:6"), file("tests/queue_test.cpp", 6, 0, None));
        assert_eq!(file_ref("src/main.rs:3:9"), file("src/main.rs", 3, 9, None));
        assert_eq!(file_ref("src/lib.rs:4-9"), file("src/lib.rs", 4, 0, Some(9)));
        assert_eq!(file_ref(r"C:\work\a.cpp:12"), file(r"C:\work\a.cpp", 12, 0, None));
        assert_eq!(file_ref("Makefile/x:2"), file("Makefile/x", 2, 0, None));
        assert_eq!(file_ref("std::vector"), None);
        assert_eq!(file_ref("queue:6"), None);
        assert_eq!(file_ref("a.rs:0"), None);
        assert_eq!(
            inlines("Explain `queue` (local), used at `tests/queue_test.cpp:6`."),
            [
                Inline::Plain("Explain "),
                Inline::Code("queue"),
                Inline::Plain(" (local), used at "),
                Inline::File(FileRef { path: "tests/queue_test.cpp".into(), line: 6, col: 0, last: None }),
                Inline::Plain("."),
            ]
        );
        assert_eq!(inlines("an `` a`b `` and `open"), [Inline::Plain("an "), Inline::Code("a`b"), Inline::Plain(" and `open")]);
    }

    const FILE: &str = "fn area(w: u32, h: u32) -> u32 {\n    w * h\n}\n\nfn main() {}\n";

    #[test]
    fn picked_lines_are_quoted_with_their_file_and_numbers() {
        let quote = Quote::of("src/area.rs", FILE, 0..3, false, "rust").unwrap();
        assert_eq!((quote.excerpt.first, quote.excerpt.last), (1, 3));
        assert_eq!(quote.excerpt.code, "fn area(w: u32, h: u32) -> u32 {\n    w * h\n}");
        let sent = with_quotes("Why not checked_mul?".into(), std::slice::from_ref(&quote));
        assert_eq!(
            sent,
            "Why not checked_mul?\n\nLines 1-3 of `src/area.rs`:\n\n```rust\nfn area(w: u32, h: u32) -> u32 {\n    w * h\n}\n```\n"
        );
        // The chat folds them back into a chip under the question.
        assert_eq!(parse(&sent), [Part::Text("Why not checked_mul?\n".into()), Part::Lines(quote.excerpt.clone())]);
        // One line, the last one, and lines the text does not have.
        let one = Quote::of("src/area.rs", FILE, 4..5, false, "rust").unwrap();
        assert_eq!((one.excerpt.first, one.excerpt.last, one.excerpt.code.as_str()), (5, 5, "fn main() {}"));
        assert_eq!(Quote::of("src/area.rs", FILE, 4..7, false, "rust"), None);
        assert_eq!(Quote::of("src/area.rs", FILE, 9..10, false, "rust"), None);
        assert_eq!(Quote::of("src/area.rs", "", 0..1, false, "rust"), None);
    }

    #[test]
    fn removed_lines_say_they_are_from_before_the_change() {
        let quote = Quote::of("src/area.rs", FILE, 1..2, true, "rust").unwrap();
        let message = with_quotes(String::new(), std::slice::from_ref(&quote));
        assert_eq!(message, "\nBefore the change, `src/area.rs:2-2`:\n\n```rust\n    w * h\n```\n");
        assert_eq!(parse(&message), [Part::Text("\nBefore the change, `src/area.rs:2-2`:\n\n".into()), Part::Lines(quote.excerpt.clone())]);
        // Several quotes follow one another, each under its own label, and
        // the chat reads them back as chips under the words.
        let after = Quote::of("src/area.rs", FILE, 4..5, false, "rust").unwrap();
        let both = with_quotes("Keep this?".into(), &[quote.clone(), after.clone()]);
        assert_eq!(sent(&both), ("Keep this?".to_string(), vec![quote, after]));
    }

    #[test]
    fn a_message_reads_back_as_its_words_and_the_quotes_it_carried() {
        let output = Quote::text("cargo check", "error[E0308]\n  --> src/a.rs:3\n", Source::Output);
        let problems = Quote::text("Problems", "src/a.rs:3 error mismatched types", Source::Problems);
        let symbol = Quote {
            excerpt: Excerpt {
                path: "src/area.rs".into(),
                first: 1,
                last: 3,
                language: "rust".into(),
                code: "fn area(w: u32, h: u32) -> u32 {\n    w * h\n}".into(),
                marked: None,
                labelled: false,
            },
            before: false,
            source: Source::Symbol("area".into()),
        };
        let lines = Quote::of("src/area.rs", FILE, 4..5, false, "rust").unwrap();
        let quotes = vec![output, problems, symbol, lines];
        assert_eq!(sent(&with_quotes("Why does this fail?".into(), &quotes)), ("Why does this fail?".to_string(), quotes));
        // A block typed in the words stays in them; plain words are all words.
        let typed = "Is this right?\n\n```rust\nlet a = 1;\n```\n";
        assert_eq!(sent(typed), (typed.trim().to_string(), vec![]));
        assert_eq!(sent("just words"), ("just words".to_string(), vec![]));
        // An editor Ask's declaration is a chip too.
        let (said, quotes) = sent(&text(&hover_parts()));
        assert_eq!(said, "Explain `queue` (local), used at `tests/queue_test.cpp:6`.");
        assert_eq!(quotes.iter().map(|quote| quote.source.clone()).collect::<Vec<_>>(), [Source::Declaration, Source::File]);
    }
}
