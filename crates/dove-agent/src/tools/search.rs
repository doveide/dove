//! `search`: find text in the project's files.
//!
//! A query is literal text unless `regex` is set. The walk counts matching
//! lines in every file in scope (in parallel), the files are put in path
//! order, and one page of them is read again to show the matching lines
//! with their context. A match is a line where the query matches (a
//! multi-line match counts at its first line and shows every line it
//! covers).

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use dove_llm::{Json, ToolSpec};
use regex::bytes::{Regex, RegexBuilder};
use regex_syntax::ast::{self, Ast, ClassSetItem};
use serde_json::json;

use super::{
    Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier, numbered,
    scan::{self, Ended, Names, Patterns, Walk},
    util,
};

const DESCRIPTION: &str = "Search the contents of files. `query` is plain text unless `regex: true`; \
case is ignored unless the query contains a capital letter (`case` overrides). Results are grouped by \
file, one numbered row per matching line (`  12 | text`) with `around` lines of context (`  13 : text`). \
Searches the project unless `paths` narrows it, skipping hidden and git-ignored files; `include`/`exclude` \
take globs such as `*.rs` or `tests/`. When the footer offers a cursor, pass it with the same arguments \
for the next page.\n\
Example: {\"query\": \"fn parse_\", \"include\": [\"*.rs\"], \"around\": 2}";

/// A row longer than this is cut (around the match, for a match row).
/// Formatters wrap hand-written code at 80–120 columns and long string
/// literals rarely pass 300, so 400 bytes shows such lines whole; a longer
/// line is minified code or data, where a window around the match is what
/// helps, and a one-line bundle can't fill the page.
const MAX_ROW_BYTES: usize = 400;
/// Matches per page unless `limit` says otherwise: enough to judge a
/// pattern's spread, small enough to read.
const DEFAULT_LIMIT: usize = 100;
/// Most matches one page may ask for: 500 rows already fill the page's
/// byte budget with ordinary code.
const MAX_LIMIT: usize = 500;
/// Most context lines either side: past ten, `read` the range instead.
const MAX_AROUND: usize = 10;
/// Files larger than this are not searched: source and text the model
/// edits are far smaller; these are logs, dumps and datasets, which would
/// eat the time budget. They are named in a note.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Bytes of rows one page holds: about 12,000 tokens, a page a model reads
/// whole.
const PAGE_BYTES: usize = 48 * 1024;
/// How long the walk may take: a search running longer is scanning far
/// more than the question needs, and the model is waiting.
const BUDGET: Duration = Duration::from_secs(15);
/// Large files named in the note before "and N more".
const NAMED_SKIPS: usize = 5;

pub struct SearchTool {
    budget: Duration,
}

impl Default for SearchTool {
    fn default() -> Self {
        Self { budget: BUDGET }
    }
}

#[cfg(test)]
impl SearchTool {
    pub fn with_budget(budget: Duration) -> Self {
        Self { budget }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Smart,
    Exact,
    Ignore,
}

/// A matching line: where the match starts, and the last line it covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hit {
    first: u32,
    last: u32,
}

/// A file with matches, as the walk found it.
struct Found {
    path: PathBuf,
    shown: String,
    key: String,
    matches: usize,
    binary: bool,
}

impl Tool for SearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Text to find (a regex with `regex: true`)" },
                    "regex": { "type": "boolean", "description": "Read `query` as a regular expression (default false)" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Files or folders to search (default: the project)" },
                    "include": { "type": "array", "items": { "type": "string" }, "description": "Only files matching these globs" },
                    "exclude": { "type": "array", "items": { "type": "string" }, "description": "Leave out files and folders matching these globs" },
                    "case": { "type": "string", "enum": ["smart", "exact", "ignore"], "description": "smart (default): exact only when the query has a capital letter" },
                    "around": { "type": "integer", "description": "Context lines before and after each match (default 0, at most 10)" },
                    "limit": { "type": "integer", "description": "Matches per page (default 100, at most 500)" },
                    "cursor": { "type": "string", "description": "The previous page's cursor, to continue" }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        match self.search(&args, cx) {
            Ok(output) => output,
            Err(message) => util::err(message),
        }
    }
}

impl SearchTool {
    fn search(&self, args: &Json, cx: &ToolCx) -> Result<ToolOutput, String> {
        let query = util::str_arg(args, "query").filter(|query| !query.is_empty()).ok_or("`query` is required: the text to find.")?;
        let as_regex = util::bool_arg(args, "regex").unwrap_or(false);
        let case = match util::str_arg(args, "case").map(str::trim) {
            None | Some("" | "smart") => Case::Smart,
            Some("exact") => Case::Exact,
            Some("ignore") => Case::Ignore,
            Some(other) => return Err(format!("`case` is \"smart\", \"exact\" or \"ignore\", not \"{other}\".")),
        };
        let around = scan::count_arg(args, "around", 0, 0, MAX_AROUND);
        let limit = scan::count_arg(args, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT);
        let regex = compile(query, as_regex, case)?;

        let include = scan::list_arg(args, "include");
        let exclude = scan::list_arg(args, "exclude");
        let include = include.as_deref().map(|globs| Patterns::new(cx.cwd, globs, "include")).transpose()?;
        let exclude = exclude.as_deref().map(|globs| Patterns::new(cx.cwd, globs, "exclude")).transpose()?.map(Arc::new);

        let fingerprint = scan::fingerprint(&json!([
            "search",
            query,
            as_regex,
            format!("{case:?}"),
            scan::list_arg(args, "paths"),
            scan::list_arg(args, "include"),
            scan::list_arg(args, "exclude"),
        ]));
        let cursor = util::str_arg(args, "cursor")
            .filter(|cursor| !cursor.trim().is_empty())
            .map(|cursor| scan::decode_cursor(cursor, fingerprint, "search"))
            .transpose()?;

        let roots = scan::roots(args, cx.cwd);
        if roots.found.is_empty() {
            return Err(format!("Nothing to search: {} not found.", roots.missing.join(", ")));
        }

        // Count the matching lines of every file in scope.
        let found: Mutex<Vec<Found>> = Mutex::new(Vec::new());
        let too_large: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let visit = |path: &Path| {
            let Names { shown, matched } = scan::names(cx.cwd, &roots.found, path);
            if include.as_ref().is_some_and(|include| !include.selects(&matched, false)) {
                return;
            }
            if std::fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_FILE_BYTES) {
                too_large.lock().unwrap_or_else(PoisonError::into_inner).push(shown);
                return;
            }
            let Ok(bytes) = std::fs::read(path) else { return };
            let matches = hits(&regex, &bytes).len();
            if matches > 0 {
                // A NUL byte never appears in text the model could use.
                let binary = bytes.contains(&0);
                let key = scan::order_key(&shown);
                found.lock().unwrap_or_else(PoisonError::into_inner).push(Found { path: path.to_path_buf(), shown, key, matches, binary });
            }
        };
        let walk = Walk { cwd: cx.cwd, roots: &roots.found, hidden: false, ignored: false, exclude, budget: self.budget, abort: cx.abort };
        let ended = walk.run(&visit);
        if ended == Ended::Aborted {
            return Err("The search was cancelled.".to_owned());
        }
        let mut found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
        found.sort_by(|a, b| (&a.key, &a.shown).cmp(&(&b.key, &b.shown)));
        let mut too_large = too_large.into_inner().unwrap_or_else(PoisonError::into_inner);
        too_large.sort_by_cached_key(|shown| (scan::order_key(shown), shown.clone()));

        let mut notes = Vec::new();
        if !roots.missing.is_empty() {
            notes.push(format!("Not found: {}.", roots.missing.join(", ")));
        }
        if !too_large.is_empty() {
            let mut named = too_large.iter().take(NAMED_SKIPS).cloned().collect::<Vec<_>>().join(", ");
            if too_large.len() > NAMED_SKIPS {
                let _ = write!(named, " and {} more", too_large.len() - NAMED_SKIPS);
            }
            notes.push(format!("Not searched, over {}: {named}.", util::format_bytes(MAX_FILE_BYTES as usize)));
        }
        if ended == Ended::OutOfTime {
            notes.push(format!(
                "Partial results: the search stopped after {}, so some files were never read. Narrow `paths` or `include` to search the rest.",
                scan::seconds(self.budget)
            ));
        }

        let text_files = found.iter().filter(|file| !file.binary).count();
        let total: usize = found.iter().filter(|file| !file.binary).map(|file| file.matches).sum();
        let binaries = found.len() - text_files;
        if found.is_empty() {
            let mut out = format!("No matches for {query:?} in {}.", scan::describe_scope(args));
            for note in &notes {
                let _ = write!(out, "\n{note}");
            }
            return Ok(util::ok(out));
        }

        let keys: Vec<(String, &str)> = found.iter().map(|file| (file.key.clone(), file.shown.as_str())).collect();
        let (start, skip) = scan::resume_at(&keys, cursor.as_ref());
        let before: usize = found[..start].iter().filter(|file| !file.binary).map(|file| file.matches).sum::<usize>() + skip;
        let page = page(&found, start, skip, limit, around, &regex);

        let mut out = page.blocks.join("\n\n");
        if out.is_empty() {
            out.push_str("No more matches past this cursor.");
        }
        out.push('\n');
        for note in &notes {
            let _ = write!(out, "\n{note}");
        }
        let mut footer = vec![format!("{} in {}", scan::plural(total, "match", "matches"), scan::plural(text_files, "file", "files"))];
        if binaries > 0 {
            footer.push(scan::plural(binaries, "binary file", "binary files"));
        }
        let next = page.next.map(|next| scan::encode_cursor(fingerprint, &next));
        if page.shown > 0 {
            footer.extend(scan::page_segments(before + 1, before + page.shown, total, next));
        } else if let Some(next) = next {
            footer.push(format!("more: cursor \"{next}\""));
        }
        let _ = write!(out, "\n{}", footer.join(" · "));
        let mut output = util::ok(out);
        output.details = ToolDetails { locations: page.files, ..ToolDetails::default() };
        Ok(output)
    }
}

// ----------------------------------------------------------------- query

/// The query as a regex: literal unless `as_regex`, case by `case`,
/// `^`/`$` at line ends (CRLF too).
fn compile(query: &str, as_regex: bool, case: Case) -> Result<Regex, String> {
    let pattern = if as_regex {
        if let Err(error) = regex_syntax::Parser::new().parse(query) {
            return Err(match &error {
                regex_syntax::Error::Parse(error) => syntax_error(query, error.span(), error.kind()),
                regex_syntax::Error::Translate(error) => syntax_error(query, error.span(), error.kind()),
                other => {
                    format!("`query` is not a valid regex: {other}\nTo search for this text as written, use `regex: false` (the default).")
                }
            });
        }
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let ignore_case = match case {
        Case::Exact => false,
        Case::Ignore => true,
        Case::Smart => !has_capital(query, as_regex),
    };
    RegexBuilder::new(&pattern).case_insensitive(ignore_case).multi_line(true).crlf(true).build().map_err(|error| {
        format!("`query` can't be used as a regex: {error}\nSimplify it, or use `regex: false` to search for the text as written.")
    })
}

/// The syntax error, its position as a character number with a caret
/// under it, and the literal-text way out.
fn syntax_error(query: &str, span: &ast::Span, problem: impl std::fmt::Display) -> String {
    let at = query[..span.start.offset.min(query.len())].chars().count();
    let mut out = format!("`query` is not a valid regex: {problem}, at character {}.", at + 1);
    if !query.contains('\n') {
        let _ = write!(out, "\n  {query}\n  {}^", " ".repeat(at));
    }
    out.push_str("\nTo search for this text as written, use `regex: false` (the default).");
    out
}

/// Whether the query asks for case: a capital letter written as itself
/// (in a regex, not in an escape such as `\S` or `\W`).
fn has_capital(query: &str, as_regex: bool) -> bool {
    if !as_regex {
        return query.chars().any(char::is_uppercase);
    }
    struct Capitals(bool);
    impl ast::Visitor for Capitals {
        type Output = bool;
        type Err = std::convert::Infallible;

        fn finish(self) -> Result<bool, Self::Err> {
            Ok(self.0)
        }

        fn visit_pre(&mut self, node: &Ast) -> Result<(), Self::Err> {
            if let Ast::Literal(literal) = node {
                self.0 |= literal.c.is_uppercase();
            }
            Ok(())
        }

        fn visit_class_set_item_pre(&mut self, item: &ClassSetItem) -> Result<(), Self::Err> {
            match item {
                ClassSetItem::Literal(literal) => self.0 |= literal.c.is_uppercase(),
                ClassSetItem::Range(range) => self.0 |= range.start.c.is_uppercase() || range.end.c.is_uppercase(),
                _ => {}
            }
            Ok(())
        }
    }
    ast::parse::Parser::new().parse(query).is_ok_and(|parsed| ast::visit(&parsed, Capitals(false)).unwrap_or(false))
}

// --------------------------------------------------------------- matching

fn newlines(bytes: &[u8]) -> u32 {
    bytes.iter().filter(|&&byte| byte == b'\n').count() as u32
}

/// The matching lines of `bytes`, in order.
fn hits(regex: &Regex, bytes: &[u8]) -> Vec<Hit> {
    let mut out: Vec<Hit> = Vec::new();
    let (mut line, mut counted) = (1u32, 0usize);
    for found in regex.find_iter(bytes) {
        // An empty match after the final newline is on no line.
        if found.start() == bytes.len() && (bytes.is_empty() || bytes.ends_with(b"\n")) {
            break;
        }
        line += newlines(&bytes[counted..found.start()]);
        counted = found.start();
        let covered = found.as_bytes();
        let last = line + newlines(covered.strip_suffix(b"\n").unwrap_or(covered));
        match out.last_mut() {
            Some(hit) if hit.first == line => hit.last = hit.last.max(last),
            _ => out.push(Hit { first: line, last }),
        }
    }
    out
}

/// Byte ranges of the lines of `bytes`, without their line endings.
fn lines(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (at, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' {
            out.push((start, at));
            start = at + 1;
        }
    }
    if start < bytes.len() {
        out.push((start, bytes.len()));
    }
    for (start, end) in &mut out {
        if *end > *start && bytes[*end - 1] == b'\r' {
            *end -= 1;
        }
    }
    out
}

// ------------------------------------------------------------- rendering

/// Back to the start of a UTF-8 character.
fn char_start(bytes: &[u8], mut at: usize) -> usize {
    while at > 0 && at < bytes.len() && (bytes[at] & 0xC0) == 0x80 {
        at -= 1;
    }
    at
}

/// A line's text as a row shows it: whole up to [`MAX_ROW_BYTES`], else
/// a window of that size around the first match in it (`focus`), with `…`
/// where it was cut.
fn row_text(line: &[u8], focus: Option<usize>) -> String {
    if line.len() <= MAX_ROW_BYTES {
        return String::from_utf8_lossy(line).into_owned();
    }
    let start = char_start(line, focus.map_or(0, |at| at.saturating_sub(MAX_ROW_BYTES / 4)));
    let end = char_start(line, (start + MAX_ROW_BYTES).min(line.len()));
    let end = if start + MAX_ROW_BYTES >= line.len() { line.len() } else { end };
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&String::from_utf8_lossy(&line[start..end]));
    if end < line.len() {
        out.push('…');
    }
    out
}

/// One page: the file blocks, how many matches they show, the files
/// shown, and where the next page starts.
struct Page {
    blocks: Vec<String>,
    shown: usize,
    files: Vec<PathBuf>,
    next: Option<scan::Cursor>,
}

/// Files from `start` (`skip` matches into it) while they fit `limit`
/// matches and [`PAGE_BYTES`]. A file is never split between pages unless
/// it alone is more than a page; then it goes on over as many as it needs.
fn page(found: &[Found], start: usize, skip: usize, limit: usize, around: usize, regex: &Regex) -> Page {
    let mut page = Page { blocks: Vec::new(), shown: 0, files: Vec::new(), next: None };
    let mut bytes = 0;
    for (at, file) in found.iter().enumerate().skip(start) {
        let skip = if at == start { skip } else { 0 };
        let resume = |skip: usize| Some(scan::Cursor { path: file.shown.clone(), skip });
        if file.binary {
            let line = format!("{} — binary, {} (not shown)", file.shown, scan::plural(file.matches, "match", "matches"));
            if !page.blocks.is_empty() && bytes + line.len() > PAGE_BYTES {
                page.next = resume(0);
                break;
            }
            bytes += line.len() + 2;
            page.blocks.push(line);
            continue;
        }
        let first_on_page = page.shown == 0;
        if !first_on_page && page.shown + file.matches > limit {
            page.next = resume(0);
            break;
        }
        let Ok(content) = std::fs::read(&file.path) else { continue };
        let all = hits(regex, &content);
        if skip >= all.len() {
            continue;
        }
        let room = if first_on_page { PAGE_BYTES.saturating_sub(bytes) } else { usize::MAX };
        let block = render_file(file, &content, &all, skip, limit - page.shown, around, room, regex);
        if !first_on_page && bytes + block.text.len() > PAGE_BYTES {
            page.next = resume(0);
            break;
        }
        bytes += block.text.len() + 2;
        page.blocks.push(block.text);
        page.files.push(file.path.clone());
        page.shown += block.taken;
        if skip + block.taken < all.len() {
            page.next = resume(skip + block.taken);
            break;
        }
        if page.shown >= limit || bytes >= PAGE_BYTES {
            page.next = found.get(at + 1).map(|next| scan::Cursor { path: next.shown.clone(), skip: 0 });
            break;
        }
    }
    page
}

struct Block {
    text: String,
    taken: usize,
}

/// A file's header and rows for its matches `skip..`, at most `take` of
/// them and, past the first, while the rows fit `room` bytes.
#[allow(clippy::too_many_arguments)]
fn render_file(file: &Found, content: &[u8], all: &[Hit], skip: usize, take: usize, around: usize, room: usize, regex: &Regex) -> Block {
    let lines = lines(content);
    let last_line = lines.len().max(1) as u32;
    let around = around as u32;
    // Each match's window, merged where they touch.
    let mut groups: Vec<(u32, u32)> = Vec::new();
    let mut taken = 0;
    let mut estimate = 0;
    for hit in &all[skip..] {
        if taken == take || (taken > 0 && estimate > room) {
            break;
        }
        let low = hit.first.saturating_sub(around).max(1);
        let high = (hit.last + around).min(last_line);
        estimate += (low..=high).map(|n| lines.get(n as usize - 1).map_or(0, |(s, e)| (e - s).min(MAX_ROW_BYTES) + 10)).sum::<usize>();
        match groups.last_mut() {
            Some(group) if low <= group.1 + 1 => group.1 = group.1.max(high),
            _ => groups.push((low, high)),
        }
        taken += 1;
    }
    let (span_low, span_high) = (groups.first().map_or(1, |g| g.0), groups.last().map_or(1, |g| g.1));
    // Every line a match covers in the shown span, this page's or not.
    let matched: BTreeSet<u32> = all
        .iter()
        .filter(|hit| hit.last >= span_low && hit.first <= span_high)
        .flat_map(|hit| hit.first.max(span_low)..=hit.last.min(span_high))
        .collect();
    let pad = numbered::padded(span_high);

    let mut text = format!("{} — {}", file.shown, scan::plural(all.len(), "match", "matches"));
    if taken < all.len() {
        let _ = write!(text, " · showing {}–{}", numbered::thousands(skip + 1), numbered::thousands(skip + taken));
    }
    for (index, &(low, high)) in groups.iter().enumerate() {
        if index > 0 {
            let _ = write!(text, "\n{}", numbered::gap(pad));
        }
        for number in low..=high {
            let Some(&(start, end)) = lines.get(number as usize - 1) else { break };
            let line = &content[start..end];
            let is_match = matched.contains(&number);
            let focus = if is_match { regex.find(line).map(|found| found.start()) } else { None };
            let _ = write!(text, "\n{}", numbered::marked_row(number, pad, if is_match { '|' } else { ':' }, &row_text(line, focus)));
        }
    }
    Block { text, taken }
}

#[cfg(test)]
mod tests;
