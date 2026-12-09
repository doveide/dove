//! The files a condensed span read or changed, as the `<files>` block at
//! the end of a stored summary: a folded directory tree, each file marked
//! with how it was used, modified and recent files first when the list is
//! too long to show whole.

use std::collections::HashMap;

use dove_llm::{Content, Json, Message};

use crate::tools::{edit, files, read, write};

/// Files listed at most; the rest are counted. Thirty lines cost a few
/// hundred tokens and cover what a long session works on; beyond that the
/// list stops telling the model where to look.
const LISTED_FILES: usize = 30;
/// Opens the block (and the first line of it, the caption).
const OPEN: &str = "<files>";
const CLOSE: &str = "</files>";
pub(super) const CAPTION: &str = "Files the condensed work read or modified:";
/// Opens a branch summary that lists edits left behind on another branch.
const ABANDONED_CAPTION: &str = "The conversation was rewound past these edits. The files stay as that branch \
                                 left them on disk; read them again before relying on their earlier content.";
const ABANDONED_LIST_CAPTION: &str = "Files changed on the abandoned branch:";
/// Blocks earlier dove versions stored; removed (and read) like ours.
const LEGACY_BLOCKS: [(&str, &str, FileAccess); 2] =
    [("<read-files>", "</read-files>", FileAccess::Read), ("<modified-files>", "</modified-files>", FileAccess::Modified)];

/// How the condensed work used a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAccess {
    Read,
    Modified,
    ReadModified,
}

impl FileAccess {
    fn with(self, other: Self) -> Self {
        if self == other { self } else { Self::ReadModified }
    }

    fn modified(self) -> bool {
        !matches!(self, Self::Read)
    }

    fn marker(self) -> &'static str {
        match self {
            Self::Read => "(read)",
            Self::Modified => "(modified)",
            Self::ReadModified => "(read, modified)",
        }
    }

    fn from_marker(marker: &str) -> Option<Self> {
        [Self::Read, Self::Modified, Self::ReadModified].into_iter().find(|access| access.marker() == marker)
    }
}

/// `letters://…` (`artifact://`, `skill://`, `https://`): not a file. A
/// drive letter (`C:/`) is not a scheme.
fn has_scheme(path: &str) -> bool {
    path.split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}

/// One spelling per file: `/` separators, no leading `./`.
fn normalize(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || has_scheme(raw) {
        return None;
    }
    let mut path = raw.replace('\\', "/");
    while let Some(rest) = path.strip_prefix("./") {
        path = rest.to_owned();
    }
    (!path.is_empty() && path != ".").then_some(path)
}

/// The paths one tool call touched, and how.
fn call_paths(name: &str, arguments: &Json) -> Vec<(String, FileAccess)> {
    let found: Vec<(String, FileAccess)> = match name {
        "read" => read::paths_of(arguments).into_iter().map(|path| (path, FileAccess::Read)).collect(),
        "write" => write::paths(arguments).into_iter().map(|raw| (raw.to_owned(), FileAccess::Modified)).collect(),
        "edit" => edit::touched_paths(arguments).into_iter().map(|path| (path, FileAccess::Modified)).collect(),
        _ => Vec::new(),
    };
    found.into_iter().filter_map(|(path, access)| Some((normalize(&path)?, access))).collect()
}

/// The files `messages`' tool calls touched, most recently touched first.
pub(super) fn collect<'a>(messages: impl Iterator<Item = &'a Message>) -> Vec<(String, FileAccess)> {
    let mut found: Vec<(String, FileAccess, usize)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut clock = 0usize;
    for message in messages {
        let Message::Assistant(reply) = message else { continue };
        for block in &reply.content {
            let Content::ToolCall { name, arguments, .. } = block else { continue };
            for (path, access) in call_paths(name, arguments) {
                clock += 1;
                match index.get(&path) {
                    Some(&at) => {
                        found[at].1 = found[at].1.with(access);
                        found[at].2 = clock;
                    }
                    None => {
                        index.insert(path.clone(), found.len());
                        found.push((path, access, clock));
                    }
                }
            }
        }
    }
    found.sort_by_key(|(_, _, at)| std::cmp::Reverse(*at));
    found.into_iter().map(|(path, access, _)| (path, access)).collect()
}

/// What a branch the conversation leaves behind changed on disk, as the
/// summary of a `branch_summary` entry: the files its tool calls created,
/// changed, moved or deleted, which stay so although the conversation no
/// longer shows those edits. `None` when it changed none.
pub(crate) fn abandoned_edits<'a>(messages: impl Iterator<Item = &'a Message>) -> Option<String> {
    let changed: Vec<(String, FileAccess)> = collect(messages).into_iter().filter(|(_, access)| access.modified()).collect();
    (!changed.is_empty()).then(|| format!("{ABANDONED_CAPTION}\n\n{}", block(&changed, ABANDONED_LIST_CAPTION)))
}

/// `older` (from an earlier summary) below `files`; a file in both keeps
/// its place in `files` with both kinds of use.
pub(super) fn merge_older(files: &mut Vec<(String, FileAccess)>, older: Vec<(String, FileAccess)>) {
    for (path, access) in older {
        match files.iter_mut().find(|(known, _)| *known == path) {
            Some((_, known)) => *known = known.with(access),
            None => files.push((path, access)),
        }
    }
}

/// The `<files>` block for `files` (most recently touched first); empty
/// when there are none.
pub(crate) fn files_block(files: &[(String, FileAccess)]) -> String {
    if files.is_empty() { String::new() } else { block(files, CAPTION) }
}

/// Modified files are listed before read-only ones when not all fit; the
/// listed ones are shown as a tree, by path.
fn block(files: &[(String, FileAccess)], caption: &str) -> String {
    let mut chosen: Vec<&(String, FileAccess)> = files.iter().filter(|(_, access)| access.modified()).collect();
    chosen.extend(files.iter().filter(|(_, access)| !access.modified()));
    let left_out = chosen.len().saturating_sub(LISTED_FILES);
    chosen.truncate(LISTED_FILES);
    chosen.sort_by(|a, b| a.0.cmp(&b.0));
    let paths: Vec<&str> = chosen.iter().map(|(path, _)| path.as_str()).collect();
    let mut lines = vec![OPEN.to_owned(), caption.to_owned()];
    lines.push(files::tree(&paths, |index| chosen[index].1.marker()));
    if left_out > 0 {
        lines.push(format!("(and {left_out} more)"));
    }
    lines.push(CLOSE.to_owned());
    lines.join("\n")
}

/// The spans of every file block in `text`, ours and the legacy ones, with
/// the access a legacy block implies.
fn block_spans(text: &str) -> Vec<(usize, usize, usize, usize, Option<FileAccess>)> {
    let mut spans = Vec::new();
    let kinds = std::iter::once((OPEN, CLOSE, None)).chain(LEGACY_BLOCKS.iter().map(|&(open, close, access)| (open, close, Some(access))));
    for (open, close, access) in kinds {
        let mut from = 0;
        while let Some(start) = text[from..].find(open).map(|at| at + from) {
            let inner = start + open.len();
            let Some(end) = text[inner..].find(close).map(|at| at + inner) else { break };
            spans.push((start, inner, end, end + close.len(), access));
            from = end + close.len();
        }
    }
    spans.sort_by_key(|span| span.0);
    spans
}

/// `text` without its file blocks.
pub(super) fn strip_blocks(text: &str) -> String {
    let spans = block_spans(text);
    if spans.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, _, _, end, _) in spans {
        if start < at {
            continue;
        }
        let before = text[at..start].trim_end();
        if !before.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(if out.is_empty() { before } else { before.trim_start() });
        }
        at = end;
    }
    let rest = text[at..].trim();
    if !rest.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(rest);
    }
    out
}

/// The files listed by the blocks in `text`, in their order.
pub(super) fn parse_blocks(text: &str) -> Vec<(String, FileAccess)> {
    let mut files: Vec<(String, FileAccess)> = Vec::new();
    let mut add = |path: String, access: FileAccess| match files.iter_mut().find(|(known, _)| *known == path) {
        Some((_, known)) => *known = known.with(access),
        None => files.push((path, access)),
    };
    for (_, inner, end, _, legacy) in block_spans(text) {
        let body = &text[inner..end];
        match legacy {
            Some(access) => {
                for line in body.lines() {
                    let line = line.trim().trim_start_matches("- ").trim();
                    if let Some(path) = normalize(line) {
                        add(path, access);
                    }
                }
            }
            None => {
                // The tree: directories end in `/`, two spaces per level.
                let mut dirs: Vec<&str> = Vec::new();
                for line in body.lines() {
                    let entry = line.trim_start_matches(' ');
                    let depth = (line.len() - entry.len()) / 2;
                    let entry = entry.trim_end();
                    if entry.is_empty() || entry == CAPTION {
                        continue;
                    }
                    if let Some(dir) = entry.strip_suffix('/') {
                        dirs.truncate(depth);
                        dirs.push(if dir.is_empty() { "" } else { dir });
                        continue;
                    }
                    let Some((name, access)) = entry
                        .rsplit_once(" (")
                        .and_then(|(name, marker)| FileAccess::from_marker(&format!("({marker}")).map(|access| (name, access)))
                    else {
                        continue;
                    };
                    let parents = &dirs[..depth.min(dirs.len())];
                    let path = if parents.is_empty() { name.to_owned() } else { format!("{}/{name}", parents.join("/")) };
                    add(path, access);
                }
            }
        }
    }
    files
}
