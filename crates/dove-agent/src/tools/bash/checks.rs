//! Test, build and checker commands.
//!
//! - A run that passed is summed up: its counts and timing lines instead of
//!   the whole log (which is saved, for `read`). Only when the check is the
//!   whole command line (its exit status is the check's) and nothing in the
//!   output reports a failure; anything else keeps the usual view.
//! - A check inside a longer line (`cargo test 2>&1 | tail -40`, `a && b`)
//!   reports its own exit status in a footer, which the pipe would hide.
//! - [`CheckRuns`] notices a check run again on a tree nothing changed since
//!   its last run.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::UNIX_EPOCH,
};

use regex::Regex;

use super::{
    render::{Line, clean},
    sink::{Body, Captured, count_lines},
};

/// Output shorter than this is shown whole: summing it up saves little.
pub(crate) const MIN_LINES: usize = 25;
/// The summary lines shown at most (the last ones: summaries come last).
const MAX_LINES: usize = 30;
/// Their widest.
const MAX_LINE_BYTES: usize = 300;
/// The environment variable naming the file the checks' exit statuses go to.
pub(crate) const STATUS_ENV: &str = "DOVE_CHECK_STATUS";
/// Files a tree outside git may hold for [`fingerprint`] to stat them all.
const MAX_FILES: usize = 5_000;
/// Check runs remembered per agent.
const MAX_RUNS: usize = 64;

/// Test runners, build tools and type checkers, as a command line names them.
static CHECK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)(^|[\s;&|(])(
            cargo\s+(\+\S+\s+)?(test|t|build|b|check|c|clippy|nextest)\b
          | pytest\b | py\.test\b | python[\d.]*\s+(-\S+\s+)*-m\s+(pytest|unittest)\b
          | (npm|pnpm|yarn|bun)\s+(run\s+)?(test|build|check|typecheck|lint)\b
          | npx\s+(jest|vitest|tsc|mocha|playwright|eslint)\b
          | jest\b | vitest\b | tsc\b | mocha\b
          | go\s+(test|build|vet)\b | node\s+--test\b | deno\s+test\b | bun\s+test\b
          | ctest\b | cmake\s+--build\b | make\b | ninja\b | msbuild\b
          | dotnet\s+(test|build)\b | mvn\b | gradlew?\b | zig\s+build\b | meson\s+(test|compile)\b
        )",
    )
    .expect("check pattern")
});

/// The lines that say how a run went: counts, totals, durations.
static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
            test\s+result:
          | \b\d+\s+(passed|passing|failed|failing|skipped|pending|errors?|warnings?|tests?|suites?|deselected|xfailed|xpassed|ignored|todo|snapshots?)\b
          | \b\d+\s+(error|warning)\(s\)
          | ^\s*(tests?|test\s+suites|test\s+files|snapshots|time|duration)\s*: | ^\s*ran\s+\d+\s+tests?\b
          | ^ok\s+\S+\s+[\d.]+m?s
          | ^\#\s+(tests|suites|pass|fail|cancelled|skipped|todo|duration_ms)\s+\d
          | \bfinished\b.*\bin\s+[\d.]+\s*m?s
          | ^=+\s.*\bin\s+[\d.]+s\b.*=+$
          | build\s+succeeded | build\s+successful | compiled\s+successfully | \bbuilt\s+in\s+[\d.]+
        ",
    )
    .expect("summary pattern")
});

/// What reports a failure in a check's output: `FAILED`, a count of
/// failures or errors, rustc's `error[E…]`, `Error:`, a panic, a Python
/// traceback; and `failed` (see [`FAILED_WORD`]).
static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
            \bFAILED\b
          | \b[1-9]\d*\s+(failed|failing|failures?|errors?)\b
          | \berror\[ | \bError: | ^error: | \bpanicked\s+at\b | ^Traceback\s+\(most\s+recent\s+call\s+last\)
        ",
    )
    .expect("failure pattern")
});

/// `failed` as a word; a failure unless it counts none (`0 failed`).
static FAILED_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bfailed\b").expect("failed pattern"));

/// A count of failed tests in a run's output.
static FAILED_COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b([1-9]\d*)\s+(failed|failing)\b").expect("failed-count pattern"));

/// A count of passed tests in a run's output.
static PASSED_COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\d+)\s+(passed|passing)\b").expect("passed-count pattern"));

/// Structured causal delta footer for a check run (tests/build pass/fail counts
/// and whether the tree was unchanged since the previous identical check).
pub(crate) fn causal_delta(command: &str, output: &str, failed: bool, unchanged: bool) -> Option<String> {
    if !is_check(command) {
        return None;
    }
    let output_failed = reports_failure(output);
    let any_failed = failed || output_failed;
    // For piped/compound commands (e.g. `cargo test | tail -n 1`) whose outer
    // exit code is 0, don't claim `passed` unless we actually observed test counts
    // or failure signals.
    if !is_whole_check(command) && !any_failed {
        let mut passed_total: usize = 0;
        let mut failed_total: usize = 0;
        let mut saw_counts = false;
        collect_summary_counts(output, &mut passed_total, &mut failed_total, &mut saw_counts);
        if !saw_counts {
            return None;
        }
        let status = if failed_total > 0 { "failed" } else { "passed" };
        return Some(format!("[delta: tests_delta={status} ({passed_total} passed, {failed_total} failed), unchanged={unchanged}]"));
    }
    if unchanged {
        let status = if any_failed { "failed" } else { "passed" };
        return Some(format!("[delta: check_delta={status}, unchanged=true]"));
    }
    let mut passed_total: usize = 0;
    let mut failed_total: usize = 0;
    let mut saw_counts = false;
    collect_summary_counts(output, &mut passed_total, &mut failed_total, &mut saw_counts);
    let status = if any_failed || failed_total > 0 { "failed" } else { "passed" };
    if saw_counts {
        Some(format!("[delta: tests_delta={status} ({passed_total} passed, {failed_total} failed), unchanged={unchanged}]"))
    } else {
        Some(format!("[delta: check_delta={status}, unchanged={unchanged}]"))
    }
}

fn collect_summary_counts(output: &str, passed_total: &mut usize, failed_total: &mut usize, saw_counts: &mut bool) {
    for line in output.lines() {
        let trimmed = line.trim();
        if !SUMMARY.is_match(trimmed) {
            continue;
        }
        // Jest/Vitest print both `Test Suites:` / `Test Files:` and `Tests:`;
        // skip suite/file rollup lines so individual test counts aren't doubled.
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("test suites:") || lower.starts_with("test files:") {
            continue;
        }
        for cap in PASSED_COUNT.captures_iter(trimmed) {
            if let Ok(n) = cap[1].parse::<usize>() {
                *passed_total = passed_total.saturating_add(n);
                *saw_counts = true;
            }
        }
        for cap in FAILED_COUNT.captures_iter(trimmed) {
            if let Ok(n) = cap[1].parse::<usize>() {
                *failed_total = failed_total.saturating_add(n);
                *saw_counts = true;
            }
        }
    }
}

/// Timings and artifact ids: what differs between two runs of the same
/// checks on the same files.
static VOLATILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b\d+(\.\d+)?\s*(ms|µs|us|ns|s|sec|secs|seconds?|min|m)\b|artifact://\S+").expect("volatile pattern")
});

/// Whether `command` runs tests, a build or a checker.
pub(crate) fn is_check(command: &str) -> bool {
    match parts(command) {
        Some(parts) => parts.iter().any(|part| runs_check(part.text)),
        None => compound_runs_check(command),
    }
}

/// Shell keywords that directly precede a command on the same line without a
/// separator (`if cargo test`, `then pytest`, `while ! pytest`, `do make`).
const COMMAND_INTRO_KEYWORDS: [&str; 8] = ["if", "elif", "then", "else", "while", "until", "do", "coproc"];

/// Fallback check detector for compound commands, subshells, and command
/// substitutions that [`parts`] declines to instrument: strips quoted literal
/// text, `#` comments, and heredoc bodies (while preserving code inside
/// `$(...)` and backtick substitutions as separate commands), then tests each
/// simple command boundary with [`runs_check`].
fn compound_runs_check(command: &str) -> bool {
    let sanitized = strip_shell_non_code(command);
    split_sanitized_segments(&sanitized).into_iter().any(runs_check_segment)
}

fn runs_check_segment(segment: &str) -> bool {
    let mut rest = segment.trim_start();
    loop {
        let word = rest.split_whitespace().next().unwrap_or_default();
        if COMMAND_INTRO_KEYWORDS.contains(&word) {
            rest = rest[word.len()..].trim_start();
        } else {
            break;
        }
    }
    runs_check(rest)
}

/// Strip single/double-quoted literal contents, `#` comments, parameter
/// expansions (`${...}`), and heredoc bodies while emitting executable code
/// inside subshells, brace groups, `$(...)`, and backticks separated by `;`.
fn strip_shell_non_code(command: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Code { close_paren: bool },
        DoubleQuote,
        Backtick,
    }

    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut stack = vec![Mode::Code { close_paren: false }];
    let mut pending_heredocs: Vec<(String, bool)> = Vec::new();
    let mut at = 0;

    while at < bytes.len() {
        let mode = *stack.last().unwrap_or(&Mode::Code { close_paren: false });
        match mode {
            Mode::DoubleQuote => match bytes[at] {
                b'\\' => {
                    at += 1;
                    if at < bytes.len() {
                        at += command[at..].chars().next().map_or(0, char::len_utf8);
                    }
                }
                b'"' => {
                    stack.pop();
                    at += 1;
                }
                b'$' if bytes.get(at + 1) == Some(&b'(') => {
                    out.push(';');
                    stack.push(Mode::Code { close_paren: true });
                    at += 2;
                }
                b'`' => {
                    out.push(';');
                    stack.push(Mode::Backtick);
                    at += 1;
                }
                _ => at += command[at..].chars().next().map_or(1, char::len_utf8),
            },
            Mode::Code { .. } | Mode::Backtick => {
                let in_backtick = mode == Mode::Backtick;
                let close_paren = mode == Mode::Code { close_paren: true };
                match bytes[at] {
                    b'`' if in_backtick => {
                        stack.pop();
                        out.push(';');
                        at += 1;
                    }
                    b'`' => {
                        out.push(';');
                        stack.push(Mode::Backtick);
                        at += 1;
                    }
                    b'\'' => {
                        out.push_str("\"\"");
                        at += 1;
                        match command[at..].find('\'') {
                            Some(end) => at += end + 1,
                            None => at = bytes.len(),
                        }
                    }
                    b'"' => {
                        out.push_str("\"\"");
                        stack.push(Mode::DoubleQuote);
                        at += 1;
                    }
                    b'\\' => {
                        at += 1;
                        if at < bytes.len() {
                            if bytes[at] == b'\n' {
                                at += 1;
                            } else {
                                out.push('_');
                                at += command[at..].chars().next().map_or(0, char::len_utf8);
                            }
                        }
                    }
                    b'$' if bytes.get(at + 1) == Some(&b'(') => {
                        out.push(';');
                        stack.push(Mode::Code { close_paren: true });
                        at += 2;
                    }
                    b'$' if bytes.get(at + 1) == Some(&b'{') => {
                        out.push_str("\"\"");
                        at = skip_param_expansion(command, at);
                    }
                    b'(' => {
                        out.push(';');
                        stack.push(Mode::Code { close_paren: true });
                        at += 1;
                    }
                    b')' => {
                        out.push(';');
                        if !in_backtick && close_paren {
                            stack.pop();
                        }
                        at += 1;
                    }
                    b'{' | b'}' => {
                        out.push(';');
                        at += 1;
                    }
                    b'<' if bytes.get(at + 1) == Some(&b'<') => {
                        if bytes.get(at + 2) == Some(&b'<') {
                            out.push_str("<<<");
                            at += 3;
                        } else {
                            let (next, heredoc) = parse_heredoc_delim(command, at + 2);
                            if let Some(heredoc) = heredoc {
                                pending_heredocs.push(heredoc);
                            }
                            out.push(' ');
                            at = next;
                        }
                    }
                    b'#' if at == 0
                        || matches!(bytes[at - 1], b' ' | b'\t' | b'\n' | b'\r' | b';' | b'&' | b'|' | b'(' | b'{' | b')' | b'}') =>
                    {
                        while at < bytes.len() && bytes[at] != b'\n' {
                            at += 1;
                        }
                    }
                    b'\n' => {
                        out.push('\n');
                        at += 1;
                        for (delim, strip_tabs) in std::mem::take(&mut pending_heredocs) {
                            while at < bytes.len() {
                                let line_end = command[at..].find('\n').map_or(bytes.len(), |off| at + off);
                                let raw = command[at..line_end].trim_end_matches('\r');
                                let candidate = if strip_tabs { raw.trim_start_matches('\t') } else { raw };
                                at = (line_end + 1).min(bytes.len());
                                if candidate == delim {
                                    break;
                                }
                            }
                        }
                    }
                    _ => {
                        let ch = command[at..].chars().next().expect("in bounds");
                        out.push(ch);
                        at += ch.len_utf8();
                    }
                }
            }
        }
    }
    out
}

/// Skip `${...}` starting at `$`, respecting nested braces and quotes.
fn skip_param_expansion(command: &str, start: usize) -> usize {
    let bytes = command.as_bytes();
    let mut at = start + 2;
    let mut depth = 1usize;
    while at < bytes.len() && depth > 0 {
        match bytes[at] {
            b'\\' => {
                at += 1;
                if at < bytes.len() {
                    at += command[at..].chars().next().map_or(0, char::len_utf8);
                }
            }
            b'\'' => {
                at += 1;
                match command[at..].find('\'') {
                    Some(end) => at += end + 1,
                    None => return bytes.len(),
                }
            }
            b'"' => {
                at += 1;
                while at < bytes.len() {
                    match bytes[at] {
                        b'"' => {
                            at += 1;
                            break;
                        }
                        b'\\' => {
                            at += 1;
                            if at < bytes.len() {
                                at += command[at..].chars().next().map_or(0, char::len_utf8);
                            }
                        }
                        _ => at += command[at..].chars().next().map_or(1, char::len_utf8),
                    }
                }
            }
            b'{' => {
                depth += 1;
                at += 1;
            }
            b'}' => {
                depth -= 1;
                at += 1;
            }
            _ => at += command[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    at
}

/// Parse the delimiter word following `<<`, returning the index after it and
/// `(delimiter, strip_leading_tabs)` when non-empty.
fn parse_heredoc_delim(command: &str, mut at: usize) -> (usize, Option<(String, bool)>) {
    let bytes = command.as_bytes();
    let strip_tabs = bytes.get(at) == Some(&b'-');
    if strip_tabs {
        at += 1;
    }
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t') {
        at += 1;
    }
    let mut delim = String::new();
    while at < bytes.len() {
        match bytes[at] {
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>' => break,
            b'\'' => {
                at += 1;
                let end = command[at..].find('\'').map_or(bytes.len(), |off| at + off);
                delim.push_str(&command[at..end]);
                at = (end + 1).min(bytes.len());
            }
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    if bytes[at] == b'\\' && at + 1 < bytes.len() {
                        at += 1;
                    }
                    let ch = command[at..].chars().next().expect("in bounds");
                    delim.push(ch);
                    at += ch.len_utf8();
                }
                if at < bytes.len() {
                    at += 1;
                }
            }
            b'\\' => {
                at += 1;
                if at < bytes.len() {
                    let ch = command[at..].chars().next().expect("in bounds");
                    delim.push(ch);
                    at += ch.len_utf8();
                }
            }
            _ => {
                let ch = command[at..].chars().next().expect("in bounds");
                delim.push(ch);
                at += ch.len_utf8();
            }
        }
    }
    (at, (!delim.is_empty()).then_some((delim, strip_tabs)))
}

/// Split sanitized shell code into trimmed simple-command segments at command
/// boundaries (`\n`, `;`, `|`, `||`, `|&`, `&`, `&&`), preserving redirections.
fn split_sanitized_segments(sanitized: &str) -> Vec<&str> {
    let bytes = sanitized.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < bytes.len() {
        let sep = match bytes[at] {
            b'\n' | b';' => Some(1),
            b'|' => {
                if at > 0 && bytes[at - 1] == b'>' {
                    None
                } else if matches!(bytes.get(at + 1), Some(b'|' | b'&')) {
                    Some(2)
                } else {
                    Some(1)
                }
            }
            b'&' => {
                if (at > 0 && matches!(bytes[at - 1], b'>' | b'<')) || bytes.get(at + 1) == Some(&b'>') {
                    None
                } else if bytes.get(at + 1) == Some(&b'&') {
                    Some(2)
                } else {
                    Some(1)
                }
            }
            _ => None,
        };
        if let Some(width) = sep {
            let segment = sanitized[start..at].trim();
            if !segment.is_empty() {
                out.push(segment);
            }
            at += width;
            start = at;
        } else {
            at += 1;
        }
    }
    let tail = sanitized[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Whether `command` is one check and nothing else: no pipe, `;`, `&&`,
/// `||` or `&` that would make its exit status another command's.
pub(crate) fn is_whole_check(command: &str) -> bool {
    parts(command).is_some_and(|parts| parts.len() == 1 && matches!(parts[0].then, Then::End | Then::Next) && runs_check(parts[0].text))
}

/// Whether the output reports a failure (`FAILED`, `3 failed`, a panic, …).
pub(crate) fn reports_failure(text: &str) -> bool {
    text.lines().any(line_reports_failure)
}

fn line_reports_failure(line: &str) -> bool {
    FAILURE.is_match(line)
        || FAILED_WORD.find_iter(line).any(|found| {
            let before = line[..found.start()].trim_end();
            let count = &before[before.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
            count != "0"
        })
}

/// Whether a `[check: …]` footer line produced by [`footers`] reports a
/// non-zero exit (a failed check).
pub(crate) fn footer_failed(line: &str) -> bool {
    line.starts_with(FOOTER) && line.rsplit_once('`').is_some_and(|(_, tail)| !tail.starts_with(" exited 0 (passed)]"))
}

/// What a check call showed: `Some(true)` when the checks it ran passed,
/// `Some(false)` when one failed, `None` for a command that runs no check
/// and for one still running, handed over as a service: nothing has
/// passed or failed yet.
pub(crate) fn outcome(command: &str, output: &str, is_error: bool) -> Option<bool> {
    if !is_check(command) || output.starts_with(super::STILL_RUNNING) {
        return None;
    }
    let footers: Vec<&str> = output.lines().filter(|line| line.starts_with(FOOTER)).collect();
    if !footers.is_empty() {
        return Some(!is_error && !footers.iter().any(|line| footer_failed(line)));
    }
    Some(!is_error && !reports_failure(output))
}

/// The output's lines, cleaned as the view shows them.
fn lines(captured: &Captured) -> Vec<Line> {
    match &captured.body {
        Body::Whole(text) => clean(text, 1, false),
        Body::Split { head, tail } => {
            let mut lines = clean(head, 1, true);
            let first = captured.lines.saturating_sub(count_lines(tail)) + 1;
            lines.extend(clean(tail, first, false));
            lines
        }
    }
}

/// The summary of a passing run's output: its count and timing lines, the
/// last [`MAX_LINES`] of them. `None` when it has none, or when a line
/// reports a failure (the usual view then shows it).
pub(crate) fn summary(captured: &Captured) -> Option<String> {
    let lines = lines(captured);
    if lines.iter().any(|line| line_reports_failure(&line.text)) {
        return None;
    }
    let mut found: Vec<String> = Vec::new();
    for line in &lines {
        let text = line.text.trim_end();
        if text.trim().is_empty() || !SUMMARY.is_match(text) {
            continue;
        }
        let (text, _) = crate::tools::util::truncate_bytes(text, MAX_LINE_BYTES);
        if found.last().is_none_or(|last| *last != text) {
            found.push(text.into_owned());
        }
    }
    if found.is_empty() {
        return None;
    }
    let skip = found.len().saturating_sub(MAX_LINES);
    Some(found[skip..].join("\n"))
}

/// The last count of failed tests the output names.
fn failed_count(captured: &Captured) -> Option<String> {
    lines(captured).iter().rev().find_map(|line| FAILED_COUNT.captures(&line.text).map(|found| found[1].to_owned()))
}

// ----- the command line, split -------------------------------------------------

/// What follows a simple command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Then {
    Pipe,
    And,
    Or,
    Next,
    Background,
    End,
}

/// One simple command of a command line: its text (trimmed) and where it
/// sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Part<'a> {
    pub text: &'a str,
    pub start: usize,
    pub then: Then,
}

/// Words that open or continue a compound command: a line holding one is
/// not a list of simple commands.
const KEYWORDS: [&str; 15] =
    ["if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac", "select", "function", "[["];

/// `line` split into its simple commands, at the separators outside quotes.
/// `None` for anything the split can't be sure of: subshells, groups,
/// compound commands, command substitution, here-documents, unbalanced
/// quotes.
pub(crate) fn parts(line: &str) -> Option<Vec<Part<'_>>> {
    fn push<'a>(line: &'a str, parts: &mut Vec<Part<'a>>, from: usize, to: usize, then: Then) {
        let raw = &line[from..to];
        let text = raw.trim();
        if !text.is_empty() {
            let start = from + (raw.len() - raw.trim_start().len());
            parts.push(Part { text, start, then });
        }
    }
    let bytes = line.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    // Where a comment cut the current command's text short.
    let mut end: Option<usize> = None;
    let mut at = 0;
    while at < bytes.len() {
        let c = bytes[at];
        // Inside a comment: skip to the end of the line.
        if end.is_some() && c != b'\n' {
            at += 1;
            continue;
        }
        match c {
            b'\'' => at += 1 + line[at + 1..].find('\'')?,
            b'"' => {
                at += 1;
                loop {
                    match *bytes.get(at)? {
                        b'"' => break,
                        b'\\' => at += 1,
                        b'`' => return None,
                        b'$' if bytes.get(at + 1) == Some(&b'(') => return None,
                        _ => {}
                    }
                    at += 1;
                }
            }
            b'\\' => at += 1,
            b'`' | b'(' | b')' | b'{' | b'}' => return None,
            b'$' => match bytes.get(at + 1) {
                Some(b'(') => return None,
                Some(b'{') => at += 1 + line[at + 1..].find('}')?,
                _ => {}
            },
            b'<' if bytes.get(at + 1) == Some(&b'<') => return None,
            b'#' if at == 0 || bytes[at - 1].is_ascii_whitespace() || b";&|".contains(&bytes[at - 1]) => end = Some(at),
            b'\n' => {
                push(line, &mut parts, start, end.take().unwrap_or(at), Then::Next);
                start = at + 1;
            }
            b';' => {
                if bytes.get(at + 1) == Some(&b';') {
                    return None;
                }
                push(line, &mut parts, start, at, Then::Next);
                start = at + 1;
            }
            b'|' => {
                // `>|` is a redirection.
                if at > 0 && bytes[at - 1] == b'>' {
                    at += 1;
                    continue;
                }
                let (then, width) = match bytes.get(at + 1) {
                    Some(b'|') => (Then::Or, 2),
                    Some(b'&') => (Then::Pipe, 2),
                    _ => (Then::Pipe, 1),
                };
                push(line, &mut parts, start, at, then);
                at += width;
                start = at;
                continue;
            }
            b'&' => {
                // `>&2`, `2>&1`, `&>file`, `&>>file` are redirections.
                if (at > 0 && matches!(bytes[at - 1], b'>' | b'<')) || bytes.get(at + 1) == Some(&b'>') {
                    at += 1;
                    continue;
                }
                let (then, width) = if bytes.get(at + 1) == Some(&b'&') { (Then::And, 2) } else { (Then::Background, 1) };
                push(line, &mut parts, start, at, then);
                at += width;
                start = at;
                continue;
            }
            _ => {}
        }
        at += 1;
    }
    push(line, &mut parts, start, end.unwrap_or(line.len()), Then::End);
    let compound = parts.iter().any(|part| part.text.split_whitespace().next().is_some_and(|word| KEYWORDS.contains(&word)));
    (!compound).then_some(parts)
}

// ----- the exit status of a check inside a longer line --------------------------

/// The footer lines start with this.
const FOOTER: &str = "[check: ";

/// The shell function that records a check's exit status and returns it, so
/// `&&`, `||` and the pipe see the same status as before.
const RECORDER: &str = "__dove_check() { printf '%s %s\\n' \"$2\" \"$1\" >> \"$DOVE_CHECK_STATUS\"; return \"$1\"; }\n";

/// A bash command line with each check in it wrapped to record its exit
/// status, and the checks' texts in order. `None` when the line is one
/// check (its exit status is already the check's), runs none, or can't be
/// split safely.
pub(crate) fn instrument(line: &str) -> Option<(String, Vec<String>)> {
    let parts = parts(line)?;
    if parts.len() < 2 {
        return None;
    }
    let checks: Vec<&Part> = parts.iter().filter(|part| runs_check(part.text)).collect();
    if checks.is_empty() {
        return None;
    }
    let mut out = String::from(RECORDER);
    let mut copied = 0;
    for (index, part) in checks.iter().enumerate() {
        out.push_str(&line[copied..part.start]);
        out.push_str(&format!("{{ {}; __dove_check $? {index}; }}", part.text));
        copied = part.start + part.text.len();
    }
    out.push_str(&line[copied..]);
    Some((out, checks.iter().map(|part| part.text.to_owned()).collect()))
}

/// Whether a simple command's program is a check (after variable
/// assignments and `time`, `!`, `env`, `uv run`, `poetry run`, `pipenv run`),
/// not just a line that names one (`echo "cargo test"`).
fn runs_check(command: &str) -> bool {
    let mut rest = command.trim_start();
    loop {
        let token_len = shell_token_len(rest);
        let token = &rest[..token_len];
        let skip = if ["time", "!", "env"].contains(&token) || is_env_assignment(token) {
            token_len
        } else if let Some(after) = ["uv run", "poetry run", "pipenv run"]
            .iter()
            .find_map(|runner| rest.strip_prefix(runner).filter(|after| after.starts_with(char::is_whitespace)))
        {
            rest.len() - after.len()
        } else {
            break;
        };
        rest = rest[skip..].trim_start();
    }
    CHECK.find(rest).is_some_and(|found| found.start() == 0)
}

/// Byte length of the leading shell word in `s`, keeping quoted segments intact
/// so env assignments with spaces (`FOO="a b" pytest`) skip as one token.
fn shell_token_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b' ' | b'\t' | b'\r' | b'\n' => break,
            b'\\' => {
                at += 1;
                if at < bytes.len() {
                    at += s[at..].chars().next().map_or(0, char::len_utf8);
                }
            }
            b'\'' => {
                at += 1;
                match s[at..].find('\'') {
                    Some(end) => at += end + 1,
                    None => return bytes.len(),
                }
            }
            b'"' => {
                at += 1;
                while at < bytes.len() {
                    match bytes[at] {
                        b'"' => {
                            at += 1;
                            break;
                        }
                        b'\\' => {
                            at += 1;
                            if at < bytes.len() {
                                at += s[at..].chars().next().map_or(0, char::len_utf8);
                            }
                        }
                        _ => at += s[at..].chars().next().map_or(1, char::len_utf8),
                    }
                }
            }
            _ => at += s[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    at
}

/// Whether `token` is a shell environment variable assignment (`NAME=...`).
fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else { return false };
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphabetic() || first == b'_') && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The footer lines for the statuses recorded in `status` (one `index
/// code` per line): which check exited how, and how many tests failed when
/// the output says so for the only check.
pub(crate) fn footers(checks: &[String], status: &str, captured: &Captured) -> Vec<String> {
    let mut seen: Vec<(usize, i32)> = Vec::new();
    for line in status.lines() {
        let mut fields = line.split_whitespace();
        let (Some(Ok(index)), Some(Ok(code))) = (fields.next().map(str::parse), fields.next().map(str::parse)) else {
            continue;
        };
        if index < checks.len() && !seen.contains(&(index, code)) {
            seen.push((index, code));
        }
    }
    let count = (checks.len() == 1).then(|| failed_count(captured)).flatten();
    seen.iter()
        .map(|&(index, code)| {
            let (name, _) = crate::tools::util::truncate_bytes(&checks[index], 80);
            let verdict = if code == 0 { "passed".to_owned() } else { "failed".to_owned() };
            match count.as_deref().filter(|_| code != 0) {
                Some(count) => format!("{FOOTER}`{name}` exited {code} ({verdict}) · {count} failed]"),
                None => format!("{FOOTER}`{name}` exited {code} ({verdict})]"),
            }
        })
        .collect()
}

// ----- the same check again, on the same files ----------------------------------

/// The check runs of one agent: what the tree looked like after each and
/// what it printed, to tell when the same check runs again on files nothing
/// changed since.
#[derive(Default)]
pub struct CheckRuns {
    step: AtomicU64,
    runs: Mutex<HashMap<(PathBuf, String), Run>>,
}

struct Run {
    /// The tree after the run.
    after: u64,
    step: u64,
    /// Its output without timings.
    output: String,
}

/// A check about to run, as [`CheckRuns::before`] found it.
pub(crate) struct Pending {
    key: (PathBuf, String),
    /// The step of the last run on the same tree.
    pub unchanged_since: Option<u64>,
    previous_output: Option<String>,
}

impl CheckRuns {
    /// The agent's current step (its tool batches so far), set by the agent
    /// loop before each batch.
    pub fn set_step(&self, step: u64) {
        self.step.store(step, Ordering::Relaxed);
    }

    /// Before `line` runs in `dir`: whether the tree is as its last run of
    /// the same line left it.
    pub(crate) fn before(&self, dir: &Path, line: &str) -> Pending {
        let key = (dir.to_path_buf(), line.trim().to_owned());
        let last = {
            let runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
            runs.get(&key).map(|run| (run.after, run.step, run.output.clone()))
        };
        let (unchanged_since, previous_output) = match last {
            Some((after, step, output)) if fingerprint(dir) == Some(after) => (Some(step), Some(output)),
            _ => (None, None),
        };
        Pending { key, unchanged_since, previous_output }
    }

    /// After the run: remember the tree it left and its output. Returns
    /// whether the output is the one the same files gave last time.
    pub(crate) fn after(&self, pending: &Pending, output: &str) -> bool {
        let output = VOLATILE.replace_all(output, "").into_owned();
        let same = pending.previous_output.as_deref() == Some(output.as_str());
        let after = fingerprint(&pending.key.0);
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        match after {
            Some(after) => {
                if runs.len() >= MAX_RUNS && !runs.contains_key(&pending.key) {
                    let oldest = runs.iter().min_by_key(|(_, run)| run.step).map(|(key, _)| key.clone());
                    runs.remove(&oldest.expect("full"));
                }
                runs.insert(pending.key.clone(), Run { after, step: self.step.load(Ordering::Relaxed), output });
            }
            None => {
                runs.remove(&pending.key);
            }
        }
        same
    }
}

/// The state of the files a check reads: in a git work tree, `git status`
/// (HEAD, and every changed or untracked file with its size and time);
/// elsewhere every file under `dir` with its size and time (gitignored ones
/// left out). `None` when it can't be told (git failed, too many files).
fn fingerprint(dir: &Path) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    match git_root(dir) {
        Some(root) => {
            let args = ["--no-optional-locks", "status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"];
            let text = crate::subagent::isolation::git(dir, &args).ok()?;
            text.hash(&mut hasher);
            let mut records = text.split('\0');
            while let Some(record) = records.next() {
                let path = match record.split_at_checked(2) {
                    Some(("1 ", _)) => record.splitn(9, ' ').nth(8),
                    Some(("2 ", _)) => {
                        let path = record.splitn(10, ' ').nth(9);
                        records.next();
                        path
                    }
                    Some(("u ", _)) => record.splitn(11, ' ').nth(10),
                    Some(("? ", rest)) => Some(rest),
                    _ => None,
                };
                if let Some(path) = path {
                    stamp(&root.join(path), &mut hasher);
                }
            }
        }
        None => {
            let mut files = 0;
            for entry in ignore::WalkBuilder::new(dir).hidden(false).build() {
                let entry = entry.ok()?;
                if entry.file_type().is_some_and(|kind| kind.is_file()) {
                    files += 1;
                    if files > MAX_FILES {
                        return None;
                    }
                    entry.path().hash(&mut hasher);
                    stamp(entry.path(), &mut hasher);
                }
            }
        }
    }
    Some(hasher.finish())
}

/// The folder holding `.git`, at or above `dir`.
fn git_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|dir| dir.join(".git").exists()).map(Path::to_path_buf)
}

fn stamp(path: &Path, hasher: &mut DefaultHasher) {
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(hasher);
        if let Ok(modified) = meta.modified() {
            modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().hash(hasher);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn test_and_build_commands_are_recognised() {
        for command in [
            "cargo test -p parser",
            "cd app && npm test",
            "python -m pytest -q",
            "pytest tests/",
            "npx tsc --noEmit",
            "go test ./...",
            "node --test",
            "cmake --build build && ctest --output-on-failure",
            "dotnet build",
        ] {
            assert!(is_check(command), "{command}");
        }
        for command in ["git status", "ls -la", "cat Makefile", "npm install", "echo test"] {
            assert!(!is_check(command), "{command}");
        }
    }

    #[test]
    fn only_a_check_that_is_the_whole_line_counts_as_one() {
        for command in ["cargo test -p parser", "RUST_LOG=1 cargo test 2>&1", "python -m pytest -q >out.txt 2>&1", "pytest -x # fast"] {
            assert!(is_whole_check(command), "{command}");
        }
        for command in [
            "cargo test 2>&1 | tail -60",
            "cargo test | grep result",
            "pytest; echo done",
            "cargo build && cargo test",
            "pytest || true",
            "pytest &",
            "echo $(pytest)",
            "git status",
        ] {
            assert!(!is_whole_check(command), "{command}");
        }
    }

    #[test]
    fn a_line_splits_at_its_separators_and_nowhere_else() {
        fn texts(line: &str) -> Option<Vec<(&str, Then)>> {
            parts(line).map(|parts| parts.iter().map(|part| (part.text, part.then)).collect())
        }
        assert_eq!(
            texts("cargo test 2>&1 | tail -60 && echo 'a | b; c' >&2; ls &>/dev/null || x\nnext # a; comment\nlast &"),
            Some(vec![
                ("cargo test 2>&1", Then::Pipe),
                ("tail -60", Then::And),
                ("echo 'a | b; c' >&2", Then::Next),
                ("ls &>/dev/null", Then::Or),
                ("x", Then::Next),
                ("next", Then::Next),
                ("last", Then::Background),
            ])
        );
        assert_eq!(texts("echo \"${HOME}/x | y\" |& cat"), Some(vec![("echo \"${HOME}/x | y\"", Then::Pipe), ("cat", Then::End)]));
        for unsure in [
            "(cd a && pytest)",
            "echo $(pytest)",
            "echo `pytest`",
            "cat <<EOF\nx\nEOF",
            "{ pytest; }",
            "echo 'open",
            "case x in a) ;; esac",
        ] {
            assert_eq!(parts(unsure), None, "{unsure}");
        }
    }

    fn whole(text: &str) -> Captured {
        let mut sink = super::super::sink::Sink::new(std::env::temp_dir().join("dove-checks-test-unused.log"));
        sink.push(text);
        sink.finish()
    }

    #[test]
    fn a_passing_run_is_summed_up_by_its_count_and_timing_lines() {
        let mut log = String::from(
            "   Compiling parser v0.1.0\n    Finished `test` profile [unoptimized] target(s) in 4.20s\n     Running unittests src/lib.rs\n\nrunning 40 tests\n",
        );
        for n in 0..40 {
            log.push_str(&format!("test tests::case_{n} ... ok\n"));
        }
        log.push_str("\ntest result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.31s\n");
        let found = summary(&whole(&log)).unwrap();
        assert_eq!(
            found,
            "    Finished `test` profile [unoptimized] target(s) in 4.20s\nrunning 40 tests\n\
             test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.31s"
        );
        let pytest =
            "collected 3 items\n\ntests/test_a.py ...\n\n============================== 3 passed in 0.12s ==============================\n";
        assert_eq!(summary(&whole(pytest)).unwrap(), "============================== 3 passed in 0.12s ==============================");
        assert!(summary(&whole("all good\nnothing to count\n")).is_none());
    }

    /// The report's cases: `cargo test | tail` and pytest, both with
    /// failures in the output, were summed up as "Passed".
    #[test]
    fn output_that_reports_a_failure_is_never_summed_up() {
        let mut cargo = String::from("running 16 tests\n");
        for n in 0..15 {
            cargo.push_str(&format!("test api::case_{n} ... ok\n"));
        }
        cargo.push_str("test api::toggles_done ... FAILED\n\nfailures:\n\n---- api::toggles_done stdout ----\nthread 'api::toggles_done' panicked at tests/api.rs:88:5:\nassertion failed\n\ntest result: FAILED. 15 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s\n");
        assert!(summary(&whole(&cargo)).is_none());
        let mut pytest = String::from("collected 70 items\n\n");
        for n in 0..30 {
            pytest.push_str(&format!("tests/test_parser.py::test_case_{n} PASSED\n"));
        }
        pytest.push_str("=========================== short test summary info ============================\nFAILED tests/test_checker.py::test_anchor - AssertionError\n========================= 5 failed, 65 passed in 1.02s =========================\n");
        assert!(summary(&whole(&pytest)).is_none());
        for line in ["error[E0425]: cannot find value `x`", "Error: connection refused", "Traceback (most recent call last):", "2 errors"] {
            assert!(reports_failure(line), "{line}");
        }
        for line in ["test result: ok. 40 passed; 0 failed; 0 ignored", "test tests::reports_failed_login ... ok", "3 passed in 0.12s"] {
            assert!(!reports_failure(line), "{line}");
        }
        // Piped, the run's own exit status is `tail`'s: not a whole check.
        assert!(!is_whole_check("cargo test 2>&1 | tail -60"));
        assert!(!is_whole_check("python -m pytest -q | tail -40"));
    }

    #[test]
    fn checks_inside_a_longer_line_record_their_status() {
        let (wrapped, checks) = instrument("cd app && RUST_LOG=1 cargo test 2>&1 | tail -60; echo done").unwrap();
        assert_eq!(checks, ["RUST_LOG=1 cargo test 2>&1"]);
        assert_eq!(wrapped, format!("{RECORDER}cd app && {{ RUST_LOG=1 cargo test 2>&1; __dove_check $? 0; }} | tail -60; echo done"));
        assert_eq!(instrument("cargo test"), None, "a whole check reports its own status");
        assert_eq!(instrument("echo 'cargo test' | cat"), None, "naming a check doesn't run one");
        assert_eq!(instrument("for f in a b; do make $f; done"), None, "a compound command");
        let (_, two) = instrument("cargo build && time cargo test -q | tail").unwrap();
        assert_eq!(two, ["cargo build", "time cargo test -q"]);
        assert_eq!(instrument("ls | wc -l"), None, "no check");
        assert_eq!(instrument("echo $(cargo test) | tail"), None, "not safely split");
        let cargo = whole("test result: FAILED. 15 passed; 3 failed; 0 ignored\n");
        assert_eq!(footers(&checks, "0 101\n", &cargo), ["[check: `RUST_LOG=1 cargo test 2>&1` exited 101 (failed) · 3 failed]"]);
        assert_eq!(footers(&checks, "0 0\n", &whole("ok\n")), ["[check: `RUST_LOG=1 cargo test 2>&1` exited 0 (passed)]"]);
        let text = "x\n[check: `cargo test` exited 101 (failed)]";
        assert_eq!(outcome("cargo test | tail", text, false), Some(false));
        assert_eq!(outcome("cargo test | tail", "[check: `cargo test` exited 0 (passed)]", false), Some(true));
        assert_eq!(outcome("cargo test", "5 failed, 65 passed", false), Some(false));
        assert_eq!(outcome("ls", "", false), None);
    }

    #[test]
    fn a_check_on_an_unchanged_tree_is_noticed() {
        let dir = crate::session::testing::TempDir::new();
        std::fs::write(dir.path().join("a.txt"), "one").unwrap();
        let runs = CheckRuns::default();
        runs.set_step(3);
        let first = runs.before(dir.path(), "pytest");
        assert_eq!(first.unchanged_since, None);
        assert!(!runs.after(&first, "1 passed in 0.10s"));
        runs.set_step(5);
        let again = runs.before(dir.path(), "pytest ");
        assert_eq!(again.unchanged_since, Some(3));
        assert!(runs.after(&again, "1 passed in 0.31s"), "only the timing differs");
        // A file changes: no longer the same tree.
        std::fs::write(dir.path().join("a.txt"), "two!").unwrap();
        assert_eq!(runs.before(dir.path(), "pytest").unchanged_since, None);
        assert_eq!(runs.before(dir.path(), "cargo test").unchanged_since, None, "another command has no run yet");
    }

    #[test]
    fn causal_delta_summarizes_test_counts_and_unchanged_state() {
        assert_eq!(
            causal_delta("cargo test", "test result: ok. 28 passed; 0 failed; 0 ignored", false, false).as_deref(),
            Some("[delta: tests_delta=passed (28 passed, 0 failed), unchanged=false]")
        );
        assert_eq!(
            causal_delta("pytest -q", "2 failed, 10 passed in 0.4s", true, true).as_deref(),
            Some("[delta: check_delta=failed, unchanged=true]")
        );
        assert_eq!(
            causal_delta("pytest -q", "2 failed, 10 passed in 0.4s", true, false).as_deref(),
            Some("[delta: tests_delta=failed (10 passed, 2 failed), unchanged=false]")
        );
        assert_eq!(
            causal_delta("cargo check", "Finished dev profile", false, false).as_deref(),
            Some("[delta: check_delta=passed, unchanged=false]")
        );
        assert_eq!(causal_delta("ls -la", "Cargo.toml", false, false), None);
    }

    #[test]
    fn is_check_rejects_spoofed_strings_and_recognizes_compound_checks() {
        for spoofed in [
            "echo 'ready to run pytest'",
            "echo \"cargo test $(date)\"",
            "echo \"pytest $(date)\"",
            "echo \"ready to run $(printf 'pytest')\"",
            "git commit -m \"run pytest\"",
            "git commit -m \"fix cargo test\"",
            "git commit -m \"$(cat <<'EOF'\nfix cargo test\npytest\nEOF\n)\"",
            "cat <<'EOF'\npytest\ncargo test\nEOF",
            "cat <<< 'pytest'",
            "ls # pytest",
            "if true; then echo 'pytest'; fi",
            "if true; then echo \"cargo test\"; fi",
            "if true; then\n  # pytest\n  echo ok\nfi",
            "(cd sub && echo 'cargo test')",
            "for f in pytest jest mocha; do echo \"$f\"; done",
            "if grep -q pytest README.md; then echo found; fi",
            "echo 'unclosed quote pytest",
            "echo \"cargo test `date`\"",
            "VAR=\"cargo test\" && echo \"$VAR\"",
            "[[ \"$x\" == \"pytest\" ]] && echo ok",
        ] {
            assert!(!is_check(spoofed), "should not be recognized as a check: {spoofed}");
            assert_eq!(outcome(spoofed, "ok", false), None, "spoofed outcome: {spoofed}");
            assert_eq!(causal_delta(spoofed, "ok", false, false), None, "spoofed delta: {spoofed}");
        }

        for real in [
            "pytest",
            "cd app && pytest",
            "cargo test | tail -20",
            "(cd sub && cargo test)",
            "if true; then pytest; fi",
            "if cargo test -q; then echo ok; fi",
            "while ! pytest -q; do sleep 1; done",
            "for d in a b; do (cd \"$d\" && pytest); done",
            "{ cd sub && cargo clippy; }",
            "out=$(cargo test 2>&1); echo \"$out\"",
            "echo \"$(pytest -q)\"",
            "FOO=\"a b\" pytest -q",
            "uv run pytest",
            "[[ -f Cargo.toml ]] && cargo test",
            "case \"$1\" in a) pytest ;; esac",
            "cat <<< 'pytest'\ncargo test",
        ] {
            assert!(is_check(real), "should be recognized as a check: {real}");
        }
    }

    #[test]
    fn footer_failed_matches_check_footer_format() {
        assert!(!footer_failed("[check: `cargo test` exited 0 (passed)]"));
        assert!(!footer_failed("[check: `pytest -k \"(failed)\"` exited 0 (passed)]"));
        assert!(footer_failed("[check: `cargo test` exited 101 (failed)]"));
        assert!(footer_failed("[check: `cargo test` exited 101 (failed) · 3 failed]"));
        assert!(footer_failed("[check: `pytest -k \"exited 0 (passed)\"` exited 1 (failed)]"));
        assert!(!footer_failed("[Full output: artifact://bash-1]"));
        assert_eq!(
            outcome("pytest -k \"exited 0 (passed)\" | tail", "[check: `pytest -k \"exited 0 (passed)\"` exited 1 (failed)]", false),
            Some(false)
        );
    }
}
