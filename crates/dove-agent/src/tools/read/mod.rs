//! `read`: a file's lines with their numbers and the file's version, a
//! directory two levels deep, an image as an image, or a tool's saved
//! output (`artifact://<id>`).

mod binary;
mod dir;
mod file;

pub(crate) use dir::summarised;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use dove_llm::{Content, Json, ToolSpec};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, util};

pub const NAME: &str = "read";

/// Lines one read shows unless `limit` says otherwise: 400 lines is a whole
/// typical source file (the median is under 300) and about 4,000 tokens.
pub const DEFAULT_LIMIT: u32 = 400;
/// The most lines one read may ask for. Past 2,000 the byte budget below
/// binds anyway, and a model asking for more usually wants grep.
pub const MAX_LIMIT: u32 = 2000;
/// Bytes of rows one result may hold: 40,000 bytes is about 10,000 tokens,
/// so 400 lines of ordinary code (about 16 KB) always fit, and only wide
/// lines (data, generated code) stop a page early.
pub const MAX_BYTES: usize = 40_000;
/// Files one `paths` read may name.
const MAX_PATHS: usize = 30;
/// Budget left under which a `paths` read stops showing more files.
const MIN_LEFT: usize = 2_000;

/// Where a tool's saved output with id `id` lives.
pub fn artifact_path(artifacts_dir: &Path, id: &str) -> PathBuf {
    artifacts_dir.join(format!("{id}.log"))
}

/// The plain paths a stored `read` call names (`path`, then each of
/// `paths`), for the loop's re-read check and summaries (compaction's file
/// list). Calls made before `offset`/`ranges` existed carried their lines
/// in the path (`src/a.rs:10-20`, `:raw`); that suffix is dropped.
pub fn paths_of(arguments: &Json) -> Vec<String> {
    let listed = arguments.get("paths").and_then(Json::as_array).into_iter().flatten().filter_map(|item| match item {
        Json::String(path) => Some(path.as_str()),
        item => util::str_arg(item, "path"),
    });
    util::str_arg(arguments, "path").into_iter().chain(listed).filter_map(plain_path).collect()
}

/// `path` without a line selector suffix.
fn plain_path(path: &str) -> Option<String> {
    let mut path = path.trim();
    for _ in 0..2 {
        let Some((base, chunk)) = path.rsplit_once(':') else { break };
        let lines = !chunk.is_empty()
            && chunk.chars().any(|c| c.is_ascii_digit())
            && chunk.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | ',' | '.'));
        // `C:` is a drive, not a selector.
        if !(lines || chunk.eq_ignore_ascii_case("raw")) || base.len() <= 1 {
            break;
        }
        path = base;
    }
    (!path.is_empty()).then(|| path.to_owned())
}

const DESCRIPTION: &str = "\
Read a file, a directory or a tool's saved output.

A file comes back as numbered lines, `  12 | text`, ending with one line such as `lines 1–400 of 2,310 · v3K7Q9A · next: offset 401`. The `v…` part is the file's version: `edit` (`lines`, `block`) and `write` (to replace a file) ask for it.

- `path`: a file, a directory or `artifact://<id>`.
- `offset`, `limit`: the first line and how many lines (default the first 400).
- `ranges`: several spans at once, e.g. `[[10, 40], [200, 230]]`.
- `raw`: the text without line numbers and without cutting long lines.
- `hidden`: for a directory, also list gitignored entries.
- `paths`: several files in one call instead of `path`, each {path, offset?, limit?}; they share one result's size. Read every file you will need this way, in one call.

Directories are listed two levels deep; build output, dependency and version-control folders show as one line with a count. Images come back as images; other binary files are named by type.

Example: {\"path\": \"src/parser.rs\", \"offset\": 120, \"limit\": 80}

Don't copy the `  12 | ` prefixes into an edit or write: they are not part of the file.";

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadTool;

/// What to show of a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    /// From `offset` (1-based), `limit` lines.
    Page { offset: u32, limit: u32 },
    /// These spans, each `(from, to)` inclusive.
    Ranges(Vec<(u32, u32)>),
}

pub(crate) struct Request<'a> {
    pub path: &'a str,
    pub window: Window,
    pub raw: bool,
    pub hidden: bool,
    /// Bytes of rows it may show: [`MAX_BYTES`], or what is left of a
    /// `paths` read's.
    pub budget: usize,
}

/// A number, or a string holding one (weaker models quote numbers).
fn number(value: &Json) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite())
}

fn count(args: &Json, key: &str) -> Result<Option<u32>, String> {
    match util::num_arg(args, key) {
        None if args.get(key).is_none_or(Json::is_null) => Ok(None),
        Some(n) if n >= 1.0 && n.fract() == 0.0 && n <= u32::MAX as f64 => Ok(Some(n as u32)),
        _ => Err(format!("`{key}` must be a whole number from 1.")),
    }
}

fn parse(args: &Json) -> Result<Request<'_>, String> {
    let path = util::str_arg(args, "path")
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or("`path` is required: a file, a directory or artifact://<id>.")?;
    let offset = count(args, "offset")?;
    let limit = count(args, "limit")?;
    let ranges = args.get("ranges").filter(|ranges| !ranges.is_null());
    let window = match ranges {
        Some(_) if offset.is_some() || limit.is_some() => return Err("Give `offset`/`limit` or `ranges`, not both.".into()),
        Some(ranges) => {
            let list = ranges
                .as_array()
                .filter(|list| !list.is_empty())
                .ok_or("`ranges` is a list of [from, to] pairs, e.g. [[10, 40], [200, 230]].")?;
            let mut spans = Vec::new();
            for (at, span) in list.iter().enumerate() {
                let pair: Vec<f64> = span.as_array().map(|pair| pair.iter().filter_map(number).collect()).unwrap_or_default();
                match pair.as_slice() {
                    [from, to] if *from >= 1.0 && to >= from && from.fract() == 0.0 && to.fract() == 0.0 => {
                        spans.push((*from as u32, (*to).min(u32::MAX as f64) as u32))
                    }
                    _ => return Err(format!("`ranges[{at}]` must be [from, to] with 1 <= from <= to.")),
                }
            }
            spans.sort_unstable();
            Window::Ranges(spans)
        }
        None => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT);
            if limit > MAX_LIMIT {
                return Err(format!("`limit` is at most {MAX_LIMIT}; page with `offset`, or use grep to find what you need."));
            }
            Window::Page { offset: offset.unwrap_or(1), limit }
        }
    };
    Ok(Request {
        path,
        window,
        raw: util::bool_arg(args, "raw").unwrap_or(false),
        hidden: util::bool_arg(args, "hidden").unwrap_or(false),
        budget: MAX_BYTES,
    })
}

impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File, directory or artifact://<id>." },
                    "offset": { "type": "integer", "minimum": 1, "description": "First line to show (1-based)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "description": "Lines to show; default 400." },
                    "ranges": {
                        "type": "array",
                        "items": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "minItems": 2, "maxItems": 2 },
                        "description": "Spans to show, [from, to] each, instead of offset/limit."
                    },
                    "raw": { "type": "boolean", "description": "No line numbers, long lines whole." },
                    "hidden": { "type": "boolean", "description": "Directories: list gitignored entries too." },
                    "paths": { "type": "array", "items": { "type": "object" }, "description": "Several files: {path, offset?, limit?} each." }
                }
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Shared
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        if let Some(paths) = args.get("paths").filter(|paths| !paths.is_null()) {
            return several(cx, &args, paths);
        }
        match parse(&args) {
            Ok(request) => one(cx, &request),
            Err(message) => util::err(message),
        }
    }
}

/// One path's read.
fn one(cx: &ToolCx, request: &Request) -> ToolOutput {
    if let Some(id) = request.path.strip_prefix("artifact://") {
        return file::artifact(cx, id, request);
    }
    let abs = cx.resolve(request.path);
    if crate::privacy::blocked(cx.cwd, &abs, abs.is_dir()) {
        return util::err(crate::privacy::REFUSAL);
    }
    let display = util::display_path(cx.cwd, &abs);
    let meta = match std::fs::metadata(&abs) {
        Ok(meta) => meta,
        Err(error) => return util::err(missing(cx, &abs, &display, &error)),
    };
    let mut output = if meta.is_dir() { dir::list(&abs, &display, request) } else { file::read(cx, &abs, &display, meta.len(), request) };
    output.details.locations = vec![abs];
    output
}

/// `paths` (and `path`, when given too): each read under a header, in the
/// order named, sharing [`MAX_BYTES`]; the files past it are named.
fn several(cx: &ToolCx, args: &Json, paths: &Json) -> ToolOutput {
    const USAGE: &str = "`paths` is a list of files, each {\"path\": …} with an optional offset and limit, e.g. [{\"path\": \"a.py\"}, {\"path\": \"b.py\", \"offset\": 200}].";
    let Some(list) = paths.as_array().filter(|list| !list.is_empty()) else { return util::err(USAGE) };
    let first = args.get("path").filter(|path| path.is_string());
    let items: Vec<&Json> = first.into_iter().chain(list).collect();
    if items.len() > MAX_PATHS {
        return util::err(format!("`paths` names {} files; one read takes at most {MAX_PATHS}.", items.len()));
    }
    let raw = util::bool_arg(args, "raw").unwrap_or(false);
    let hidden = util::bool_arg(args, "hidden").unwrap_or(false);
    let mut sections = Vec::new();
    let mut images = Vec::new();
    let mut locations = Vec::new();
    let mut left_out = Vec::new();
    let mut used = 0usize;
    let mut failed = 0usize;
    for (at, item) in items.iter().enumerate() {
        let parsed = match item {
            Json::String(path) if !path.trim().is_empty() => Ok(Request {
                path: path.trim(),
                window: Window::Page { offset: 1, limit: DEFAULT_LIMIT },
                raw: false,
                hidden: false,
                budget: MAX_BYTES,
            }),
            Json::Object(_) => parse(item),
            _ => Err(USAGE.to_owned()),
        };
        let mut request = match parsed {
            Ok(request) => request,
            Err(message) => {
                failed += 1;
                sections.push(format!("== paths[{at}] ==\n{message}"));
                continue;
            }
        };
        let left = MAX_BYTES.saturating_sub(used);
        if left < MIN_LEFT {
            left_out.push(request.path);
            continue;
        }
        request.raw |= raw;
        request.hidden |= hidden;
        request.budget = left;
        let output = one(cx, &request);
        let mut text = String::new();
        for content in output.content {
            match content {
                Content::Text { text: part, .. } => text.push_str(&part),
                other => images.push(other),
            }
        }
        used += text.len();
        failed += usize::from(output.is_error);
        locations.extend(output.details.locations);
        let header = if request.path.starts_with("artifact://") {
            request.path.to_owned()
        } else {
            util::display_path(cx.cwd, &cx.resolve(request.path))
        };
        sections.push(format!("== {header} ==\n{text}"));
    }
    if !left_out.is_empty() {
        sections.push(format!(
            "Not shown, this read's {} KB are used: {}. Read them in another call.",
            MAX_BYTES / 1000,
            left_out.join(", ")
        ));
    }
    let text = sections.join("\n\n");
    let mut output = if failed == items.len() { util::err(text) } else { util::ok(text) };
    output.content.extend(images);
    output.details.locations = locations;
    output
}

/// A path that isn't there: the error, and siblings that look like it.
fn missing(cx: &ToolCx, abs: &Path, display: &str, error: &std::io::Error) -> String {
    let mut message = util::io_message(error, display);
    if error.kind() != std::io::ErrorKind::NotFound {
        return message;
    }
    let Some(name) = abs.file_name().map(|name| name.to_string_lossy().to_lowercase()) else { return message };
    let stem = name.split('.').next().unwrap_or(&name).to_owned();
    let parent = abs.parent().unwrap_or(cx.cwd);
    let Ok(entries) = std::fs::read_dir(parent) else {
        message.push_str(&format!(" Its folder {} doesn't exist either.", util::display_path(cx.cwd, parent)));
        return message;
    };
    let mut alike: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|other| {
            let lower = other.to_lowercase();
            !stem.is_empty() && (lower.starts_with(&stem) || lower.split('.').next() == Some(stem.as_str()))
        })
        .take(5)
        .collect();
    alike.sort();
    if !alike.is_empty() {
        let shown: Vec<String> = alike.iter().map(|other| util::display_path(cx.cwd, &parent.join(other))).collect();
        message.push_str(&format!(" Similar: {}.", shown.join(", ")));
    }
    message
}
