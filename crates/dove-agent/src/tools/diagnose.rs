//! What a language server that already runs says about a file right after
//! `write` or `edit` changed it, so a model sees the errors it just made in
//! the same result instead of a turn later.
//!
//! Quiet by design: nothing starts a server for this, the wait is short and
//! abortable, and only errors the change brought are reported (an error the
//! file already had, at the same place after mapping lines through the
//! change, is not). Rows are the new errors on the changed lines and a few
//! around them; the rest are counted. A clean result adds nothing.
//! `tools.editDiagnostics: false` in `config.json` turns it off.

use std::{
    ops::Range,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use dove_agent_model::{CardDiagnostic, LspCard, Place, Severity, ToolCard};
use dove_diff::{Diff, DiffOptions, LineMapping, Side};
use dove_lsp::lsp_types as lsp;

use super::{
    ToolCx,
    lsp::{Language, LspBackend, backend, shorten, workspace_root},
};
use crate::runtime::Settings;

/// The longest wait for the server's first publish on the new text.
const WAIT: Duration = Duration::from_millis(1500);
/// After a publish, how long another may follow (a server that reports
/// syntax first, then types) before the result stands.
const SETTLE: Duration = Duration::from_millis(200);
const POLL: Duration = Duration::from_millis(40);
/// Lines either side of a change whose errors are listed.
const NEAR: u32 = 3;
/// Rows listed; the rest are counted.
const MAX_ROWS: usize = 5;
/// How long mapping lines through the change may take.
const DIFF_BUDGET: Duration = Duration::from_millis(50);

/// What an already-running language server says right after a write/edit.
pub(crate) struct EditCheck {
    pub note: String,
    pub card: ToolCard,
}

/// `old`: the file's LF text before the change (None for a new file); `new`:
/// LF text written; `changed`: 1-based inclusive line ranges in `new` that
/// the call changed. None when disabled, no server is already running+ready
/// for the file's language, nothing new, or the wait timed out/aborted.
pub(crate) fn check_after_edit(cx: &ToolCx, path: &Path, old: Option<&str>, new: &str, changed: &[(u32, u32)]) -> Option<EditCheck> {
    check(backend(), cx, path, old, new, changed)
}

fn check(backend: &dyn LspBackend, cx: &ToolCx, path: &Path, old: Option<&str>, new: &str, changed: &[(u32, u32)]) -> Option<EditCheck> {
    // No server covers the file: don't even ask.
    Language::of(path)?;
    if cx.abort.is_aborted() || !Settings::load(cx.agent_dir).0.edit_diagnostics {
        return None;
    }
    let root = workspace_root(cx.cwd, path);
    let mut pushed = backend.push(path, &root, new)?;
    let after = wait_for_publish(backend, cx, path, &root, pushed.before.generation)?;
    // Only a server that had the file open saw all of the old text; else
    // its earlier word covers part of it, and errors away from the change
    // may well be old ones.
    let whole_file = old.is_none() || pushed.was_open;
    let earlier = std::mem::take(&mut pushed.before.diagnostics);
    let server = std::mem::take(&mut pushed.server);
    // The file stays open at the server no longer than the wait.
    drop(pushed);
    let before = match old {
        Some(old) => placed_errors(old, new, &earlier),
        None => Vec::new(),
    };
    let before_count = before.len();
    let after_errors = after.iter().filter(|diagnostic| is_error(diagnostic)).count();
    let fresh = new_errors(before, &after);
    let fresh_count = fresh.len();
    let fixed_count = before_count.saturating_sub(after_errors.saturating_sub(fresh_count));
    let (mut near, far): (Vec<&lsp::Diagnostic>, Vec<&lsp::Diagnostic>) =
        fresh.into_iter().partition(|diagnostic| is_near(diagnostic.range.start.line + 1, changed));
    near.sort_by_key(|diagnostic| (diagnostic.range.start.line, diagnostic.range.start.character));
    let more = near.len().saturating_sub(MAX_ROWS) + if whole_file { far.len() } else { 0 };
    near.truncate(MAX_ROWS);
    if near.is_empty() && more == 0 {
        if fixed_count > 0 {
            return Some(report_fixed(&server, path, fixed_count, after_errors));
        }
        return None;
    }
    Some(report(&server, path, &near, more, fixed_count))
}

/// Poll the server's reports on `path` until one newer than `from` comes
/// (and any that follows it right away), the wait runs out or the call is
/// aborted. Its diagnostics, or `None`.
fn wait_for_publish(backend: &dyn LspBackend, cx: &ToolCx, path: &Path, root: &Path, from: u64) -> Option<Vec<lsp::Diagnostic>> {
    let start = Instant::now();
    let mut latest: Option<(u64, Instant, Vec<lsp::Diagnostic>)> = None;
    loop {
        if cx.abort.is_aborted() {
            return None;
        }
        // The server went away meanwhile.
        let report = backend.report(path, root)?;
        let newer = report.generation != from && latest.as_ref().is_none_or(|(generation, ..)| *generation != report.generation);
        if newer {
            latest = Some((report.generation, Instant::now(), report.diagnostics));
        }
        let now = Instant::now();
        let waited = now.duration_since(start) >= WAIT;
        match &latest {
            Some((_, at, _)) if waited || now.duration_since(*at) >= SETTLE => return latest.map(|(.., diagnostics)| diagnostics),
            None if waited => return None,
            _ => thread::sleep(POLL),
        }
    }
}

fn is_error(diagnostic: &lsp::Diagnostic) -> bool {
    matches!(diagnostic.severity, None | Some(lsp::DiagnosticSeverity::ERROR))
}

fn message(diagnostic: &lsp::Diagnostic) -> &str {
    diagnostic.message.lines().next().unwrap_or_default().trim()
}

/// The errors of the old text, each with the lines of the new text it
/// would be on if the change left it in place.
fn placed_errors<'d>(old: &str, new: &str, before: &'d [lsp::Diagnostic]) -> Vec<(Range<u32>, &'d str)> {
    let errors: Vec<&lsp::Diagnostic> = before.iter().filter(|diagnostic| is_error(diagnostic)).collect();
    if errors.is_empty() {
        return Vec::new();
    }
    let options = DiffOptions { deadline: Some(Instant::now() + DIFF_BUDGET), ..DiffOptions::default() };
    let diff = Diff::new(old, new, &options);
    let lines = diff.old_lines().len();
    errors
        .into_iter()
        .filter_map(|diagnostic| {
            let line = diagnostic.range.start.line as usize;
            if line >= lines {
                return None;
            }
            let span = match diff.map_line(Side::Old, line) {
                LineMapping::Kept(at) => at..at + 1,
                // Its line went: the error may sit on either neighbour.
                LineMapping::Changed { replaced_by, .. } if replaced_by.is_empty() => {
                    replaced_by.start.saturating_sub(1)..replaced_by.start + 1
                }
                LineMapping::Changed { replaced_by, .. } => replaced_by,
            };
            Some((span.start as u32..span.end as u32, message(diagnostic)))
        })
        .collect()
}

/// The errors in `after` that no error of `before` accounts for (same
/// message, where that one would be now); each old error accounts for one.
fn new_errors<'d>(mut before: Vec<(Range<u32>, &str)>, after: &'d [lsp::Diagnostic]) -> Vec<&'d lsp::Diagnostic> {
    after
        .iter()
        .filter(|diagnostic| is_error(diagnostic))
        .filter(|diagnostic| {
            let line = diagnostic.range.start.line;
            let text = message(diagnostic);
            match before.iter().position(|(span, old)| span.contains(&line) && *old == text) {
                Some(index) => {
                    before.swap_remove(index);
                    false
                }
                None => true,
            }
        })
        .collect()
}

/// Whether 1-based `line` is on a changed range or within [`NEAR`] lines of one.
fn is_near(line: u32, changed: &[(u32, u32)]) -> bool {
    changed.iter().any(|&(first, last)| line + NEAR >= first && line <= last.saturating_add(NEAR))
}

/// "1 new error", "3 new errors".
fn new_errors_text(count: usize) -> String {
    if count == 1 { "1 new error".to_owned() } else { format!("{count} new errors") }
}

fn report_fixed(server: &str, path: &Path, fixed: usize, remaining: usize) -> EditCheck {
    let plural = if fixed == 1 { "error" } else { "errors" };
    let note = format!("{server}: resolved {fixed} {plural} ({remaining} remaining).\n[delta: diagnostics_delta=-{fixed} errors / +0 new]");
    let card = LspCard::Diagnostics {
        server: server.to_owned(),
        path: Some(path.to_path_buf()),
        errors: remaining as u32,
        warnings: 0,
        rows: Vec::new(),
    };
    EditCheck { note, card: ToolCard::Lsp(card) }
}

fn report(server: &str, path: &Path, rows: &[&lsp::Diagnostic], more: usize, fixed: usize) -> EditCheck {
    let shown: Vec<(u32, u32, String)> = rows
        .iter()
        .map(|diagnostic| (diagnostic.range.start.line + 1, diagnostic.range.start.character + 1, shorten(message(diagnostic))))
        .collect();
    let new_total = shown.len() + more;
    let mut note = if shown.is_empty() {
        format!("{server} reports {} in this file, away from the changed lines.", new_errors_text(more))
    } else {
        let mut note = format!("{server} reports new errors at the change:");
        for (line, _, text) in &shown {
            note.push_str(&format!("\nL{line}: {text}"));
        }
        if more > 0 {
            note.push_str(&format!("\n+{more} more new error{} in this file.", if more == 1 { "" } else { "s" }));
        }
        note
    };
    note.push_str(&format!("\n[delta: diagnostics_delta=-{fixed} errors / +{new_total} new]"));
    let card = LspCard::Diagnostics {
        server: server.to_owned(),
        path: Some(path.to_path_buf()),
        errors: (shown.len() + more) as u32,
        warnings: 0,
        rows: shown
            .into_iter()
            .map(|(line, col, message)| CardDiagnostic {
                severity: Severity::Error,
                location: Some(Place { path: path.to_path_buf(), line, col }),
                message,
            })
            .collect(),
    };
    EditCheck { note, card: ToolCard::Lsp(card) }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::sync::Mutex;

    use super::*;
    use crate::tools::{
        lsp::{EditCapture, FileReport, OpenDoc, Published, Pushed, Ready, Server},
        testing::Harness,
    };

    /// A server that is running (or not), had `before` published for the
    /// file, and publishes `after` once the text comes (or never).
    struct Fake {
        running: bool,
        was_open: bool,
        before: Vec<lsp::Diagnostic>,
        after: Option<Vec<lsp::Diagnostic>>,
        pushed: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(before: Vec<lsp::Diagnostic>, after: Option<Vec<lsp::Diagnostic>>) -> Self {
            Self { running: true, was_open: true, before, after, pushed: Mutex::default() }
        }
    }

    impl LspBackend for Fake {
        fn open(&self, _: &Path, _: &Path) -> Result<Ready<OpenDoc>, String> {
            unreachable!("a check never opens a file")
        }

        fn server(&self, _: Language, _: &Path) -> Result<Ready<Server>, String> {
            unreachable!("a check never asks for a server")
        }

        fn saved(&self, _: &OpenDoc) {}

        fn published(&self, _: &Path) -> Published {
            unreachable!("a check asks about its file only")
        }

        fn capture_edits(&self, _: &Server) -> EditCapture {
            unreachable!("a check runs no code actions")
        }

        fn push(&self, _: &Path, _: &Path, text: &str) -> Option<Pushed> {
            if !self.running {
                return None;
            }
            self.pushed.lock().unwrap().push(text.to_owned());
            let before = FileReport { generation: 3, diagnostics: self.before.clone() };
            Some(Pushed::new("fake-ls".into(), self.was_open, before, Box::new(|| {})))
        }

        fn report(&self, _: &Path, _: &Path) -> Option<FileReport> {
            if !self.running {
                return None;
            }
            Some(match &self.after {
                Some(after) => FileReport { generation: 4, diagnostics: after.clone() },
                None => FileReport { generation: 3, diagnostics: self.before.clone() },
            })
        }
    }

    fn error(line: u32, message: &str) -> lsp::Diagnostic {
        lsp::Diagnostic {
            range: lsp::Range::new(lsp::Position::new(line - 1, 4), lsp::Position::new(line - 1, 9)),
            severity: Some(lsp::DiagnosticSeverity::ERROR),
            message: message.into(),
            ..Default::default()
        }
    }

    const OLD: &str = "fn main() {\n    let a = 1;\n    let b = 2;\n    missing();\n}\n";
    /// OLD with a line put in after line 1.
    const NEW: &str = "fn main() {\n    let x = 0\n    let a = 1;\n    let b = 2;\n    missing();\n}\n";

    fn run(harness: &Harness, fake: &Fake, changed: &[(u32, u32)]) -> Option<EditCheck> {
        let path = harness.root.join("src/main.rs");
        check(fake, &harness.cx(), &path, Some(OLD), NEW, changed)
    }

    #[test]
    fn no_running_server_means_no_check() {
        let harness = Harness::new();
        let fake = Fake { running: false, ..Fake::new(Vec::new(), Some(vec![error(2, "expected `;`")])) };
        assert!(run(&harness, &fake, &[(2, 2)]).is_none());
        assert!(fake.pushed.lock().unwrap().is_empty());
    }

    #[test]
    fn a_new_error_at_the_change_is_reported() {
        let harness = Harness::new();
        let fake = Fake::new(Vec::new(), Some(vec![error(2, "expected `;`, found `let`\nsecond line")]));
        let check = run(&harness, &fake, &[(2, 2)]).unwrap();
        assert_eq!(
            check.note,
            "fake-ls reports new errors at the change:\nL2: expected `;`, found `let`\n[delta: diagnostics_delta=-0 errors / +1 new]"
        );
        assert_eq!(fake.pushed.lock().unwrap().as_slice(), [NEW.to_owned()]);
        let ToolCard::Lsp(LspCard::Diagnostics { server, path, errors, warnings, rows }) = check.card else { panic!("a diagnostics card") };
        assert_eq!((server.as_str(), errors, warnings), ("fake-ls", 1, 0));
        assert_eq!(path, Some(harness.root.join("src/main.rs")));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].severity, Severity::Error);
        assert_eq!(rows[0].message, "expected `;`, found `let`");
        assert_eq!(rows[0].location.as_ref().map(|place| (place.line, place.col)), Some((2, 5)));
    }

    #[test]
    fn an_error_the_file_had_is_not_new() {
        let harness = Harness::new();
        // `missing()` was line 4 and is line 5 now: the same error, moved.
        let fake = Fake::new(vec![error(4, "cannot find function `missing`")], Some(vec![error(5, "cannot find function `missing`")]));
        assert!(run(&harness, &fake, &[(2, 2)]).is_none());
        // Warnings never count.
        let mut warning = error(2, "unused variable");
        warning.severity = Some(lsp::DiagnosticSeverity::WARNING);
        let fake = Fake::new(Vec::new(), Some(vec![warning]));
        assert!(run(&harness, &fake, &[(2, 2)]).is_none());
    }

    #[test]
    fn errors_away_from_the_change_are_only_counted() {
        let harness = Harness::new();
        let fake = Fake::new(Vec::new(), Some(vec![error(40, "mismatched types"), error(50, "mismatched types")]));
        let check = run(&harness, &fake, &[(2, 2)]).unwrap();
        assert_eq!(
            check.note,
            "fake-ls reports 2 new errors in this file, away from the changed lines.\n[delta: diagnostics_delta=-0 errors / +2 new]"
        );
        let ToolCard::Lsp(LspCard::Diagnostics { errors, rows, .. }) = check.card else { panic!("a diagnostics card") };
        assert_eq!((errors, rows.len()), (2, 0));
        // A server that had only part of the old text can't tell them from old ones.
        let fake = Fake { was_open: false, ..Fake::new(Vec::new(), Some(vec![error(40, "mismatched types")])) };
        assert!(run(&harness, &fake, &[(2, 2)]).is_none());
    }

    #[test]
    fn rows_stop_at_five_and_the_rest_are_counted() {
        let harness = Harness::new();
        let mut after: Vec<lsp::Diagnostic> = (1..=7).rev().map(|line| error(line, &format!("problem {line}"))).collect();
        after.push(error(30, "far away"));
        let fake = Fake::new(Vec::new(), Some(after));
        let check = run(&harness, &fake, &[(3, 4)]).unwrap();
        assert_eq!(
            check.note,
            "fake-ls reports new errors at the change:\nL1: problem 1\nL2: problem 2\nL3: problem 3\nL4: problem 4\nL5: problem 5\n\
             +3 more new errors in this file.\n[delta: diagnostics_delta=-0 errors / +8 new]"
        );
    }

    #[test]
    fn the_setting_turns_it_off() {
        let harness = Harness::new();
        std::fs::write(harness.artifacts.join("config.json"), r#"{ "tools": { "editDiagnostics": false } }"#).unwrap();
        let fake = Fake::new(Vec::new(), Some(vec![error(2, "expected `;`")]));
        assert!(run(&harness, &fake, &[(2, 2)]).is_none());
        assert!(fake.pushed.lock().unwrap().is_empty());
    }

    #[test]
    fn abort_ends_the_wait_promptly() {
        let harness = Harness::new();
        // The server never publishes: only the abort ends the wait early.
        let fake = Fake::new(Vec::new(), None);
        let started = Instant::now();
        let check = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                harness.abort.abort();
            });
            run(&harness, &fake, &[(2, 2)])
        });
        assert!(check.is_none());
        assert!(started.elapsed() < Duration::from_millis(800), "took {:?}", started.elapsed());
        assert_eq!(fake.pushed.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_new_file_has_no_old_errors() {
        let harness = Harness::new();
        let path = harness.root.join("src/lib.rs");
        let fake = Fake::new(vec![error(1, "stale")], Some(vec![error(1, "stale")]));
        let found = check(&fake, &harness.cx(), &path, None, "fn f( {}\n", &[(1, 1)]).unwrap();
        assert_eq!(found.note, "fake-ls reports new errors at the change:\nL1: stale\n[delta: diagnostics_delta=-0 errors / +1 new]");
        // Files no server covers are never pushed.
        let fake = Fake::new(Vec::new(), Some(vec![error(1, "x")]));
        assert!(check(&fake, &harness.cx(), &harness.root.join("notes.md"), None, "# x\n", &[(1, 1)]).is_none());
        assert!(fake.pushed.lock().unwrap().is_empty());
    }

    #[test]
    fn resolving_errors_reports_causal_delta() {
        let harness = Harness::new();
        let fake = Fake::new(vec![error(2, "expected `;`"), error(4, "cannot find value `z`")], Some(Vec::new()));
        let found = run(&harness, &fake, &[(2, 4)]).expect("fixed errors report delta");
        assert!(found.note.contains("[delta: diagnostics_delta=-2 errors / +0 new]"), "{}", found.note);
    }
}
