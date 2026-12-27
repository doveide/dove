//! Context files: the instruction files in force for a directory, read
//! into the system prompt.
//!
//! In every directory from the repository root down to the working
//! directory (outside a repository, the working directory alone) dove reads
//! `AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md` and each
//! `.dove/rules/*.md` (by name), in that order; ahead of them all, the
//! user's own `AGENTS.md` in dove's agent directory. The prompt therefore
//! reads personal → root → … → working directory, the closest rules last,
//! each file under its own path. A file with the same bytes as one read
//! before it is read once. `@path` imports are expanded, block-level HTML
//! comments are left out, and each file and the whole set are capped.

use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

/// Import levels below the file that starts an expansion: the four hops
/// Claude Code documents for `CLAUDE.md` imports, so files written for it
/// read the same here.
const MAX_IMPORT_DEPTH: usize = 4;
/// Bytes of one file (imports expanded) read into the prompt: about 6k
/// tokens, several pages of rules; a longer file is usually a pasted log or
/// a document better read on demand.
const FILE_LIMIT: usize = 24 * 1024;
/// Bytes of all context files together (about 16k tokens): sent with every
/// request, so they must stay a small share of even a mid-sized window.
const TOTAL_LIMIT: usize = 64 * 1024;
/// Maximum bytes read from any single context file or `@path` import before
/// expansion and size capping, so huge or special files cannot OOM.
const MAX_READ_BYTES: u64 = 128 * 1024;
/// Maximum cumulative bytes pulled in via `@path` imports for one context file.
const MAX_EXPANDED_IMPORT_BYTES: usize = 256 * 1024;

/// Where a context file applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextScope {
    /// The user's own, for every project.
    User,
    Project,
}

/// One context file as the prompt shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextFile {
    /// The file's own path: its label in the prompt.
    pub path: PathBuf,
    /// The text, imports expanded.
    pub content: String,
    pub scope: ContextScope,
    /// Directory levels above the working directory (0: the working
    /// directory, or the user's file). A file in a subfolder (`.github/`,
    /// `.dove/rules/`) has the level of the directory holding that folder.
    pub depth: usize,
}

/// `path` without `.` and `..`, spelled as given when it has none (the
/// prompt shows files' paths as the caller spelled them).
fn resolved(path: &Path) -> PathBuf {
    if path.components().any(|part| matches!(part, Component::CurDir | Component::ParentDir)) { lexical(path) } else { path.to_path_buf() }
}

/// `path` with `.` and `..` resolved lexically.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A comparable spelling of a path: case-folded on Windows.
fn key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    dove_os::paths::fold_case(text)
}

/// Read up to `limit` bytes from a regular UTF-8, non-binary file. Refuses
/// directories, FIFOs, sockets, and device nodes before opening so special
/// or huge files cannot block or OOM.
fn read_file_bounded(path: &Path, limit: u64) -> Option<String> {
    if limit == 0 || !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf).ok()?;
    if buf.contains(&0) {
        return None;
    }
    let truncated = buf.len() as u64 == limit;
    match String::from_utf8(buf) {
        Ok(text) => Some(text),
        Err(err) if truncated && err.utf8_error().error_len().is_none() => {
            let valid = err.utf8_error().valid_up_to();
            let mut bytes = err.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    }
}

/// The text of `path` when it is a usable context file: regular file, UTF-8,
/// not binary, not blank.
fn read_text(path: &Path) -> Option<String> {
    let text = read_file_bounded(path, MAX_READ_BYTES)?;
    (!text.trim().is_empty()).then_some(text)
}

/// The instruction files `dir` may hold, in reading order: `AGENTS.md`,
/// `CLAUDE.md`, `.github/copilot-instructions.md`, then `.dove/rules/*.md`
/// by name (dove's own rules read last, closest to the work).
fn candidates(dir: &Path) -> Vec<PathBuf> {
    let mut paths = vec![dir.join("AGENTS.md"), dir.join("CLAUDE.md"), dir.join(".github").join("copilot-instructions.md")];
    let mut rules: Vec<PathBuf> = std::fs::read_dir(dir.join(".dove").join("rules"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("md")) && path.is_file())
        .collect();
    rules.sort();
    paths.extend(rules);
    paths
}

/// `cwd` and the directories above it up to the nearest repository root
/// (`.git` is a folder, or a file in a worktree), closest first; outside a
/// repository `cwd` alone. Spelled as given, `.` and `..` resolved.
pub(super) fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    let cwd = resolved(cwd);
    let ancestors: Vec<&Path> = cwd.ancestors().collect();
    let top = ancestors.iter().position(|dir| dir.join(".git").exists()).unwrap_or(0);
    ancestors[..=top].iter().map(|dir| dir.to_path_buf()).collect()
}

/// The context files in force for `cwd`, in prompt order: the user's file
/// (`agent_dir/AGENTS.md`), then each directory's files from the
/// repository root down to `cwd`. `home` is where `@~/…` imports point.
pub fn discover_context_files(cwd: &Path, home: &Path, agent_dir: &Path) -> Vec<ContextFile> {
    let dirs = project_dirs(cwd);
    let project_root = dirs.last().map(PathBuf::as_path).unwrap_or(cwd);
    let canon_root = std::fs::canonicalize(project_root).ok();
    let mut found: Vec<(PathBuf, String, ContextScope, usize)> = Vec::new();
    let personal = agent_dir.join("AGENTS.md");
    if !crate::privacy::blocked(project_root, &personal, false)
        && let Some(text) = read_text(&personal)
    {
        found.push((personal, text, ContextScope::User, 0));
    }
    for (depth, dir) in dirs.iter().enumerate().rev() {
        for path in candidates(dir) {
            if crate::privacy::blocked(project_root, &path, false) {
                continue;
            }
            let Some(canon) = canon_root
                .as_deref()
                .and_then(|root| std::fs::canonicalize(&path).ok().filter(|canon| dove_os::paths::within(root, canon)))
            else {
                continue;
            };
            if let Some(text) = read_text(&canon) {
                found.push((path, text, ContextScope::Project, depth));
            }
        }
    }
    // The same bytes twice (`CLAUDE.md` a copy or link of `AGENTS.md`):
    // the first one read stands for both.
    let mut seen = HashSet::new();
    found.retain(|(_, text, ..)| seen.insert(xxhash_rust::xxh64::xxh64(text.as_bytes(), 0)));

    let files = found
        .into_iter()
        .map(|(path, text, scope, depth)| {
            let boundary = match scope {
                ContextScope::Project => Boundary::Confined(canon_root.clone()),
                ContextScope::User => Boundary::Unconfined,
            };
            let content = expand_imports_with_policy(&strip_html_comments(&text), &path, home, project_root, boundary);
            ContextFile { path, content, scope, depth }
        })
        .collect();
    cap_sizes(files)
}

// ===== size =====

/// `text` cut to at most `limit` bytes at a paragraph boundary (a line
/// boundary when the first paragraph is longer), with a note saying so.
fn cut(text: &str, limit: usize, path: &Path) -> String {
    let note = format!(
        "[dove cut this file here: context files are read up to {} KiB each, {} KiB in all. The rest of {} is not in this prompt; read it when it matters.]",
        FILE_LIMIT / 1024,
        TOTAL_LIMIT / 1024,
        path.display()
    );
    let room = limit.saturating_sub(note.len() + 2);
    let mut end = room.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let head = &text[..end];
    let end = head.rfind("\n\n").or_else(|| head.rfind('\n')).unwrap_or(0);
    let head = text[..end].trim_end();
    if head.is_empty() { note } else { format!("{head}\n\n{note}") }
}

/// Each file at most [`FILE_LIMIT`] bytes, all together at most
/// [`TOTAL_LIMIT`]; the closest files keep their room first.
fn cap_sizes(mut files: Vec<ContextFile>) -> Vec<ContextFile> {
    let mut left = TOTAL_LIMIT;
    for file in files.iter_mut().rev() {
        let limit = FILE_LIMIT.min(left);
        if file.content.len() > limit {
            file.content = cut(&file.content, limit, &file.path);
        }
        left = left.saturating_sub(file.content.len());
    }
    files
}

// ===== markdown =====

/// A fenced code block's opening line.
struct Fence {
    marker: char,
    len: usize,
}

impl Fence {
    fn opened_by(line: &str) -> Option<Self> {
        let line = line.trim_start();
        let marker = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let len = line.chars().take_while(|&c| c == marker).count();
        (len >= 3).then_some(Self { marker, len })
    }

    fn closed_by(&self, line: &str) -> bool {
        let line = line.trim();
        let len = line.chars().take_while(|&c| c == self.marker).count();
        len >= self.len && line[len * self.marker.len_utf8()..].trim().is_empty()
    }
}

/// `text` without HTML comments that stand on lines of their own outside
/// fenced code: notes for maintainers, not for the model.
fn strip_html_comments(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut in_comment = false;
    for line in text.lines() {
        if in_comment {
            if line.trim_end().ends_with("-->") {
                in_comment = false;
            }
            continue;
        }
        match &fence {
            Some(open) => {
                if open.closed_by(line) {
                    fence = None;
                }
                out.push(line);
                continue;
            }
            None => {
                if let Some(open) = Fence::opened_by(line) {
                    fence = Some(open);
                    out.push(line);
                    continue;
                }
            }
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("<!--") {
            match rest.find("-->") {
                Some(end) if rest[end + 3..].trim().is_empty() => continue,
                Some(_) => out.push(line),
                None => in_comment = true,
            }
            continue;
        }
        out.push(line);
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

// ===== imports =====

/// Characters that end an import token without being part of it.
const TOKEN_TRAILERS: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '"', '\''];

enum Boundary {
    /// User-global context files: imports may resolve outside the project
    /// (still subject to [`crate::privacy::blocked`]).
    Unconfined,
    /// Project-scoped context files: imports must canonicalize inside the
    /// repository root; `None` fails closed if the root cannot be resolved.
    Confined(Option<PathBuf>),
}

struct ImportPolicy<'a> {
    home: &'a Path,
    privacy_root: &'a Path,
    boundary: Boundary,
    budget: usize,
}

/// `content` (the text of `path`) with its `@path` imports replaced by the
/// imported files' text, themselves expanded, up to four levels down. A
/// file already pulled into this expansion, blocked by privacy rules, or
/// missing leaves its token as written; so do imports in code.
pub fn expand_imports(content: &str, path: &Path, home: &Path) -> String {
    let privacy_root = path
        .parent()
        .map(project_dirs)
        .and_then(|dirs| dirs.into_iter().last())
        .unwrap_or_else(|| path.parent().unwrap_or(Path::new("")).to_path_buf());
    expand_imports_with_policy(content, path, home, &privacy_root, Boundary::Unconfined)
}

fn expand_imports_with_policy(content: &str, path: &Path, home: &Path, privacy_root: &Path, boundary: Boundary) -> String {
    let mut visited = HashSet::from([key(&lexical(path))]);
    if let Ok(canon) = std::fs::canonicalize(path) {
        visited.insert(key(&canon));
    }
    let mut policy = ImportPolicy { home, privacy_root, boundary, budget: MAX_EXPANDED_IMPORT_BYTES };
    expand(content, path, &mut policy, 0, &mut visited)
}

fn expand(content: &str, path: &Path, policy: &mut ImportPolicy<'_>, depth: usize, visited: &mut HashSet<String>) -> String {
    if depth >= MAX_IMPORT_DEPTH || !content.contains('@') {
        return content.to_owned();
    }
    let dir = path.parent().unwrap_or(Path::new(""));
    let mut out = String::with_capacity(content.len());
    let mut fence: Option<Fence> = None;
    for line in content.split_inclusive('\n') {
        match &fence {
            Some(open) => {
                if open.closed_by(line) {
                    fence = None;
                }
                out.push_str(line);
                continue;
            }
            None => {
                if let Some(open) = Fence::opened_by(line) {
                    fence = Some(open);
                    out.push_str(line);
                    continue;
                }
            }
        }
        expand_line(line, dir, policy, depth, visited, &mut out);
    }
    out
}

/// One line outside fenced code, with its imports expanded into `out`.
fn expand_line(line: &str, dir: &Path, policy: &mut ImportPolicy<'_>, depth: usize, visited: &mut HashSet<String>, out: &mut String) {
    let bytes = line.as_bytes();
    let mut at = 0;
    let mut copied = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'`' => {
                // An inline code span: skip to its closing run, if any.
                let run = bytes[at..].iter().take_while(|&&b| b == b'`').count();
                let ticks = &line[at..at + run];
                let after = at + run;
                at = match find_run(&line[after..], ticks) {
                    Some(close) => after + close + run,
                    None => after,
                };
            }
            b'@' if at == 0 || matches!(bytes[at - 1], b' ' | b'\t') => {
                let Some((raw_len, target)) = import_token(&line[at + 1..]) else {
                    at += 1;
                    continue;
                };
                let end = at + 1 + raw_len;
                if let Some(text) = import(&target, dir, policy, depth, visited) {
                    out.push_str(&line[copied..at]);
                    out.push_str(&text);
                    copied = end;
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    out.push_str(&line[copied..]);
}

/// Where `ticks` occurs in `text` as a run of exactly that many backticks.
fn find_run(text: &str, ticks: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(found) = text[from..].find(ticks).map(|at| at + from) {
        let end = found + ticks.len();
        let longer_before = found > 0 && bytes[found - 1] == b'`';
        let longer_after = bytes.get(end) == Some(&b'`');
        if !longer_before && !longer_after {
            return Some(found);
        }
        from = found + 1;
    }
    None
}

/// The import token after an `@`: its length in `text` and the path it
/// names (escaped spaces unescaped). `None` when `text` starts no token.
fn import_token(text: &str) -> Option<(usize, String)> {
    let first = text.chars().next()?;
    if !(first.is_ascii_alphanumeric() || matches!(first, '.' | '/' | '~' | '_' | '-')) {
        return None;
    }
    let mut end = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(|&(_, next)| next == ' ') {
            chars.next();
            end = at + 2;
            continue;
        }
        if c.is_whitespace() {
            break;
        }
        end = at + c.len_utf8();
    }
    let mut raw = &text[..end];
    while let Some(trimmed) = raw.strip_suffix(TOKEN_TRAILERS) {
        raw = trimmed;
    }
    (!raw.is_empty()).then(|| (raw.len(), raw.replace("\\ ", " ")))
}

/// The expanded text of the file `target` names, or `None` to leave the
/// token as written.
fn import(target: &str, dir: &Path, policy: &mut ImportPolicy<'_>, depth: usize, visited: &mut HashSet<String>) -> Option<String> {
    if target.starts_with('~') && policy.home.as_os_str().is_empty() {
        return None;
    }
    let path = if target == "~" {
        policy.home.to_path_buf()
    } else if let Some(rest) = target.strip_prefix("~/").or_else(|| target.strip_prefix("~\\")) {
        policy.home.join(rest)
    } else if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        dir.join(target)
    };
    let resolved = lexical(&path);
    if crate::privacy::blocked(policy.privacy_root, &resolved, false) {
        log::debug!("context files: {} is blocked by privacy rules; @{target} stays as written", resolved.display());
        return None;
    }
    let Ok(canon_resolved) = std::fs::canonicalize(&resolved) else {
        log::debug!("context files: can't resolve {}; @{target} stays as written", resolved.display());
        return None;
    };
    if let Boundary::Confined(root) = &policy.boundary {
        let canon_root = root.as_deref()?;
        if !dove_os::paths::within(canon_root, &canon_resolved) {
            log::debug!("context files: {} is outside {}; @{target} stays as written", resolved.display(), canon_root.display());
            return None;
        }
    }
    if !visited.insert(key(&canon_resolved)) {
        log::debug!("context files: {} is already part of this file; @{target} stays as written", resolved.display());
        return None;
    }
    let limit = MAX_READ_BYTES.min(policy.budget as u64);
    let Some(text) = read_file_bounded(&canon_resolved, limit) else {
        log::debug!("context files: can't import {}; @{target} stays as written", resolved.display());
        return None;
    };
    policy.budget = policy.budget.saturating_sub(text.len());
    Some(expand(&strip_html_comments(&text), &resolved, policy, depth + 1, visited))
}

#[cfg(test)]
#[path = "context_files_tests.rs"]
mod tests;
