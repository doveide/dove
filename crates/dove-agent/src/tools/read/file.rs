//! Reading one file: text as numbered lines (files over
//! [`MAX_REMEMBERED_BYTES`] streamed line by line, never loaded whole),
//! images as images, other binaries by name, and saved tool output.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Read},
    path::Path,
};

use super::{
    MAX_BYTES, Request, Window,
    binary::{Binary, HEAD_BYTES, classify},
};
use crate::tools::{
    ToolCx, ToolOutput,
    edit::version::{MAX_REMEMBERED_BYTES, VersionHasher},
    image::{MAX_IMAGE_BYTES, load_image},
    numbered::{self, MAX_COLUMNS, thousands},
    util,
};

/// Gathers the lines a window shows while the lines go by in order.
struct Collector<'r> {
    window: &'r Window,
    raw: bool,
    kept: Vec<(u32, String)>,
    bytes: usize,
    /// Bytes of rows it may keep: [`MAX_BYTES`], or what a read of several
    /// files has left.
    budget: usize,
    /// The first wanted line left out for the byte budget.
    stopped: Option<u32>,
    cut: Vec<u32>,
    total: u32,
}

impl<'r> Collector<'r> {
    fn new(request: &'r Request) -> Self {
        Self {
            window: &request.window,
            raw: request.raw,
            kept: Vec::new(),
            bytes: 0,
            budget: request.budget,
            stopped: None,
            cut: Vec::new(),
            total: 0,
        }
    }

    fn wants(&self, line: u32) -> bool {
        match self.window {
            Window::Page { offset, limit } => line >= *offset && line - offset < *limit,
            Window::Ranges(spans) => spans.iter().any(|&(from, to)| (from..=to).contains(&line)),
        }
    }

    /// Whether lines after `line` can still be wanted (a streamed file
    /// stops collecting, though it goes on counting).
    fn done_after(&self, line: u32) -> bool {
        self.stopped.is_some()
            || match self.window {
                Window::Page { offset, limit } => line >= offset.saturating_add(*limit).saturating_sub(1),
                Window::Ranges(spans) => spans.iter().all(|&(_, to)| line >= to),
            }
    }

    fn push(&mut self, line: u32, text: &str) {
        self.total = line;
        if self.stopped.is_some() || !self.wants(line) {
            return;
        }
        let (shown, was_cut) = if self.raw { (text.into(), false) } else { util::truncate_chars(text, MAX_COLUMNS) };
        // Number, bar and newline: about eight bytes a row.
        let cost = shown.len() + 8;
        if self.bytes + cost > self.budget && !self.kept.is_empty() {
            self.stopped = Some(line);
            return;
        }
        self.bytes += cost;
        if was_cut {
            self.cut.push(line);
        }
        self.kept.push((line, shown.into_owned()));
    }

    /// The rows and the footer's opening (`lines 1–400 of 2,310`, then the
    /// next page); `Err` when the window holds no line of the text.
    fn finish(self, version: Option<&str>, notes: &[String]) -> Result<String, String> {
        let total = self.total;
        let mut parts = Vec::new();
        if total == 0 {
            parts.push("empty file".to_owned());
            parts.extend(version.map(str::to_owned));
            parts.extend(notes.iter().cloned());
            return Ok(parts.join(" · "));
        }
        let shown: BTreeSet<u32> = self.kept.iter().map(|(line, _)| *line).collect();
        if shown.is_empty() {
            return Err(match self.window {
                Window::Page { offset, .. } => {
                    format!("offset {} is past the end: the text has {} lines.", thousands(*offset as usize), thousands(total as usize))
                }
                Window::Ranges(_) => format!("Every range is past the end: the text has {} lines.", thousands(total as usize)),
            });
        }
        let body = if self.raw {
            self.kept.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join("\n")
        } else {
            let pad = numbered::width(*shown.last().unwrap_or(&1)).max(4);
            let mut out = String::new();
            let mut previous: Option<u32> = None;
            for (line, text) in &self.kept {
                if previous.is_some_and(|previous| *line > previous + 1) {
                    out.push_str(&format!("{:>pad$} ┆\n", "…"));
                }
                out.push_str(&numbered::row(*line, pad, text));
                out.push('\n');
                previous = Some(*line);
            }
            out.pop();
            out
        };
        parts.push(format!("lines {} of {}", numbered::spans(&shown), thousands(total as usize)));
        parts.extend(version.map(str::to_owned));
        match (self.window, self.stopped) {
            (Window::Page { .. }, Some(line)) => parts.push(format!("next: offset {} (page stopped at {} KB)", line, MAX_BYTES / 1000)),
            (Window::Page { .. }, None) => {
                let last = *shown.last().unwrap_or(&total);
                if last < total {
                    parts.push(format!("next: offset {}", last + 1));
                }
            }
            (Window::Ranges(_), Some(line)) => parts.push(format!("stopped at line {line} ({} KB per read)", MAX_BYTES / 1000)),
            (Window::Ranges(spans), None) => {
                let past: Vec<String> =
                    spans.iter().filter(|&&(from, _)| from > total).map(|&(from, to)| numbered::span(from, to)).collect();
                if !past.is_empty() {
                    parts.push(format!("past the end: {}", past.join(", ")));
                }
            }
        }
        match self.cut.as_slice() {
            [] => {}
            [one] => parts.push(format!("line {one} cut at {} characters (raw: true shows it whole)", thousands(MAX_COLUMNS))),
            many => parts.push(format!("{} lines cut at {} characters (raw: true shows them whole)", many.len(), thousands(MAX_COLUMNS))),
        }
        parts.extend(notes.iter().cloned());
        Ok(format!("{body}\n{}", parts.join(" · ")))
    }
}

fn head_of(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(HEAD_BYTES);
    std::fs::File::open(path)?.take(HEAD_BYTES as u64).read_to_end(&mut head)?;
    Ok(head)
}

const NOT_UTF8: &str = "not UTF-8: bad bytes show as �, and edit and write refuse this file";

pub(super) fn read(cx: &ToolCx, abs: &Path, display: &str, len: u64, request: &Request) -> ToolOutput {
    let head = match head_of(abs) {
        Ok(head) => head,
        Err(error) => return util::err(util::io_message(&error, display)),
    };
    let size = util::format_bytes(len as usize);
    match classify(&head) {
        Some(Binary::Image) => return image(abs, display, len),
        Some(Binary::Pdf) => {
            return util::ok(format!(
                "{display} is a PDF ({size}); read shows text only. Convert it first, e.g. `pdftotext -layout \"{display}\" out.txt` (poppler) in bash, then read out.txt."
            ));
        }
        Some(Binary::Utf16) => {
            return util::ok(format!(
                "{display} is UTF-16 text ({size}); read shows UTF-8 only. Convert a copy first, e.g. in PowerShell: Get-Content \"{display}\" | Set-Content -Encoding utf8 copy.txt"
            ));
        }
        Some(Binary::Other(kind)) => return util::ok(format!("{display}: {kind}, {size}. Not shown: it isn't text.")),
        None => {}
    }
    let key = util::canonical_key(abs);
    if len as usize <= MAX_REMEMBERED_BYTES {
        let bytes = match util::read_bytes(abs) {
            Ok(bytes) => bytes,
            Err(error) => return util::err(util::io_message(&error, display)),
        };
        let version = cx.snapshots.seen_for(cx.agent, &key, &bytes);
        let (text, notes) = match String::from_utf8(bytes) {
            Ok(raw) => (util::TextFile::decode(raw).text, Vec::new()),
            Err(error) => (util::normalize_to_lf(&String::from_utf8_lossy(error.as_bytes())).into_owned(), vec![NOT_UTF8.to_owned()]),
        };
        let mut collector = Collector::new(request);
        for (at, line) in util::split_lines(&text).into_iter().enumerate() {
            collector.push(at as u32 + 1, line);
        }
        return done(collector, Some(&version), &notes);
    }
    streamed(abs, display, request)
}

fn done(collector: Collector, version: Option<&str>, notes: &[String]) -> ToolOutput {
    match collector.finish(version, notes) {
        Ok(text) => util::ok(text),
        Err(message) => util::err(message),
    }
}

/// A large file, line by line: the window is kept, everything is hashed
/// and counted, nothing else is held.
fn streamed(abs: &Path, display: &str, request: &Request) -> ToolOutput {
    let file = match std::fs::File::open(abs) {
        Ok(file) => file,
        Err(error) => return util::err(util::io_message(&error, display)),
    };
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut hasher = VersionHasher::default();
    let mut collector = Collector::new(request);
    let mut buffer = Vec::new();
    let mut line = 0u32;
    let mut bad_utf8 = false;
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => return util::err(util::io_message(&error, display)),
        }
        hasher.update(&buffer);
        line += 1;
        if collector.done_after(line.saturating_sub(1)) && line > 1 {
            collector.total = line;
            continue;
        }
        let mut piece: &[u8] = &buffer;
        if line == 1 {
            piece = piece.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(piece);
        }
        let piece = piece.strip_suffix(b"\n").unwrap_or(piece);
        let piece = piece.strip_suffix(b"\r").unwrap_or(piece);
        let text = String::from_utf8_lossy(piece);
        bad_utf8 |= matches!(text, std::borrow::Cow::Owned(_));
        collector.push(line, &text);
    }
    let mut notes = vec![format!(
        "large file ({}), read in pieces; edits to it check their own expect lines only",
        util::format_bytes(std::fs::metadata(abs).map_or(0, |meta| meta.len() as usize))
    )];
    if bad_utf8 {
        notes.push(NOT_UTF8.to_owned());
    }
    let version = hasher.finish();
    done(collector, Some(&version), &notes)
}

/// An image, for models that see.
fn image(abs: &Path, display: &str, len: u64) -> ToolOutput {
    if len > MAX_IMAGE_BYTES {
        return util::err(format!(
            "{display} is an image of {}, above the {} an image may have.",
            util::format_bytes(len as usize),
            util::format_bytes(MAX_IMAGE_BYTES as usize)
        ));
    }
    match load_image(abs) {
        Ok(image) => {
            let text = format!(
                "{display}: {}×{} {}, {}{}",
                image.width,
                image.height,
                image.mime,
                util::format_bytes(len as usize),
                image.seen_at()
            );
            let mut output = util::ok(text);
            output.content.push(image.content());
            output
        }
        Err(error) => util::err(error),
    }
}

/// `artifact://<id>`: output a tool saved when its result was cut. Text
/// around an id copied from a footer (`artifact://bash-3;`, a trailing
/// `/` or `.log`, a `:10-20` line range) is dropped.
pub(super) fn artifact(cx: &ToolCx, id: &str, request: &Request) -> ToolOutput {
    let id = artifact_id(id);
    let valid = !id.is_empty() && !id.contains("..") && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        return util::err(format!(
            "artifact://{id} is not an artifact id. An id is what a cut output's footer names, letters, digits, `-`, `_` and `.` only, e.g. artifact://bash-3; read pages of it with `offset` and `limit`.{}",
            saved_ids(cx)
        ));
    }
    let path = super::artifact_path(cx.artifacts_dir, id);
    let bytes = match util::read_bytes(&path) {
        Ok(bytes) => bytes,
        Err(_) => {
            return util::err(format!("artifact://{id} doesn't exist; saved output belongs to the session that made it.{}", saved_ids(cx)));
        }
    };
    let text = util::normalize_to_lf(&String::from_utf8_lossy(&bytes)).into_owned();
    let mut collector = Collector::new(request);
    for (at, line) in util::split_lines(&text).into_iter().enumerate() {
        collector.push(at as u32 + 1, line);
    }
    done(collector, None, &[])
}

/// An id as the model may have copied it, cleaned.
fn artifact_id(raw: &str) -> &str {
    let mut id = raw.trim().trim_end_matches([';', ',', ')', '`', '\'', '"', '/', '\\']);
    // A line range (`:10-20`, `:raw`) as other tools write them.
    if let Some((head, _)) = id.split_once(':') {
        id = head;
    }
    let id = id.trim_end_matches('.');
    id.strip_suffix(".log").unwrap_or(id)
}

/// ` Saved here: artifact://a, …` for the newest few of this session's
/// artifacts; empty when there are none.
fn saved_ids(cx: &ToolCx) -> String {
    let mut saved: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(cx.artifacts_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".log")?.to_owned();
            Some((entry.metadata().and_then(|meta| meta.modified()).ok()?, id))
        })
        .collect();
    if saved.is_empty() {
        return String::new();
    }
    saved.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    let ids: Vec<String> = saved.iter().take(5).map(|(_, id)| format!("artifact://{id}")).collect();
    format!(" Saved here, newest first: {}.", ids.join(", "))
}
