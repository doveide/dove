//! Paths as models write them, and as the tools show and key them.

use std::{
    borrow::Cow,
    ffi::OsStr,
    path::{Component, Path, PathBuf},
};

use crate::tools::scratch::Scratch;

/// Windows reserved device basenames (case-insensitive, with or without an extension).
fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Whether `segment` is a safe single relative path component across POSIX and Windows:
/// non-empty, not `.` or `..`, no path separators (`/`, `\`), drive/ADS separator (`:`),
/// NUL/control characters, Windows-forbidden filename characters, trailing `.`/space,
/// or Windows reserved device names.
pub fn is_safe_segment(segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." {
        return false;
    }
    if segment.ends_with(['.', ' ']) {
        return false;
    }
    if segment.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
        return false;
    }
    if is_windows_reserved_name(segment) {
        return false;
    }
    let mut components = Path::new(segment).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(part)), None) if part == OsStr::new(segment)
    )
}

/// Validate `name` as a safe agent/worker identifier: letters, digits, `-`, and `_`
/// only, cannot start with `-`, and must be a safe single path segment (no path
/// separators, dots, control characters, or Windows reserved names).
pub fn validate_agent_name(name: &str) -> Result<(), String> {
    if !is_safe_segment(name) || name.starts_with('-') || !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_')) {
        return Err(
            "must be a single identifier of letters, digits, `-` and `_` (cannot start with `-` or contain path separators, dots, or control characters)".to_owned(),
        );
    }
    Ok(())
}

/// Whether `name` is a valid, path-safe agent/worker identifier.
fn is_safe_agent_name(name: &str) -> bool {
    validate_agent_name(name).is_ok()
}

/// Sanitize an arbitrary string into a safe agent identifier (falling back to `"agent"`).
pub fn sanitize_agent_name(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches(['@', '#']);
    if is_safe_agent_name(trimmed) {
        return trimmed.to_owned();
    }
    let cleaned: String = trimmed.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_')).collect();
    let cleaned = cleaned.trim_start_matches('-');
    if is_safe_agent_name(cleaned) { cleaned.to_owned() } else { "agent".to_owned() }
}

/// Whether `id` is a safe single path segment for session directories and files
/// (`worktrees/<session>`, `artifacts/<session>`, `open/<session>.lock`, `<temp>/dove/<session>`).
pub fn is_safe_session_id(id: &str) -> bool {
    const MAX_SESSION_ID_LEN: usize = 128;
    id.len() <= MAX_SESSION_ID_LEN
        && is_safe_segment(id)
        && !id.contains("..")
        && !id.starts_with(['.', '-'])
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A path-safe directory/file segment for `session_id`: returned verbatim when
/// [`is_safe_session_id`] holds, otherwise hashed to `session-<hex>` so infallible
/// path builders (`Scratch::new`, lock/artifact directories) can never escape their base.
pub fn safe_session_dir_name(id: &str) -> Cow<'_, str> {
    if is_safe_session_id(id) {
        Cow::Borrowed(id)
    } else {
        Cow::Owned(format!("session-{:016x}", xxhash_rust::xxh64::xxh64(id.as_bytes(), 0)))
    }
}

/// The home folder `~` expands to: a test instance's override first, then
/// `HOME` (what a shell calls home, also under Git Bash), then the system's.
pub fn home_dir() -> Option<PathBuf> {
    dove_home::overridden()
        .or_else(|| std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from))
        .or_else(dove_home::home_dir)
}

/// A model-supplied path made absolute against `cwd`: surrounding blanks
/// and one pair of matching quotes trimmed, `~` expanded, MSYS drive paths
/// (`/c/x`) mapped to `C:/x` on Windows, `.`/`..` folded without touching
/// the filesystem.
pub fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    resolve_path_in(cwd, raw, None)
}

/// [`resolve_path`], with `$TMPDIR` (and `/tmp` on Windows) read as the
/// session's scratch folder ([`Scratch::map_path`]).
pub fn resolve_path_in(cwd: &Path, raw: &str, scratch: Option<&Scratch>) -> PathBuf {
    let raw = unquote(raw.trim());
    let mapped = scratch.and_then(|scratch| scratch.map_path(raw));
    let raw = mapped.as_deref().unwrap_or(raw);
    let expanded = expand_home(raw).unwrap_or_else(|| PathBuf::from(dove_os::paths::from_msys(raw).unwrap_or_else(|| raw.to_owned())));
    let joined = if expanded.is_absolute() { expanded } else { cwd.join(expanded) };
    lexical_normalize(&joined)
}

fn unquote(raw: &str) -> &str {
    for quote in ['"', '\'', '`'] {
        if raw.len() >= 2
            && let Some(inner) = raw.strip_prefix(quote).and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    raw
}

fn expand_home(raw: &str) -> Option<PathBuf> {
    let rest = raw.strip_prefix('~')?;
    if !(rest.is_empty() || rest.starts_with(['/', '\\'])) {
        return None;
    }
    let home = home_dir()?;
    let rest = rest.trim_start_matches(['/', '\\']);
    Some(if rest.is_empty() { home } else { home.join(rest) })
}

/// Fold `.` and `..` components lexically.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(component),
            },
            other => out.push(other),
        }
    }
    if out.is_empty() {
        return PathBuf::from(".");
    }
    out.iter().collect()
}

/// `path` with `/` separators and no Windows verbatim prefix.
pub fn slash(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = strip_verbatim(&text);
    text.replace('\\', "/")
}

fn strip_verbatim(text: &str) -> String {
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.to_owned()
    }
}

/// How a path is shown to the model: relative to `cwd` inside it (`.` for
/// `cwd` itself), absolute elsewhere; `/` separators. Windows compares the
/// prefix without regard to ASCII case.
pub fn display_path(cwd: &Path, path: &Path) -> String {
    let full = slash(path);
    let base = slash(cwd);
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        return full;
    }
    let same = |a: &str, b: &str| dove_os::paths::same_text_for(cwd, a, b);
    if full.len() == base.len() && same(&full, base) {
        return ".".to_owned();
    }
    if full.len() > base.len()
        && full.is_char_boundary(base.len())
        && same(&full[..base.len()], base)
        && let Some(rest) = full[base.len()..].strip_prefix('/')
    {
        return if rest.is_empty() { ".".to_owned() } else { rest.to_owned() };
    }
    full
}

/// The canonical spelling of `absolute`, the snapshot store's key: the
/// deepest existing ancestor canonicalized, the rest appended, verbatim
/// prefixes stripped. Case is kept (the store folds it on Windows).
pub fn canonical_key(absolute: &Path) -> PathBuf {
    let absolute = lexical_normalize(absolute);
    let mut existing = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            let mut key = PathBuf::from(strip_verbatim(&real.to_string_lossy()));
            for part in tail.iter().rev() {
                key.push(part);
            }
            return key;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                existing = parent;
            }
            _ => return absolute,
        }
    }
}
