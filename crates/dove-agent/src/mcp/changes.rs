//! The project files an MCP tool call changes. dove can't see what a server
//! does, so the files a call names ([`mcp_paths`]) are read before it runs
//! and again after it: each one it changed is the call's edit, reported as
//! the `edit` tool reports one (its text before and after; a removed file's
//! after is empty), so the Changes card, Review and Undo know it.

use std::path::{Path, PathBuf};

use dove_agent_model::Diff;
use serde_json::{Map, Value};

use crate::{
    permissions::request::mcp_paths,
    tools::{ToolCx, edit::version::MAX_REMEMBERED_BYTES, util},
};

/// The project files a call names, each with its text before the call
/// (`None`: it wasn't there).
pub(crate) struct Watched {
    files: Vec<(PathBuf, Option<String>)>,
}

impl Watched {
    /// Read the text files inside the project that `args` names. A folder,
    /// a file that isn't text or one too big to remember is left out: its
    /// change can't be put back.
    pub(crate) fn before(args: &Map<String, Value>, cx: &ToolCx) -> Self {
        let root = util::canonical_key(cx.cwd);
        let mut files: Vec<(PathBuf, Option<String>)> = Vec::new();
        for raw in mcp_paths(args) {
            let resolved = cx.resolve(raw);
            let key = util::canonical_key(&resolved);
            if !dove_os::paths::within(&root, &key) || dove_os::paths::same_path(&root, &key) {
                continue;
            }
            // As the project names it, however the call spelled it (through
            // a link to the project, `/private/tmp` for `/tmp`).
            let path = key.strip_prefix(&root).map_or(resolved, |rest| cx.cwd.join(rest));
            if files.iter().any(|(known, _)| dove_os::paths::same_path(known, &path)) {
                continue;
            }
            match read(&path) {
                Read::Text(text) => files.push((path, Some(text))),
                Read::Missing => files.push((path, None)),
                Read::Other => {}
            }
        }
        Self { files }
    }

    /// The files the call changed, from their text before it to now.
    pub(crate) fn changes(self) -> Vec<Diff> {
        self.files
            .into_iter()
            .filter_map(|(path, before)| {
                let now = match read(&path) {
                    Read::Text(text) => Some(text),
                    Read::Missing => None,
                    Read::Other => return None,
                };
                if now == before {
                    return None;
                }
                let new_text = now.unwrap_or_default();
                Some(Diff { path, old_text: before, new_text })
            })
            .collect()
    }
}

enum Read {
    /// Its text as `edit` sees it: without a BOM, with LF line endings.
    Text(String),
    Missing,
    /// A folder, a file that isn't text, one too big, or one that can't be read.
    Other,
}

fn read(path: &Path) -> Read {
    match std::fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Read::Missing,
        Ok(meta) if meta.is_file() && meta.len() <= MAX_REMEMBERED_BYTES as u64 => {
            match util::read_bytes(path).ok().and_then(|bytes| String::from_utf8(bytes).ok()) {
                Some(text) => Read::Text(util::TextFile::decode(text).text),
                None => Read::Other,
            }
        }
        _ => Read::Other,
    }
}
