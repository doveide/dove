//! `edit`: change files by exact text (`replace`), by numbered lines of a
//! version read (`lines`), by unified diff (`diff`), by named block
//! (`block`), or delete and move them (`file`). Every change of a call is
//! worked out in memory first ([`stage`]) and then written all or nothing
//! ([`commit`]).

mod args;
mod block;
mod commit;
pub mod diff;
mod display;
mod outcome;
mod render;
mod replace;
mod stage;
pub(crate) mod udiff;
pub mod version;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use dove_agent_model::{Diff, ToolCard};
use dove_llm::{Json, ToolSpec};
use serde_json::json;

pub(crate) use commit::with_path_locks;
pub use display::{card_from_args, introduced_text, replaced_text, touched_paths};
pub use version::{EditStore, file_version};

use self::{
    commit::{After, Change},
    stage::Outcome,
};
use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, numbered, util};

pub const NAME: &str = "edit";

/// `tools.editMode`: which format the description leads with. Every format
/// is accepted whatever the mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditMode {
    /// `lines` for frontier models, `replace` for the rest.
    #[default]
    Auto,
    Replace,
    Lines,
}

impl EditMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "replace" => Some(Self::Replace),
            "lines" => Some(Self::Lines),
            _ => None,
        }
    }

    /// The format to lead with for the model `model_id` (`None`: unknown).
    pub fn lead_for(self, model_id: Option<&str>) -> Lead {
        match self {
            Self::Replace => Lead::Replace,
            Self::Lines => Lead::Lines,
            Self::Auto if model_id.is_some_and(is_frontier) => Lead::Lines,
            Self::Auto => Lead::Replace,
        }
    }
}

/// Models that count line numbers and copy versions reliably: the large
/// Claude, GPT-5/o-series, Gemini Pro and Grok 4 families. Their small
/// variants and every other model (DeepSeek, Kimi, Qwen, GLM, local models)
/// lead with `replace`, which every model has been trained on.
fn is_frontier(model_id: &str) -> bool {
    let id = model_id.to_ascii_lowercase();
    let small = ["mini", "nano", "lite", "haiku", "flash", "small"];
    if small.iter().any(|word| id.contains(word)) {
        return false;
    }
    let families = ["claude-opus", "claude-sonnet", "opus-4", "sonnet-4", "gpt-5", "o3", "o4", "gemini-2.5-pro", "gemini-3", "grok-4"];
    families.iter().any(|family| id.contains(family))
}

/// The format a description leads with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lead {
    #[default]
    Replace,
    Lines,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EditTool {
    mode: EditMode,
    lead: Lead,
}

impl EditTool {
    /// A tool that always leads with `lead`.
    pub fn new(lead: Lead) -> Self {
        let mode = match lead {
            Lead::Replace => EditMode::Replace,
            Lead::Lines => EditMode::Lines,
        };
        Self { mode, lead }
    }

    /// A tool for `tools.editMode`; `auto` settles once the model is known
    /// ([`Tool::for_model`]).
    pub fn with_mode(mode: EditMode) -> Self {
        Self { mode, lead: mode.lead_for(None) }
    }
}

const OPENING: &str = "\
Change files. `kind` picks the format; several files go in one call as `files: [{kind, path, …}, …]`. Every change of a call lands or none does: when one can't apply, nothing is written, and the result lists the ones that would apply (with their lines) and why the others can't. Each result shows the changed lines and the file's new version. Make every edit a fix needs in the same step.";

const REPLACE: &str = "\
replace: swap exact text. `edits`: [{old, new, all?}]. Each `old` must occur once in the file (or set `all: true`); copy it from the file with enough lines to be unique. If only indentation differs, the match still counts and `new` is re-indented.
{\"kind\": \"replace\", \"path\": \"src/app.py\", \"edits\": [{\"old\": \"    retries = 3\\n\", \"new\": \"    retries = 5\\n\"}]}";

const LINES: &str = "\
lines: replace numbered lines of the version you read. `version` from the read; `changes`: [{from, to, expect, text}]: lines from–to become `text`, `expect` is [line from, line to] as you read them. Insert with to = from - 1; delete with text \"\". All numbers refer to that version, so changes in one call never shift each other.
{\"kind\": \"lines\", \"path\": \"src/app.py\", \"version\": \"v3K7Q9A\", \"changes\": [{\"from\": 12, \"to\": 13, \"expect\": [\"def load(path):\", \"    return open(path)\"], \"text\": \"def load(path):\\n    return open(path, encoding='utf-8')\"}]}";

const DIFF: &str = "\
diff: a unified diff in `diff`, placed by its unchanged and `-` lines; @@ numbers are only hints. `path` is needed only without ---/+++ headers.
{\"kind\": \"diff\", \"diff\": \"--- a/src/app.py\\n+++ b/src/app.py\\n@@ -12,2 +12,2 @@\\n def load(path):\\n-    return open(path)\\n+    return open(path, encoding='utf-8')\\n\"}";

const BLOCK: &str = "\
block: a whole function, method, class or struct by name. `symbol` (Type::method when the name alone is ambiguous), `version`, `op`: replace | delete | insert_before | insert_after, `text`. replace keeps the doc comment above the block.
{\"kind\": \"block\", \"path\": \"src/app.py\", \"version\": \"v3K7Q9A\", \"symbol\": \"load\", \"op\": \"replace\", \"text\": \"def load(path):\\n    return open(path, encoding='utf-8')\\n\"}";

const FILE: &str = "\
file: `op`: delete, or move with `to` (never replaces an existing file). Moving code between files is a block delete plus a block insert in one call.
{\"kind\": \"file\", \"path\": \"old/name.py\", \"op\": \"move\", \"to\": \"new/name.py\"}";

const MISTAKE_REPLACE: &str = "\
Most common mistake: an `old` that isn't in the file because it was typed from memory. Copy it from your latest read, indentation included.";

const MISTAKE_LINES: &str = "\
Most common mistake: numbers from an old read. After an edit, take numbers and version from its result, which shows the new numbering.";

impl EditTool {
    /// The formats, the lead one first and with its example; the others
    /// in a line each.
    fn description(&self) -> String {
        let parts: [&str; 5] = match self.lead {
            Lead::Replace => [REPLACE, LINES, DIFF, BLOCK, FILE],
            Lead::Lines => [LINES, REPLACE, DIFF, BLOCK, FILE],
        };
        let mistake = match self.lead {
            Lead::Replace => MISTAKE_REPLACE,
            Lead::Lines => MISTAKE_LINES,
        };
        let rest: Vec<&str> = parts[1..].iter().map(|part| part.lines().next().unwrap_or(part)).collect();
        format!("{OPENING}\n\n{}\n\n{}\n\n{mistake}", parts[0], rest.join("\n"))
    }

    fn parameters(&self) -> Json {
        let entry = json!({
            "kind": { "type": "string", "enum": ["replace", "lines", "diff", "block", "file"] },
            "path": { "type": "string", "description": "The file." },
            "edits": {
                "type": "array",
                "description": "replace: text swaps, applied in order.",
                "items": {
                    "type": "object",
                    "properties": {
                        "old": { "type": "string", "description": "Exact text now in the file." },
                        "new": { "type": "string", "description": "Text to put in its place." },
                        "all": { "type": "boolean", "description": "Replace every occurrence." }
                    },
                    "required": ["old", "new"]
                }
            },
            "version": { "type": "string", "description": "lines, block: the version your read ended with." },
            "changes": {
                "type": "array",
                "description": "lines: line ranges of that version and their new text.",
                "items": {
                    "type": "object",
                    "properties": {
                        "from": { "type": "integer", "minimum": 1 },
                        "to": { "type": "integer", "minimum": 0, "description": "Last line replaced; from - 1 inserts." },
                        "expect": { "type": "array", "items": { "type": "string" }, "description": "[line from, line to] as read." },
                        "text": { "type": "string", "description": "The new lines; \"\" deletes." }
                    },
                    "required": ["from", "to", "expect", "text"]
                }
            },
            "diff": { "type": "string", "description": "diff: a unified diff." },
            "symbol": { "type": "string", "description": "block: the name of a function, method, class or struct." },
            "line": { "type": "integer", "description": "block: the line it starts on, to pick among same-named blocks." },
            "op": { "type": "string", "enum": ["replace", "delete", "insert_before", "insert_after", "move"], "description": "block: what to do with it; file: delete or move." },
            "text": { "type": "string", "description": "block: the new text." },
            "to": { "type": "string", "description": "file move: the new path." }
        });
        let mut top = entry;
        top.as_object_mut().expect("an object").insert(
            "files".into(),
            json!({
                "type": "array",
                "description": "Changes to several files, all or nothing; each item has the fields above.",
                "items": { "type": "object" }
            }),
        );
        json!({ "type": "object", "properties": top })
    }
}

impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: NAME.into(), description: self.description(), parameters: self.parameters(), strict: false }
    }

    fn for_model(&self, model_id: Option<&str>) -> Option<std::sync::Arc<dyn Tool>> {
        (self.mode == EditMode::Auto)
            .then(|| std::sync::Arc::new(Self { mode: self.mode, lead: self.mode.lead_for(model_id) }) as std::sync::Arc<dyn Tool>)
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Write, override_reason: None }
    }

    /// Edits of different files run at once. A diff may name its files in
    /// its headers only: it runs alone.
    fn concurrency(&self, args: &Json) -> Concurrency {
        let entries: Vec<&Json> = match args.get("files").and_then(Json::as_array) {
            Some(files) => files.iter().collect(),
            None => vec![args],
        };
        let mut paths = Vec::new();
        for entry in entries {
            let path = entry.get("path").and_then(Json::as_str).map(str::trim).filter(|path| !path.is_empty());
            let diff = entry.get("kind").and_then(Json::as_str) == Some("diff") || entry.get("diff").is_some();
            let is_move = entry.get("op").and_then(Json::as_str).map(str::trim) == Some("move");
            match path {
                Some(path) if !diff => {
                    paths.push(path.to_owned());
                    if is_move && let Some(to) = entry.get("to").and_then(Json::as_str).map(str::trim).filter(|to| !to.is_empty()) {
                        paths.push(to.to_owned());
                    }
                }
                _ => return Concurrency::Exclusive,
            }
        }
        Concurrency::files(paths)
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let multi = args.get("files").is_some();
        let refused = |failure: outcome::Failure| {
            let message = if multi { format!("No file was changed. {}", failure.message) } else { failure.message };
            let mut output = util::err(message);
            output.details.error_kind = Some(failure.kind);
            output
        };
        let mut entries = match args::parse(&args) {
            Ok(entries) => entries,
            Err(failure) => return refused(failure),
        };
        if !cx.owns.is_empty()
            && let Err(message) = check_entries_ownership(cx, &entries)
        {
            return refused(outcome::Failure::new(outcome::kind::OWNERSHIP, message));
        }
        // A replacement whose `old` is its `new` changes nothing: skipped,
        // and said so, rather than failing the call.
        let same = args::drop_no_ops(&mut entries);
        let same_note = match same {
            0 => None,
            1 => Some("Note: one replacement had the same `old` and `new`, so it changed nothing.".to_owned()),
            n => Some(format!("Note: {n} replacements had the same `old` and `new`, so they changed nothing.")),
        };
        if entries.is_empty() {
            return util::ok("Nothing changed: `old` and `new` are the same, so the file is as it was.");
        }
        let staged = match stage::stage(cx, &entries) {
            Ok(staged) => staged,
            // One change that leaves its file as it is: nothing to do.
            Err(failure) if failure.kind == outcome::kind::NO_CHANGE && entries.len() == 1 && !multi => {
                return util::ok(format!("Nothing changed: {}", failure.message));
            }
            Err(failure) => return refused(failure),
        };
        if !cx.owns.is_empty() {
            for file in &staged {
                if let Err(message) = cx.check_owns(&file.abs) {
                    return refused(outcome::Failure::new(outcome::kind::OWNERSHIP, message));
                }
                if let Outcome::Move { abs, .. } = &file.outcome
                    && let Err(message) = cx.check_owns(abs)
                {
                    return refused(outcome::Failure::new(outcome::kind::OWNERSHIP, message));
                }
            }
        }
        if let Some(check) = cx.commit_check {
            let previews = previews_of(&staged);
            if let Err(message) = check(&previews) {
                return refused(outcome::Failure::new(outcome::kind::TEAM_OVERLAP, message));
            }
        }
        let changes: Vec<Change> = staged
            .iter()
            .map(|file| Change {
                target: file.abs.clone(),
                display: file.display.clone(),
                before: file.before.clone(),
                after: match &file.outcome {
                    Outcome::Write { bytes, .. } => After::Write(bytes.clone()),
                    Outcome::Delete => After::Delete,
                    Outcome::Move { abs, display, bytes, .. } => {
                        After::Move { dest: abs.clone(), display: display.clone(), content: bytes.clone() }
                    }
                },
            })
            .collect();
        if let Err(message) = commit::commit(&changes) {
            return refused(outcome::Failure::new(outcome::kind::WRITE_FAILED, message));
        }
        let mut output = report(cx, staged);
        if let (Some(note), Some(dove_llm::Content::Text { text, .. })) = (same_note, output.content.first_mut()) {
            text.push('\n');
            text.push_str(&note);
        }
        output
    }
}

/// Check every target path in parsed edit entries against `cx.owns` before staging/reading disk.
fn check_entries_ownership(cx: &ToolCx, entries: &[args::Entry]) -> Result<(), String> {
    for entry in entries {
        if let Some(path) = entry.path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            cx.check_owns(&cx.resolve(path))?;
        }
        match &entry.kind {
            args::Kind::Move { to } => {
                if !to.trim().is_empty() {
                    cx.check_owns(&cx.resolve(to))?;
                }
            }
            args::Kind::Diff(text) => {
                if let Ok(files) = udiff::parse(text, entry.path.as_deref()) {
                    for file in files {
                        if let Some(old) = file.old_path.as_deref().filter(|p| !p.trim().is_empty()) {
                            cx.check_owns(&cx.resolve(old))?;
                        }
                        if let Some(new) = file.new_path.as_deref().filter(|p| !p.trim().is_empty()) {
                            cx.check_owns(&cx.resolve(new))?;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The result of a written call: per file, what happened, its new version
/// and the changed lines.
fn report(cx: &ToolCx, staged: Vec<stage::Staged>) -> ToolOutput {
    let mut sections = Vec::new();
    let mut diffs = Vec::new();
    let mut card: Option<ToolCard> = None;
    let mut locations = Vec::new();
    for file in staged {
        let old_version = file.old_version.clone().unwrap_or_default();
        let old_text = file.old_text.clone();
        let (section, diff) = match &file.outcome {
            Outcome::Delete => {
                locations.push(file.abs.clone());
                (
                    format!("Deleted {} (was {old_version}).", file.display),
                    Diff { path: file.abs.clone(), old_text, new_text: String::new() },
                )
            }
            Outcome::Write { text, bytes } => {
                let version = file_version(bytes);
                cx.snapshots.remember_for(cx.agent, &file.key, &version, text);
                let preview = render::preview(old_text.as_deref().unwrap_or(""), text);
                let head = match &file.old_version {
                    None => format!("Created {}: {} lines · {version}", file.display, numbered::thousands(util::split_lines(text).len())),
                    Some(old) => format!("{} · {old} → {version} · changed {}", file.display, spans(&preview.changed)),
                };
                let mut section = format!("{head}\n{}", preview.body);
                for note in &file.notes {
                    section.push_str(&format!("\nNote: {note}"));
                }
                if let Some((note, found)) = diagnostics_after_edit(cx, &file.abs, old_text.as_deref(), text, &preview.changed) {
                    section.push_str(&format!("\n{note}"));
                    card.get_or_insert(found);
                }
                locations.push(file.abs.clone());
                (section, Diff { path: file.abs.clone(), old_text, new_text: text.clone() })
            }
            Outcome::Move { abs, key, display, text, bytes } => {
                let version = file_version(bytes);
                let mut section = format!("Moved {} → {display} · {version}", file.display);
                if let Some(text) = text {
                    cx.snapshots.remember_for(cx.agent, key, &version, text);
                    if old_text.as_deref() != Some(text.as_str()) {
                        let preview = render::preview(old_text.as_deref().unwrap_or(""), text);
                        section.push_str(&format!(" · changed {}\n{}", spans(&preview.changed), preview.body));
                    }
                }
                for note in &file.notes {
                    section.push_str(&format!("\nNote: {note}"));
                }
                locations.push(abs.clone());
                diffs.push(Diff { path: file.abs.clone(), old_text: old_text.clone(), new_text: String::new() });
                (section, Diff { path: abs.clone(), old_text: None, new_text: text.clone().unwrap_or_default() })
            }
        };
        sections.push(section);
        diffs.push(diff);
    }
    let mut output = util::ok(sections.join("\n\n"));
    let mut diffs = diffs.into_iter();
    output.details.diff = diffs.next();
    output.details.more_diffs = diffs.collect();
    output.details.locations = locations;
    output.details.card = card;
    output
}

fn spans(changed: &[(u32, u32)]) -> String {
    if changed.is_empty() {
        return "nothing".into();
    }
    changed.iter().map(|&(first, last)| numbered::span(first, last)).collect::<Vec<_>>().join(", ")
}

/// A file's content before or after a planned change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewContent {
    /// The file does not exist (or the call deletes / moves it away).
    Absent,
    /// Binary or non-UTF-8 bytes, known by xxh64 hash.
    Opaque(u64),
    /// Unpreviewable mutation (such as an in-place shell command).
    Unknown,
    /// UTF-8 text without BOM, LF line endings.
    Text(String),
}

impl PreviewContent {
    /// Classify raw file bytes the same way `FileText::new` and `TextFile::decode`
    /// do: valid UTF-8 without NUL becomes normalized LF text without BOM;
    /// binary bytes become `Opaque(xxh64)`.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        if !bytes.contains(&0)
            && let Ok(raw) = std::str::from_utf8(bytes)
        {
            return Self::Text(util::TextFile::decode(raw.to_owned()).text);
        }
        Self::Opaque(xxhash_rust::xxh64::xxh64(bytes, 0))
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text.as_str()),
            _ => None,
        }
    }

    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    pub fn as_version(&self) -> crate::team::state::Version<'_> {
        match self {
            Self::Absent => crate::team::state::Version::Absent,
            Self::Opaque(hash) => crate::team::state::Version::Opaque(*hash),
            Self::Unknown => crate::team::state::Version::Unknown,
            Self::Text(text) => crate::team::state::Version::Text(text.as_str()),
        }
    }
}

/// What a call would make of one file, worked out without writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    /// The file, absolute.
    pub path: PathBuf,
    /// Its content now.
    pub current: PreviewContent,
    /// Its content after the call.
    pub planned: PreviewContent,
}

fn previews_of(staged: &[stage::Staged]) -> Vec<Preview> {
    let mut previews = Vec::new();
    for file in staged {
        let current = file.before.as_deref().map_or(PreviewContent::Absent, PreviewContent::from_bytes);
        match &file.outcome {
            Outcome::Write { bytes, .. } => {
                previews.push(Preview { path: file.abs.clone(), current, planned: PreviewContent::from_bytes(bytes) });
            }
            Outcome::Delete => {
                previews.push(Preview { path: file.abs.clone(), current, planned: PreviewContent::Absent });
            }
            Outcome::Move { abs, bytes, .. } => {
                previews.push(Preview { path: file.abs.clone(), current, planned: PreviewContent::Absent });
                previews.push(Preview { path: abs.clone(), current: PreviewContent::Absent, planned: PreviewContent::from_bytes(bytes) });
            }
        }
    }
    previews
}

/// What an `edit` call would leave each file it changes as, without
/// writing anything; empty when the call can't apply.
pub fn preview(args: &Json, cx: &ToolCx) -> Vec<Preview> {
    let Ok(mut entries) = args::parse(args) else { return Vec::new() };
    args::drop_no_ops(&mut entries);
    let Ok(staged) = stage::stage(cx, &entries) else { return Vec::new() };
    previews_of(&staged)
}

/// The changed spans of `old` → `new` in the new numbering, for language
/// server checks after a write.
pub fn changed_lines(old: &str, new: &str) -> Vec<(u32, u32)> {
    render::changed(old, new)
}

/// New errors a running language server reports at an edit's change: a
/// note to append to its result and a card for the chat; `None` when there
/// is nothing to say.
pub fn diagnostics_after_edit(
    cx: &ToolCx,
    path: &Path,
    old_text: Option<&str>,
    new_text: &str,
    changed: &[(u32, u32)],
) -> Option<(String, ToolCard)> {
    super::graph::index::invalidate(cx.cwd);
    super::diagnose::check_after_edit(cx, path, old_text, new_text, changed).map(|check| (check.note, check.card))
}

/// Make the commit's second phase fail on `path` (or stop failing).
#[cfg(test)]
pub(crate) fn fail_writes_to(path: &Path, on: bool) {
    let mut failing = commit::FAIL_AT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    failing.retain(|known| util::canonical_key(known) != util::canonical_key(path));
    if on {
        failing.push(path.to_path_buf());
    }
}
