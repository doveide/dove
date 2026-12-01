//! `files`: find files by path pattern, listed as a tree.

use std::{
    fmt::Write as _,
    path::Path,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{
    Tier, Tool, ToolCx, ToolOutput, ToolTier,
    scan::{self, Ended, Patterns, Walk},
    util,
};

const DESCRIPTION: &str = "Find files by path. `patterns` are gitignore-style globs matched against \
paths relative to the project: `*.rs` matches at any depth, `src/**/*.ts` only under src, `docs/` \
everything in that folder. Lists the matching files sorted, as an indented tree with folders ending \
in `/`. Hidden and git-ignored files are left out unless `hidden`/`ignored` is true. When the footer \
offers a cursor, pass it with the same arguments for the next page.\n\
Example: {\"patterns\": [\"*.toml\", \"docs/**/*.md\"]}";

/// Files per page unless `limit` says otherwise: tree rows average under
/// 30 bytes, so 250 of them are about 7 KB (under 2,000 tokens), enough to
/// show a typical package or crate whole without paging.
const DEFAULT_LIMIT: usize = 250;
/// Most files one page may ask for: about 30 KiB of tree, within the
/// inline result budget.
const MAX_LIMIT: usize = 1000;
/// How long the walk may take: a cold walk of a large repository (a few
/// hundred thousand entries) finishes in a few seconds even on Windows'
/// slower directory reads; one past 8 s is crossing far more of the disk
/// than the model asked about.
const BUDGET: Duration = Duration::from_secs(8);

pub struct FilesTool {
    budget: Duration,
}

impl Default for FilesTool {
    fn default() -> Self {
        Self { budget: BUDGET }
    }
}

#[cfg(test)]
impl FilesTool {
    pub fn with_budget(budget: Duration) -> Self {
        Self { budget }
    }
}

impl Tool for FilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "files".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "patterns": { "type": "array", "items": { "type": "string" }, "description": "Globs; a file matching any of them is listed" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Folders to look in (default: the project)" },
                    "hidden": { "type": "boolean", "description": "Include dot files and folders (default false)" },
                    "ignored": { "type": "boolean", "description": "Include files .gitignore excludes (default false)" },
                    "limit": { "type": "integer", "description": "Files per page (default 250, at most 1000)" },
                    "cursor": { "type": "string", "description": "The previous page's cursor, to continue" }
                },
                "required": ["patterns"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        match self.list(&args, cx) {
            Ok(text) => util::ok(text),
            Err(message) => util::err(message),
        }
    }
}

impl FilesTool {
    fn list(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let patterns = scan::list_arg(args, "patterns").ok_or("`patterns` is required: globs such as \"*.rs\" or \"src/**/*.ts\".")?;
        let hidden = util::bool_arg(args, "hidden").unwrap_or(false);
        let ignored = util::bool_arg(args, "ignored").unwrap_or(false);
        let limit = scan::count_arg(args, "limit", DEFAULT_LIMIT, 1, MAX_LIMIT);
        let selector = Patterns::new(cx.cwd, &patterns, "patterns")?;
        let fingerprint = scan::fingerprint(&json!(["files", patterns, scan::list_arg(args, "paths"), hidden, ignored]));
        let cursor = util::str_arg(args, "cursor")
            .filter(|cursor| !cursor.trim().is_empty())
            .map(|cursor| scan::decode_cursor(cursor, fingerprint, "files"))
            .transpose()?;

        let roots = scan::roots(args, cx.cwd);
        if roots.found.is_empty() {
            return Err(format!("Nowhere to look: {} not found.", roots.missing.join(", ")));
        }
        let found: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
        let visit = |path: &Path| {
            let names = scan::names(cx.cwd, &roots.found, path);
            if selector.selects(&names.matched, false) {
                let key = scan::order_key(&names.shown);
                found.lock().unwrap_or_else(PoisonError::into_inner).push((key, names.shown));
            }
        };
        let walk = Walk { cwd: cx.cwd, roots: &roots.found, hidden, ignored, exclude: None, budget: self.budget, abort: cx.abort };
        let ended = walk.run(&visit);
        if ended == Ended::Aborted {
            return Err("The listing was cancelled.".to_owned());
        }
        let mut found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
        found.sort();

        let mut notes = Vec::new();
        if !roots.missing.is_empty() {
            notes.push(format!("Not found: {}.", roots.missing.join(", ")));
        }
        if ended == Ended::OutOfTime {
            notes.push(format!(
                "Partial listing: the walk stopped after {}, so files it had not reached yet are missing. Narrow `paths` to the folders that matter.",
                scan::seconds(self.budget)
            ));
        }
        if found.is_empty() {
            let mut out = format!("No files match {} in {}.", patterns.join(", "), scan::describe_scope(args));
            for note in &notes {
                let _ = write!(out, "\n{note}");
            }
            return Ok(out);
        }

        let keys: Vec<(String, &str)> = found.iter().map(|(key, shown)| (key.clone(), shown.as_str())).collect();
        let (start, _) = scan::resume_at(&keys, cursor.as_ref());
        let end = (start + limit).min(found.len());
        let page: Vec<&str> = found[start..end].iter().map(|(_, shown)| shown.as_str()).collect();
        let next = found.get(end).map(|(_, shown)| scan::encode_cursor(fingerprint, &scan::Cursor { path: shown.clone(), skip: 0 }));

        let mut out = if page.is_empty() { "No more files past this cursor.".to_owned() } else { tree(&page, |_| "") };
        out.push('\n');
        for note in &notes {
            let _ = write!(out, "\n{note}");
        }
        let mut footer = vec![scan::plural(found.len(), "file", "files")];
        if !page.is_empty() {
            footer.extend(scan::page_segments(start + 1, end, found.len(), next));
        }
        let _ = write!(out, "\n{}", footer.join(" · "));
        Ok(out)
    }
}

/// Sorted paths as an indented tree: each folder once, ending in `/`, its
/// entries two spaces further in, each file followed by `note(index)` when
/// that is not empty. A page that starts inside a folder names the folders
/// above its first file again. Compaction's `<files>` block uses it too.
pub(crate) fn tree(paths: &[&str], note: impl Fn(usize) -> &'static str) -> String {
    let mut out = String::new();
    let mut open: Vec<&str> = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let parts: Vec<&str> = path.split('/').collect();
        let (name, folders) = parts.split_last().expect("split yields at least one part");
        let kept = open.iter().zip(folders).take_while(|(a, b)| a == b).count();
        open.truncate(kept);
        for folder in &folders[kept..] {
            let _ = writeln!(out, "{}{folder}/", "  ".repeat(open.len()));
            open.push(folder);
        }
        let indent = "  ".repeat(open.len());
        match note(index) {
            "" => _ = writeln!(out, "{indent}{name}"),
            note => _ = writeln!(out, "{indent}{name} {note}"),
        }
    }
    out.pop();
    out
}

#[cfg(test)]
mod tests;
