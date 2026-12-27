//! `write`: create a file, or replace one whose current version the agent
//! names; several in one call with `files`. An existing file keeps its BOM
//! and line endings.

use std::{path::Path, time::SystemTime};

use dove_agent_model::Diff;
use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{
    Concurrency, EditStore, Tier, Tool, ToolCx, ToolOutput, ToolTier,
    edit::{
        diagnostics_after_edit,
        version::{file_version, parse_version},
    },
    numbered::{self, thousands},
    util,
};

pub const NAME: &str = "write";

const DESCRIPTION: &str = "\
Create a file, or replace a whole file.

- `path`: the file; missing folders are created. `$TMPDIR/…` is the session's temp folder, for scratch files.
- `content`: the complete new text.
- `files`: several files in one call instead, each with these fields. Send every file whose content you already know together.
- An existing file you created (with this tool or a command of yours), read or edited in this session is replaced as is — unless the replacement shrinks a substantial file by more than half with a continuation-like fragment, which requires `overwrite: true` or `version`. One you haven't seen, or that someone else changed since you last did, also needs `version` (its current one, `v3K7Q9A`) or `overwrite: true`.

A replaced file keeps its BOM and line endings (CRLF stays CRLF). To change part of a file, use `edit`.

Several new files (a module and its tests): one `write` with `files`, or one `write` call each, all in the same step.

Example: {\"path\": \"src/config.rs\", \"content\": \"pub const PORT: u16 = 8080;\\n\"}";

#[derive(Clone, Copy, Debug, Default)]
pub struct WriteTool;

impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The file to create or replace." },
                    "content": { "type": "string", "description": "The whole new text." },
                    "version": { "type": "string", "description": "The existing file's current version (replacing only)." },
                    "overwrite": { "type": "boolean", "description": "Replace an existing file without naming its version." },
                    "files": { "type": "array", "description": "Several files: objects with the fields above.", "items": { "type": "object" } }
                }
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Write, override_reason: None }
    }

    /// Writes to different files run at once; a call writing several files
    /// waits for any write or edit touching one of them.
    fn concurrency(&self, args: &Json) -> Concurrency {
        Concurrency::files(paths(args).into_iter().map(str::trim).filter(|path| !path.is_empty()).map(str::to_owned).collect())
    }

    /// One file, or each of `files` in turn: every file is checked on its
    /// own, and the result says per file what happened.
    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        if args.get("files").is_none() {
            return Self::one(&args, cx);
        }
        if !args["files"].as_array().is_some_and(|files| !files.is_empty()) {
            return util::err("`files` is a list of files, each {\"path\": …, \"content\": …}.");
        }
        let entries = entries(&args);
        if !cx.owns.is_empty() {
            for entry in &entries {
                if let Some(path) = util::str_arg(entry, "path").map(str::trim).filter(|p| !p.is_empty())
                    && let Err(message) = cx.check_owns(&cx.resolve(path))
                {
                    return refused_ownership(message);
                }
            }
        }
        if let [entry] = entries.as_slice() {
            return Self::one(entry, cx);
        }
        let mut lines = Vec::new();
        let mut combined = util::ok(String::new());
        let mut diffs = Vec::new();
        let mut written = 0;
        for (index, entry) in entries.iter().enumerate() {
            let output = Self::one(entry, cx);
            let text = output.content.iter().filter_map(|block| match block {
                dove_llm::Content::Text { text, .. } => Some(text.as_str()),
                _ => None,
            });
            let text = text.collect::<Vec<_>>().join("\n");
            if output.is_error {
                let which = util::str_arg(entry, "path").map_or_else(|| format!("file {}", index + 1), str::to_owned);
                lines.push(format!("Not written: {which}: {text}"));
                combined.is_error = true;
                combined.details.error_kind = combined.details.error_kind.or(output.details.error_kind);
                continue;
            }
            written += 1;
            lines.push(text);
            diffs.extend(output.details.diff);
            combined.details.locations.extend(output.details.locations);
            if combined.details.card.is_none() {
                combined.details.card = output.details.card;
            }
        }
        if combined.is_error {
            lines.push(format!("{written} of {} files written; the others are as they were.", entries.len()));
        }
        combined.content = vec![util::text(lines.join("\n"))];
        let mut diffs = diffs.into_iter();
        combined.details.diff = diffs.next();
        combined.details.more_diffs = diffs.collect();
        combined
    }
}

impl WriteTool {
    fn one(args: &Json, cx: &ToolCx) -> ToolOutput {
        let Some(path) = util::str_arg(args, "path").map(str::trim).filter(|path| !path.is_empty()) else {
            return util::err("`path` is required: the file to create or replace.");
        };
        let Some(content) = util::str_arg(args, "content") else {
            return util::err("`content` is required: the whole text of the file (\"\" for an empty file).");
        };
        if numbered::looks_numbered(content) {
            return util::err(numbered::numbered_refusal("content"));
        }
        let abs = cx.resolve(path);
        if let Err(message) = cx.check_owns(&abs) {
            return refused_ownership(message);
        }
        let display = util::display_path(cx.cwd, &abs);
        if abs.is_dir() {
            return util::err(format!("{display} is a folder; `path` names a file."));
        }
        let cited = match util::str_arg(args, "version").map(str::trim).filter(|version| !version.is_empty()) {
            Some(raw) => match parse_version(raw) {
                Some(version) => Some(version),
                None => {
                    return util::err(format!(
                        "`version` \"{raw}\" is not a version; versions look like v3K7Q9A (a read's last line shows it)."
                    ));
                }
            },
            None => None,
        };
        let overwrite = util::bool_arg(args, "overwrite").unwrap_or(false);
        let lf_content = util::normalize_to_lf(content);

        let (existed, old_text, version) = match super::edit::with_path_locks([&abs], || -> Result<_, Box<ToolOutput>> {
            let key = util::canonical_key(&abs);
            let existing = match util::read_bytes(&abs) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(Box::new(util::err(util::io_message(&error, &display)))),
            };
            let (bytes, old_text) = match &existing {
                None => (content.as_bytes().to_vec(), None),
                Some(old) => {
                    let current = file_version(old);
                    let lines = std::str::from_utf8(old).map_or(0, |text| util::split_lines(&util::normalize_to_lf(text)).len());
                    let known = cx.snapshots.agent_knows(cx.agent, &key);
                    // The version this agent last made or was shown, or one
                    // its own commands made: its own file, replaced without
                    // ceremony.
                    let own =
                        cx.snapshots.agent_saw(cx.agent, &key, &current) || changed_by_own_command(cx.snapshots, cx.agent, &abs, known);
                    match &cited {
                        Some(version) if *version == current => {}
                        _ if own || overwrite => {}
                        Some(version) => {
                            return Err(Box::new(refused(format!(
                                "{display} changed since {version}: it is now {current} ({} lines). Read it to see what changed, or send version: \"{current}\" to replace it anyway.",
                                thousands(lines)
                            ))));
                        }
                        None if known => {
                            return Err(Box::new(refused(format!(
                                "{display} changed since you last saw it (a command, the user or another agent): it is now {current} ({} lines). Read it to keep what changed, or send version: \"{current}\" to replace it anyway.",
                                thousands(lines)
                            ))));
                        }
                        None => {
                            return Err(Box::new(refused(format!(
                                "{display} already exists ({current}, {} lines) and you haven't read it. To replace all of it, send version: \"{current}\" (or overwrite: true); to change part of it, read it and use edit.",
                                thousands(lines)
                            ))));
                        }
                    }
                    match String::from_utf8(old.clone()) {
                        Ok(raw) => {
                            let file = util::TextFile::decode(raw);
                            if cited.is_none()
                                && !overwrite
                                && let Some((old_lines, new_lines)) = detect_chunked_clobber(&file.text, &lf_content)
                            {
                                return Err(Box::new(refused_clobber(format!(
                                    "Refused: {display} would shrink from {} lines to {} lines, which looks like a truncated or continuation write rather than a complete file. Use `edit` for partial updates, or re-send `write` with `overwrite: true` (or `version: \"{current}\"`) if you intend to replace the whole file.",
                                    thousands(old_lines),
                                    thousands(new_lines),
                                ))));
                            }
                            (file.persist(&lf_content).into_bytes(), Some(file.text))
                        }
                        // Not text dove can keep conventions of: the new text as sent.
                        Err(_) => (content.as_bytes().to_vec(), None),
                    }
                }
            };
            let version = file_version(&bytes);
            if existing.as_deref() == Some(bytes.as_slice()) {
                cx.snapshots.remember_for(cx.agent, &key, &version, &lf_content);
                return Err(Box::new(util::ok(format!("{display} already holds this text; nothing written · {version}"))));
            }
            if let Some(check) = cx.commit_check {
                let current = existing.as_deref().map_or(super::edit::PreviewContent::Absent, super::edit::PreviewContent::from_bytes);
                let planned = super::edit::PreviewContent::from_bytes(&bytes);
                let preview = super::edit::Preview { path: abs.clone(), current, planned };
                if let Err(message) = check(&[preview]) {
                    let mut output = util::err(message);
                    output.details.error_kind = Some("team_overlap");
                    return Err(Box::new(output));
                }
            }
            if let Err(error) = util::replace_file(&abs, &bytes) {
                return Err(Box::new(util::err(format!("Writing {display} failed: {}", util::io_message(&error, &display)))));
            }
            cx.snapshots.remember_for(cx.agent, &key, &version, &lf_content);
            Ok((existing.is_some(), old_text, version))
        }) {
            Ok(written) => written,
            Err(early) => return *early,
        };
        let count = util::split_lines(&lf_content).len();
        let (changed, added, removed) = diff_summary(old_text.as_deref().unwrap_or(""), &lf_content);
        let mut text = match (existed, &old_text) {
            (false, _) => format!("Created {display}: {} {} · {version}", thousands(count), if count == 1 { "line" } else { "lines" }),
            (true, Some(old)) => {
                format!(
                    "Replaced {display}: {} {} (was {}, delta +{added}/-{removed}) · {version}",
                    thousands(count),
                    if count == 1 { "line" } else { "lines" },
                    thousands(util::split_lines(old).len())
                )
            }
            (true, None) => {
                format!("Replaced {display}: {} {} · {version}", thousands(count), if count == 1 { "line" } else { "lines" })
            }
        };
        let mut output = util::ok(String::new());
        if let Some((note, card)) = diagnostics_after_edit(cx, &abs, old_text.as_deref(), &lf_content, &changed) {
            text.push_str("\n\n");
            text.push_str(&note);
            output.details.card = Some(card);
        }
        output.content = vec![util::text(text)];
        output.details.diff = Some(Diff { path: abs.clone(), old_text, new_text: lf_content.into_owned() });
        output.details.locations = vec![abs];
        output
    }
}

fn refused(message: String) -> ToolOutput {
    let mut output = util::err(message);
    output.details.error_kind = Some("version");
    output
}

fn refused_clobber(message: String) -> ToolOutput {
    let mut output = util::err(message);
    output.details.error_kind = Some("clobber");
    output
}

fn refused_ownership(message: String) -> ToolOutput {
    let mut output = util::err(message);
    output.details.error_kind = Some("ownership");
    output
}

/// Detect when a model unintentionally overwrites a substantial existing file
/// with a much shorter continuation fragment (e.g. after hitting output limits).
fn detect_chunked_clobber(old: &str, new: &str) -> Option<(usize, usize)> {
    const MIN_OLD_LINES: usize = 60;
    const MIN_OLD_BYTES: usize = 1_500;
    let old_lines = util::split_lines(old);
    let new_lines = util::split_lines(new);
    if old_lines.len() < MIN_OLD_LINES || old.len() < MIN_OLD_BYTES {
        return None;
    }
    if new_lines.is_empty() {
        return None;
    }
    let shrunk_lines = new_lines.len() * 100 <= old_lines.len() * 45;
    let shrunk_bytes = new.len() * 100 <= old.len() * 45;
    if !(shrunk_lines && shrunk_bytes) {
        return None;
    }
    let first_non_empty = new_lines.iter().find(|line| !line.trim().is_empty()).copied().unwrap_or("");
    let starts_indented = first_non_empty.starts_with("    ") || first_non_empty.starts_with('\t');
    let starts_closing = matches!(first_non_empty.trim_start().chars().next(), Some('}' | ']' | ')'));
    let top_sample = old_lines.iter().take(12).map(|l| l.trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>();
    let overlap = top_sample.iter().filter(|line| new_lines.iter().take(20).any(|n| n.trim() == **line)).count();
    let low_top_overlap = !top_sample.is_empty() && overlap * 4 < top_sample.len();
    if starts_indented || starts_closing || low_top_overlap {
        return Some((old_lines.len(), new_lines.len()));
    }
    None
}

/// Compute both changed line spans (for LSP diagnostics) and `(+added, -removed)`
/// line counts in a single diff pass.
fn diff_summary(old: &str, new: &str) -> (Vec<(u32, u32)>, u32, u32) {
    let total = util::split_lines(new).len() as u32;
    let mut spans: Vec<(u32, u32)> = Vec::new();
    let mut line = 0u32;
    let mut removed_at: Option<u32> = None;
    let mut added = 0u32;
    let mut removed = 0u32;
    for run in super::edit::diff::line_runs(old, new) {
        if run.removed {
            removed = removed.saturating_add(run.count);
            removed_at = Some((line + 1).min(total.max(1)));
        } else if run.added {
            added = added.saturating_add(run.count);
            spans.push((line + 1, line + run.count));
            line += run.count;
            removed_at = None;
        } else {
            if let Some(at) = removed_at.take() {
                spans.push((at, at));
            }
            line += run.count;
        }
    }
    if let Some(at) = removed_at {
        spans.push((at, at));
    }
    (spans, added, removed)
}

/// The file last changed while one of `agent`'s commands ran, and it is
/// `agent`'s: one it has seen, or one such a command created. A file that
/// was there before and that this agent never saw is not.
fn changed_by_own_command(store: &EditStore, agent: Option<&str>, abs: &Path, known: bool) -> bool {
    let Ok(meta) = std::fs::metadata(abs) else { return false };
    let during = |time: std::io::Result<SystemTime>| time.is_ok_and(|time| store.during_agent_command(agent, time));
    during(meta.modified()) && (known || during(meta.created()))
}

/// The files a call writes, as sent: the call itself when it names a
/// `path` or `content` (or names no `files`), then each of `files`.
pub fn entries(args: &Json) -> Vec<&Json> {
    let files = args.get("files").and_then(Json::as_array);
    let own = files.is_none() || args.get("path").is_some() || args.get("content").is_some();
    own.then_some(args).into_iter().chain(files.into_iter().flatten()).collect()
}

/// The paths a call writes, as sent.
pub fn paths(args: &Json) -> Vec<&str> {
    entries(args).into_iter().filter_map(|entry| util::str_arg(entry, "path")).collect()
}

/// What a `write` call would leave each file it names as, without writing
/// anything (binary files are represented as opaque hashes rather than
/// dropped). Text files are decoded as `edit` sees them: without a BOM, with
/// LF line endings.
pub fn preview(args: &Json, cx: &ToolCx) -> Vec<super::edit::Preview> {
    use super::edit::PreviewContent;
    entries(args)
        .into_iter()
        .filter_map(|entry| {
            let path = util::str_arg(entry, "path").map(str::trim).filter(|path| !path.is_empty())?;
            let content = util::str_arg(entry, "content")?;
            let abs = cx.resolve(path);
            let current = match util::read_bytes(&abs) {
                Ok(bytes) => PreviewContent::from_bytes(&bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => PreviewContent::Absent,
                Err(_) => return None,
            };
            let planned = PreviewContent::from_bytes(content.as_bytes());
            Some(super::edit::Preview { path: abs, current, planned })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;
    use crate::tools::testing::Harness;

    fn version_in(text: &str) -> String {
        text.rsplit(" · ").next().unwrap().trim().to_owned()
    }

    /// A BOM and CRLF file written again with the same text changes no line,
    /// so it doesn't overlap a teammate's change to its first line.
    #[test]
    fn the_preview_reads_the_file_as_edit_does() {
        use crate::team::{
            state::{Person, registry},
            wire::{ChangeKind, FileChange, FileText},
        };
        let h = Harness::new();
        h.write_bytes("bom.txt", "\u{feff}a\r\nb\r\nc\r\n".as_bytes());
        let args = json!({ "path": "bom.txt", "content": "a\nb\nc\n" });
        let previews = preview(&args, &h.cx());
        assert_eq!(previews.len(), 1);
        assert_eq!((previews[0].current.as_text(), previews[0].planned.as_text()), (Some("a\nb\nc\n"), Some("a\nb\nc\n")));

        let team = registry().open(&h.root);
        team.upsert_person(Person { id: "peer".into(), name: "Alice".into(), handle: "alice".into() });
        let change = FileChange {
            path: "bom.txt".into(),
            old_path: None,
            kind: ChangeKind::Modified,
            base: Some(FileText::new(b"a\nb\nc\n")),
            current: Some(FileText::new(b"A\nb\nc\n")),
        };
        let repo = crate::team::wire::RepoIdentity { remotes: vec!["github.com/a/b".into()], root: None };
        team.set_mine(crate::team::wire::WorkState {
            repo: repo.clone(),
            branch: None,
            head: "h".into(),
            default_ref: None,
            base: None,
            ahead: 0,
            behind: 0,
            files: Vec::new(),
            truncated: false,
            at_ms: 0,
            seq: 0,
            supports_delta: false,
        });
        team.set_work(
            "peer",
            crate::team::wire::WorkState {
                repo,
                branch: None,
                head: "h".into(),
                default_ref: None,
                base: None,
                ahead: 0,
                behind: 0,
                files: vec![change],
                truncated: false,
                at_ms: 0,
                seq: 0,
                supports_delta: false,
            },
        );
        let found = team.overlaps_content("bom.txt", previews[0].current.as_version(), previews[0].planned.as_version());
        registry().close(&h.root);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn binary_overwrite_delete_and_move_previews_trigger_team_overlaps() {
        use crate::{
            team::{
                state::{Person, registry},
                wire::{ChangeKind, FileChange, FileText, RepoIdentity, WorkState},
            },
            tools::edit,
        };
        let h = Harness::new();
        let bin_v1 = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe\xfd\x00\x01\x02";
        let bin_v2 = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe\xfd\x00\x99\x88";
        h.write_bytes("logo.png", bin_v1);

        let team = registry().open(&h.root);
        team.upsert_person(Person { id: "alice".into(), name: "Alice".into(), handle: "alice".into() });
        let repo = RepoIdentity { remotes: vec!["github.com/a/b".into()], root: Some("r1".into()) };
        team.set_work(
            "alice",
            WorkState {
                repo: repo.clone(),
                branch: Some("main".into()),
                head: "h1".into(),
                default_ref: None,
                base: None,
                ahead: 0,
                behind: 0,
                files: vec![FileChange {
                    path: "logo.png".into(),
                    old_path: None,
                    kind: ChangeKind::Modified,
                    base: Some(FileText::new(bin_v1)),
                    current: Some(FileText::new(bin_v2)),
                }],
                truncated: false,
                at_ms: 1000,
                seq: 0,
                supports_delta: false,
            },
        );
        team.set_mine(WorkState {
            repo,
            branch: Some("main".into()),
            head: "h1".into(),
            default_ref: None,
            base: None,
            ahead: 0,
            behind: 0,
            files: Vec::new(),
            truncated: false,
            at_ms: 1000,
            seq: 0,
            supports_delta: false,
        });

        // 1. Overwrite existing binary file with `write`.
        let write_previews = preview(&json!({ "path": "logo.png", "content": "overwritten-bytes" }), &h.cx());
        assert_eq!(write_previews.len(), 1);
        let write_overlaps =
            team.overlaps_content("logo.png", write_previews[0].current.as_version(), write_previews[0].planned.as_version());
        assert_eq!(write_overlaps.len(), 1, "binary write overwrite must overlap: {write_overlaps:?}");

        // 2. Delete existing binary file with `edit`.
        let delete_previews = edit::preview(&json!({ "kind": "file", "op": "delete", "path": "logo.png" }), &h.cx());
        assert_eq!(delete_previews.len(), 1);
        let delete_overlaps =
            team.overlaps_content("logo.png", delete_previews[0].current.as_version(), delete_previews[0].planned.as_version());
        assert_eq!(delete_overlaps.len(), 1, "binary edit delete must overlap: {delete_overlaps:?}");

        // 3. Move existing binary file with `edit`.
        let move_previews = edit::preview(&json!({ "kind": "file", "op": "move", "path": "logo.png", "to": "logo_moved.png" }), &h.cx());
        assert_eq!(move_previews.len(), 2, "binary move previews both source and destination");
        let move_overlaps: usize = move_previews
            .iter()
            .filter_map(|p| {
                let rel = p.path.strip_prefix(&h.root).ok()?.to_string_lossy().replace('\\', "/");
                Some(team.overlaps_content(&rel, p.current.as_version(), p.planned.as_version()).len())
            })
            .sum();
        assert_eq!(move_overlaps, 1, "binary edit move must overlap on source");

        registry().close(&h.root);
    }

    #[test]
    fn commit_time_check_blocks_write_and_edit_before_mutating_disk() {
        use crate::tools::edit::EditTool;

        let h = Harness::new();
        h.write_file("src/api.rs", "line0\nline1\nline2\n");
        let reject = |previews: &[super::super::edit::Preview]| -> Result<(), String> {
            assert_eq!(previews.len(), 1);
            Err("Live Share: conflict arrived before commit".into())
        };

        let write_out =
            h.run_with_commit_check(&WriteTool, json!({ "path": "src/api.rs", "content": "clobber\n", "overwrite": true }), &reject);
        assert!(write_out.is_error);
        assert_eq!(write_out.details.error_kind, Some("team_overlap"));
        assert!(h.text(&write_out).contains("Live Share: conflict arrived before commit"));
        assert_eq!(h.read_file("src/api.rs"), "line0\nline1\nline2\n", "disk untouched after write commit refusal");

        let edit_out = h.run_with_commit_check(
            &EditTool::default(),
            json!({ "kind": "replace", "path": "src/api.rs", "edits": [{ "old": "line1\n", "new": "mine\n" }] }),
            &reject,
        );
        assert!(edit_out.is_error);
        assert_eq!(edit_out.details.error_kind, Some("team_overlap"));
        assert!(h.text(&edit_out).contains("Live Share: conflict arrived before commit"));
        assert_eq!(h.read_file("src/api.rs"), "line0\nline1\nline2\n", "disk untouched after edit commit refusal");
    }

    #[test]
    fn creating_is_free_and_says_the_version() {
        let h = Harness::new();
        let out = h.run(&WriteTool, json!({ "path": "a/b/new.txt", "content": "one\ntwo\n" }));
        assert!(!out.is_error);
        let text = h.text(&out);
        assert_eq!(text, format!("Created a/b/new.txt: 2 lines · {}", file_version(b"one\ntwo\n")));
        assert_eq!(h.read_file("a/b/new.txt"), "one\ntwo\n");
    }

    #[test]
    fn an_unseen_file_needs_the_current_version_or_overwrite_and_the_refusal_says_it() {
        let h = Harness::new();
        h.write_file("f.txt", "theirs\n");
        let current = file_version(b"theirs\n");
        let out = h.run(&WriteTool, json!({ "path": "f.txt", "content": "mine\n" }));
        assert!(out.is_error);
        let message = h.text(&out);
        assert!(message.contains("you haven't read it"), "{message}");
        assert!(message.contains(&format!("version: \"{current}\"")) && message.contains("overwrite: true"), "{message}");
        assert_eq!(h.read_file("f.txt"), "theirs\n");

        // The retry the refusal asks for works.
        let out = h.run(&WriteTool, json!({ "path": "f.txt", "content": "mine\n", "version": current }));
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(h.read_file("f.txt"), "mine\n");

        // Someone else changes it: a stale version, or none, is refused with the new one.
        h.write_file("f.txt", "changed\n");
        let out = h.run(&WriteTool, json!({ "path": "f.txt", "content": "again\n", "version": current }));
        assert!(out.is_error);
        assert!(h.text(&out).contains(&file_version(b"changed\n")));
        let out = h.run(&WriteTool, json!({ "path": "f.txt", "content": "again\n" }));
        let message = h.text(&out);
        assert!(out.is_error && message.contains("changed since you last saw it"), "{message}");
        assert_eq!(h.read_file("f.txt"), "changed\n");

        let out = h.run(&WriteTool, json!({ "path": "f.txt", "content": "forced\n", "overwrite": true }));
        assert!(!out.is_error);
        assert_eq!(h.read_file("f.txt"), "forced\n");
    }

    #[test]
    fn a_file_the_session_created_or_read_is_replaced_without_ceremony() {
        let h = Harness::new();
        let out = h.run(&WriteTool, json!({ "path": "made.txt", "content": "one\n" }));
        assert!(!out.is_error);
        let out = h.run(&WriteTool, json!({ "path": "made.txt", "content": "two\n" }));
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(h.read_file("made.txt"), "two\n");

        // Read (shown to the session), then written whole.
        h.write_file("seen.txt", "old\n");
        let read = h.run(&crate::tools::read::ReadTool, json!({ "path": "seen.txt" }));
        assert!(!read.is_error);
        let out = h.run(&WriteTool, json!({ "path": "seen.txt", "content": "new\n" }));
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(h.read_file("seen.txt"), "new\n");
    }

    #[test]
    fn a_file_a_command_of_the_session_made_or_changed_is_its_own() {
        let h = Harness::new();
        h.write_file("before.toml", "theirs\n");
        // Past the slack around a command's run, so `before.toml` predates it.
        std::thread::sleep(std::time::Duration::from_millis(1200));

        // `cargo init`, then `write Cargo.toml`.
        let ran = h.run(&crate::tools::bash::BashTool, json!({ "command": "echo made > made.toml; echo more >> before.toml" }));
        assert!(!ran.is_error, "{}", h.text(&ran));
        let out = h.run(&WriteTool, json!({ "path": "made.toml", "content": "[package]\n" }));
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(h.read_file("made.toml"), "[package]\n");

        // Changed by a command after the session wrote it: still its own.
        let ran = h.run(&crate::tools::bash::BashTool, json!({ "command": "echo again >> made.toml" }));
        assert!(!ran.is_error, "{}", h.text(&ran));
        let out = h.run(&WriteTool, json!({ "path": "made.toml", "content": "[workspace]\n" }));
        assert!(!out.is_error, "{}", h.text(&out));

        // There before the session and never seen: a command changing it
        // doesn't make it the session's.
        let out = h.run(&WriteTool, json!({ "path": "before.toml", "content": "mine\n" }));
        assert!(out.is_error && h.text(&out).contains("you haven't read it"), "{}", h.text(&out));

        // Someone else changing it after the command: not the session's change.
        std::thread::sleep(std::time::Duration::from_millis(1200));
        h.write_file("made.toml", "user\n");
        let out = h.run(&WriteTool, json!({ "path": "made.toml", "content": "mine\n" }));
        assert!(out.is_error && h.text(&out).contains("changed since you last saw it"), "{}", h.text(&out));
        assert_eq!(h.read_file("made.toml"), "user\n");
    }

    #[test]
    fn versions_are_read_loosely() {
        let h = Harness::new();
        h.write_file("f.txt", "x\n");
        let current = file_version(b"x\n");
        let lower = current.trim_start_matches('v').to_lowercase();
        let out = h.run(&WriteTool, json!({ "path": "f.txt", "content": "y\n", "version": lower }));
        assert!(!out.is_error, "{}", h.text(&out));
    }

    #[test]
    fn bom_and_crlf_are_kept() {
        let h = Harness::new();
        h.write_bytes("w.txt", b"\xEF\xBB\xBFa\r\nb\r\n");
        let current = file_version(b"\xEF\xBB\xBFa\r\nb\r\n");
        let out = h.run(&WriteTool, json!({ "path": "w.txt", "content": "x\ny\nz\n", "version": current }));
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(std::fs::read(h.path("w.txt")).unwrap(), b"\xEF\xBB\xBFx\r\ny\r\nz\r\n");
        let version = version_in(&h.text(&out));
        assert_eq!(version, file_version(b"\xEF\xBB\xBFx\r\ny\r\nz\r\n"));
    }

    #[test]
    fn pasted_numbered_rows_are_refused() {
        let h = Harness::new();
        let out = h.run(&WriteTool, json!({ "path": "n.rs", "content": "   1 | fn a() {}\n   2 | fn b() {}\n" }));
        assert!(out.is_error);
        assert!(h.text(&out).contains("numbered rows"));
        assert!(!h.exists("n.rs"));
    }

    #[test]
    fn several_files_go_in_one_call_each_reported() {
        let h = Harness::new();
        let args = json!({ "files": [
            { "path": "src/a.rs", "content": "fn a() {}\n" },
            { "path": "tests/b.rs", "content": "fn b() {}\nfn c() {}\n" },
        ] });
        assert_eq!(paths(&args), ["src/a.rs", "tests/b.rs"]);
        let out = h.run(&WriteTool, args);
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(
            h.text(&out),
            format!(
                "Created src/a.rs: 1 line · {}\nCreated tests/b.rs: 2 lines · {}",
                file_version(b"fn a() {}\n"),
                file_version(b"fn b() {}\nfn c() {}\n")
            )
        );
        assert_eq!(h.read_file("src/a.rs"), "fn a() {}\n");
        assert_eq!(h.read_file("tests/b.rs"), "fn b() {}\nfn c() {}\n");
        // Each file is a diff of its own, as an edit of several files is.
        assert_eq!(out.details.diff.as_ref().map(|diff| diff.new_text.as_str()), Some("fn a() {}\n"));
        assert_eq!(out.details.more_diffs.len(), 1);
        assert_eq!(out.details.locations.len(), 2);
    }

    #[test]
    fn each_file_of_a_call_is_checked_on_its_own() {
        let h = Harness::new();
        h.write_file("theirs.txt", "theirs\n");
        let out = h.run(
            &WriteTool,
            json!({ "path": "mine.txt", "content": "mine\n", "files": [
                { "path": "theirs.txt", "content": "over\n" },
                { "content": "no path\n" },
                { "path": "new.txt", "content": "new\n" },
            ] }),
        );
        assert!(out.is_error);
        assert_eq!(out.details.error_kind, Some("version"));
        let text = h.text(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("Created mine.txt: 1 line"), "{text}");
        assert!(lines[1].starts_with("Not written: theirs.txt: theirs.txt already exists"), "{text}");
        assert!(lines[2].starts_with("Not written: file 3: `path` is required"), "{text}");
        assert!(lines[3].starts_with("Created new.txt: 1 line"), "{text}");
        assert_eq!(lines[4], "2 of 4 files written; the others are as they were.");
        assert_eq!(h.read_file("theirs.txt"), "theirs\n");
        assert_eq!(h.read_file("new.txt"), "new\n");

        // A lone item is a plain write; an empty list says what it wants.
        let out = h.run(&WriteTool, json!({ "files": [{ "path": "one.txt", "content": "1\n" }] }));
        assert!(h.text(&out).starts_with("Created one.txt: 1 line"), "{}", h.text(&out));
        let out = h.run(&WriteTool, json!({ "files": [] }));
        assert!(out.is_error && h.text(&out).contains("`files` is a list"));
    }

    #[test]
    fn chunked_write_clobber_guard_blocks_accidental_fragment_overwrite() {
        let h = Harness::new();
        let big: String = (0..120).map(|i| format!("pub fn step_{i}(x: i32) -> i32 {{ x + {i} }}\n")).collect();
        let created = h.run(&WriteTool, json!({ "path": "src/big.rs", "content": big }));
        assert!(!created.is_error);

        // Consecutive continuation fragment without overwrite: refused.
        let fragment = "    let tail = 99;\n    tail\n}\n";
        let clobber = h.run(&WriteTool, json!({ "path": "src/big.rs", "content": fragment }));
        assert!(clobber.is_error);
        assert_eq!(clobber.details.error_kind, Some("clobber"));
        assert!(h.text(&clobber).contains("shrink from 120 lines"), "{}", h.text(&clobber));
        assert_eq!(h.read_file("src/big.rs"), big, "original file stays intact");

        // Explicit overwrite: true allows intentional shrink and emits delta.
        let allowed = h.run(&WriteTool, json!({ "path": "src/big.rs", "content": "pub fn fresh() {}\n", "overwrite": true }));
        assert!(!allowed.is_error, "{}", h.text(&allowed));
        assert!(h.text(&allowed).contains("delta +"), "{}", h.text(&allowed));
    }

    #[test]
    fn parallel_workers_cannot_silently_overwrite_each_others_writes() {
        let h = Harness::new();
        h.write_file("shared.rs", "v1\n");

        // Both WorkerA and WorkerB read v1 through the shared EditStore.
        let read_a = h.run_as(Some("WorkerA"), &crate::tools::read::ReadTool, json!({ "path": "shared.rs" }));
        let read_b = h.run_as(Some("WorkerB"), &crate::tools::read::ReadTool, json!({ "path": "shared.rs" }));
        assert!(!read_a.is_error && !read_b.is_error);

        // WorkerA writes v2.
        let write_a = h.run_as(Some("WorkerA"), &WriteTool, json!({ "path": "shared.rs", "content": "from WorkerA\n" }));
        assert!(!write_a.is_error, "{}", h.text(&write_a));
        let v2 = file_version(b"from WorkerA\n");

        // WorkerB's stale write without version/overwrite is refused with error_kind == Some("version").
        let write_b = h.run_as(Some("WorkerB"), &WriteTool, json!({ "path": "shared.rs", "content": "from WorkerB\n" }));
        assert!(write_b.is_error, "WorkerB's stale write should be refused");
        assert_eq!(write_b.details.error_kind, Some("version"));
        let msg = h.text(&write_b);
        assert!(msg.contains("changed since you last saw it"), "{msg}");
        assert!(msg.contains(&v2), "{msg}");
        assert_eq!(h.read_file("shared.rs"), "from WorkerA\n", "WorkerA's write must stay intact");

        // WorkerA can still write its own latest version without ceremony.
        let write_a2 = h.run_as(Some("WorkerA"), &WriteTool, json!({ "path": "shared.rs", "content": "from WorkerA v3\n" }));
        assert!(!write_a2.is_error, "{}", h.text(&write_a2));
        assert_eq!(h.read_file("shared.rs"), "from WorkerA v3\n");

        // WorkerB re-reads v3, then WorkerA modifies it with `edit`: WorkerB's
        // write without version/overwrite is again refused.
        let reread_b = h.run_as(Some("WorkerB"), &crate::tools::read::ReadTool, json!({ "path": "shared.rs" }));
        assert!(!reread_b.is_error);
        let edit_a = h.run_as(
            Some("WorkerA"),
            &crate::tools::edit::EditTool::default(),
            json!({ "kind": "replace", "path": "shared.rs", "edits": [{ "old": "v3", "new": "v4" }] }),
        );
        assert!(!edit_a.is_error, "{}", h.text(&edit_a));
        let stale_b = h.run_as(Some("WorkerB"), &WriteTool, json!({ "path": "shared.rs", "content": "clobber v4\n" }));
        assert!(stale_b.is_error);
        assert_eq!(stale_b.details.error_kind, Some("version"));
        assert!(h.text(&stale_b).contains("changed since you last saw it"), "{}", h.text(&stale_b));
        assert_eq!(h.read_file("shared.rs"), "from WorkerA v4\n");
    }

    #[test]
    fn worker_cannot_overwrite_file_created_by_another_worker_without_reading() {
        let h = Harness::new();
        let created = h.run_as(Some("WorkerA"), &WriteTool, json!({ "path": "foo.py", "content": "print('A')\n" }));
        assert!(!created.is_error, "{}", h.text(&created));

        // WorkerB never read foo.py: refused with "you haven't read it".
        let overwrite_b = h.run_as(Some("WorkerB"), &WriteTool, json!({ "path": "foo.py", "content": "print('B')\n" }));
        assert!(overwrite_b.is_error);
        assert_eq!(overwrite_b.details.error_kind, Some("version"));
        let msg = h.text(&overwrite_b);
        assert!(msg.contains("you haven't read it"), "{msg}");
        assert_eq!(h.read_file("foo.py"), "print('A')\n");

        // Lead agent (None) also never read foo.py: refused the same way.
        let overwrite_lead = h.run(&WriteTool, json!({ "path": "foo.py", "content": "print('lead')\n" }));
        assert!(overwrite_lead.is_error);
        assert_eq!(overwrite_lead.details.error_kind, Some("version"));
        assert!(h.text(&overwrite_lead).contains("you haven't read it"), "{}", h.text(&overwrite_lead));
        assert_eq!(h.read_file("foo.py"), "print('A')\n");
    }

    #[test]
    fn worker_bash_command_does_not_grant_ownership_to_other_workers() {
        let h = Harness::new();
        let ran = h.run_as(Some("WorkerA"), &crate::tools::bash::BashTool, json!({ "command": "echo generated > from_cmd.txt" }));
        assert!(!ran.is_error, "{}", h.text(&ran));

        // WorkerB did not run that command and never read the file: refused.
        let write_b = h.run_as(Some("WorkerB"), &WriteTool, json!({ "path": "from_cmd.txt", "content": "from B\n" }));
        assert!(write_b.is_error);
        assert_eq!(write_b.details.error_kind, Some("version"));
        assert!(h.text(&write_b).contains("you haven't read it"), "{}", h.text(&write_b));

        // WorkerA ran that command: its own write succeeds.
        let write_a = h.run_as(Some("WorkerA"), &WriteTool, json!({ "path": "from_cmd.txt", "content": "from A\n" }));
        assert!(!write_a.is_error, "{}", h.text(&write_a));
        assert_eq!(h.read_file("from_cmd.txt"), "from A\n");
    }

    #[test]
    fn concurrent_worker_writes_serialize_without_silent_clobber() {
        use std::sync::{Arc, Barrier};

        let h = Harness::new();
        for round in 0..12 {
            h.write_file("race.txt", &format!("initial-{round}\n"));
            let read_a = h.run_as(Some("WorkerA"), &crate::tools::read::ReadTool, json!({ "path": "race.txt" }));
            let read_b = h.run_as(Some("WorkerB"), &crate::tools::read::ReadTool, json!({ "path": "race.txt" }));
            assert!(!read_a.is_error && !read_b.is_error);

            let barrier = Arc::new(Barrier::new(2));
            let (out_a, out_b) = std::thread::scope(|scope| {
                let h_ref = &h;
                let ba = barrier.clone();
                let ta = scope.spawn(move || {
                    ba.wait();
                    h_ref.run_as(Some("WorkerA"), &WriteTool, json!({ "path": "race.txt", "content": format!("A-{round}\n") }))
                });
                let bb = barrier.clone();
                let tb = scope.spawn(move || {
                    bb.wait();
                    h_ref.run_as(Some("WorkerB"), &WriteTool, json!({ "path": "race.txt", "content": format!("B-{round}\n") }))
                });
                (ta.join().unwrap(), tb.join().unwrap())
            });

            assert_ne!(out_a.is_error, out_b.is_error, "round {round}: exactly one concurrent write must succeed");
            let (winner, loser) = if !out_a.is_error { ("A", &out_b) } else { ("B", &out_a) };
            assert_eq!(loser.details.error_kind, Some("version"));
            assert_eq!(h.read_file("race.txt"), format!("{winner}-{round}\n"));
        }
    }

    #[test]
    fn ownership_boundary_blocks_out_of_scope_single_and_batch_writes() {
        let mut h = Harness::new();
        h.owns = vec!["src/auth/**".into()];

        // In-scope write succeeds cleanly.
        let ok = h.run(&WriteTool, json!({ "path": "src/auth/login.rs", "content": "pub fn ok() {}\n" }));
        assert!(!ok.is_error, "{}", h.text(&ok));
        assert_eq!(h.read_file("src/auth/login.rs"), "pub fn ok() {}\n");

        // Out-of-scope write is blocked before touching disk.
        let bad = h.run(&WriteTool, json!({ "path": "src/billing/charge.rs", "content": "nope\n" }));
        assert!(bad.is_error);
        assert_eq!(bad.details.error_kind, Some("ownership"));
        assert!(
            h.text(&bad).contains("Ownership boundary violation: 'src/billing/charge.rs' is outside this agent's declared owns globs"),
            "{}",
            h.text(&bad)
        );
        assert!(!h.exists("src/billing/charge.rs"), "out-of-scope write must never touch disk");

        // Traversal back out of owned dir is blocked.
        let trav = h.run(&WriteTool, json!({ "path": "src/auth/../billing/sneak.rs", "content": "nope\n" }));
        assert!(trav.is_error);
        assert_eq!(trav.details.error_kind, Some("ownership"));
        assert!(!h.exists("src/billing/sneak.rs"));

        // Multi-file `files[]` is atomic: if ANY file violates `owns`, NOTHING is written!
        let batch = h.run(
            &WriteTool,
            json!({
                "files": [
                    { "path": "src/auth/batch_ok.rs", "content": "ok\n" },
                    { "path": "src/billing/batch_bad.rs", "content": "bad\n" }
                ]
            }),
        );
        assert!(batch.is_error);
        assert_eq!(batch.details.error_kind, Some("ownership"));
        assert!(!h.exists("src/auth/batch_ok.rs"), "atomic ownership check must prevent partial batch write");
        assert!(!h.exists("src/billing/batch_bad.rs"));
    }
}
