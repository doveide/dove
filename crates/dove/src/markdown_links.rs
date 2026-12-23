//! Resolve and open Markdown links clicked in dove's `TextView`s (agent chat
//! replies and user messages, thinking blocks, orchestration lead answers,
//! rendered Markdown previews, and hover cards).
//!
//! Local file links (relative paths, absolute paths, and `file://` URLs, with
//! optional `#L42`, `#L42-L50`, `#L42C10`, or `:42:10` targets) open inside
//! dove's editor. Local folder links inside the workspace reveal and expand the
//! folder in the Files sidebar; folders outside open in the OS file manager.
//! External URLs open via [`crate::automation::open_url`].

use std::path::{Component, Path, PathBuf};

use gpui_kit::{
    App, ClickEvent, MouseButton, SharedString, WeakEntity, Window,
    component::{text::TextView, tooltip::Tooltip},
};

use crate::{panes::PaneDeps, project::NoticeLevel, workspace::Workspace};

/// Where a Markdown link points once parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkTarget {
    /// A local (or SSH) file/folder path with optional 1-based line, optional
    /// 1-based inclusive `end_line` (for ranges like `#L42-L50` or `:42-50`),
    /// and optional 1-based column (`0` means unspecified).
    Local { path: PathBuf, line: u32, end_line: u32, col: u32 },
    /// An external URL (`http://`, `https://`, `mailto:`, `tel:`, etc.).
    External(String),
}

/// Wire click handling and destination hover tooltips on a `TextView`.
///
/// `base_dir` is the directory relative paths resolve against first (for
/// example, the agent session's working directory or the Markdown file's parent
/// folder). When `workspace` is `None`, the active window's [`PaneDeps`]
/// workspace is used.
pub(crate) fn wire(text_view: TextView, base_dir: Option<PathBuf>, workspace: Option<WeakEntity<Workspace>>) -> TextView {
    text_view
        .on_link_click(move |url, event, window, cx| {
            if !is_open_click(event) {
                return;
            }
            let workspace = workspace.clone().or_else(|| cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()));
            open_link(url.as_ref(), base_dir.as_deref(), workspace.as_ref(), window, cx);
        })
        .link_tooltip(|url: &SharedString, window, cx| Tooltip::new(url.clone()).build(window, cx))
}

/// Whether `event` should activate a Markdown link (left/middle click,
/// keyboard activation, or a tap — never right-click or touch long-press).
pub(crate) fn is_open_click(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => matches!(click.up.button, MouseButton::Left | MouseButton::Middle),
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

/// Resolve and open `raw` inside dove (or via the OS launcher for external URLs).
pub(crate) fn open_link(raw: &str, base_dir: Option<&Path>, workspace: Option<&WeakEntity<Workspace>>, window: &mut Window, cx: &mut App) {
    let workspace_root = workspace.and_then(|ws| ws.upgrade()).map(|ws| ws.read(cx).root(cx));
    let Some(target) = resolve_link(raw, base_dir, workspace_root.as_deref(), |path| path.exists()) else {
        return;
    };

    match target {
        LinkTarget::External(url) => crate::automation::open_url(&url, cx),
        LinkTarget::Local { path, line, end_line, col } => {
            if crate::remote::fs::is_ssh_path(&path) {
                if let Some(workspace) = workspace.cloned() {
                    window.defer(cx, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                if line > 0 && end_line >= line {
                                    workspace.open_file_range(path, line, end_line, window, cx);
                                } else {
                                    workspace.open_file_at(path, line, col, window, cx);
                                }
                            })
                            .ok();
                    });
                }
                return;
            }

            let Ok(meta) = std::fs::metadata(&path) else {
                crate::workspace::notify(window, cx, NoticeLevel::Info, format!("Path not found: {}", path.display()));
                return;
            };

            if meta.is_dir() {
                if let (Some(workspace), Some(root)) = (workspace.cloned(), workspace_root.as_deref())
                    && is_within_root(&path, root)
                {
                    let aligned = align_to_root(&path, root);
                    window.defer(cx, move |window, cx| {
                        workspace.update(cx, |workspace, cx| workspace.reveal_folder(&aligned, window, cx)).ok();
                    });
                } else {
                    crate::automation::reveal_path(&path, cx);
                }
            } else if let Some(workspace) = workspace.cloned() {
                let open_path = workspace_root.as_deref().map_or(path.clone(), |root| align_to_root(&path, root));
                window.defer(cx, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            if line > 0 && end_line >= line {
                                workspace.open_file_range(open_path, line, end_line, window, cx);
                            } else {
                                workspace.open_file_at(open_path, line, col, window, cx);
                            }
                        })
                        .ok();
                });
            } else {
                crate::automation::reveal_path(&path, cx);
            }
        }
    }
}

/// Parse `raw` and resolve local paths against `base_dir` and `workspace_root`.
pub(crate) fn resolve_link(
    raw: &str,
    base_dir: Option<&Path>,
    workspace_root: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> Option<LinkTarget> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }

    if is_file_url(raw) {
        return parse_file_url(raw, workspace_root);
    }

    if let Some(scheme) = uri_scheme(raw) {
        if scheme.eq_ignore_ascii_case("javascript") || scheme.eq_ignore_ascii_case("data") {
            return None;
        }
        return Some(LinkTarget::External(raw.to_string()));
    }

    let (without_fragment, fragment) = split_once_opt(raw, '#');
    let (raw_path_part, _) = split_once_opt(without_fragment, '?');
    let raw_path_part = raw_path_part.trim();
    if raw_path_part.is_empty() {
        return None;
    }

    let (mut line, mut end_line, mut col) = fragment.map_or((0, 0, 0), parse_fragment_line_col);
    let decoded = percent_decode_str(raw_path_part);
    let (candidate_str, suffix_line, suffix_end_line, suffix_col) =
        if line == 0 { split_path_line_col(&decoded) } else { (decoded.as_str(), 0, 0, 0) };
    if suffix_line > 0 {
        // Keep the literal path when a file with `:digits` in its name exists.
        let literal_exists = resolve_local_path(&decoded, base_dir, workspace_root, &exists);
        if exists(&literal_exists) {
            return Some(LinkTarget::Local { path: literal_exists, line: 0, end_line: 0, col: 0 });
        }
        line = suffix_line;
        end_line = suffix_end_line;
        col = suffix_col;
    }

    let path = resolve_local_path(candidate_str, base_dir, workspace_root, &exists);
    if !exists(&path) && raw_path_part != decoded {
        let undecoded = resolve_local_path(raw_path_part, base_dir, workspace_root, &exists);
        if exists(&undecoded) {
            return Some(LinkTarget::Local { path: undecoded, line, end_line, col });
        }
    }

    Some(LinkTarget::Local { path, line, end_line, col })
}

fn is_file_url(raw: &str) -> bool {
    raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("file://")
}

/// Returns the URI scheme when `raw` is a non-file external URI.
///
/// Recognizes `<scheme>://...` (for any valid RFC 3986 scheme) plus `mailto:`,
/// `tel:`, `javascript:`, and `data:`. Plain `path:line` suffixes like
/// `src/main.rs:42` or `Makefile:10` and Windows drive paths like `C:\foo` are
/// deliberately *not* treated as URI schemes.
fn uri_scheme(raw: &str) -> Option<&str> {
    if let Some((scheme, _)) = raw.split_once("://")
        && is_valid_scheme(scheme)
    {
        return Some(scheme);
    }
    if let Some((scheme, _)) = raw.split_once(':')
        && (scheme.eq_ignore_ascii_case("mailto")
            || scheme.eq_ignore_ascii_case("tel")
            || scheme.eq_ignore_ascii_case("javascript")
            || scheme.eq_ignore_ascii_case("data"))
    {
        return Some(scheme);
    }
    None
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn parse_file_url(raw: &str, workspace_root: Option<&Path>) -> Option<LinkTarget> {
    let rest = &raw[7..];
    let (without_fragment, fragment) = split_once_opt(rest, '#');
    let (path_part, _) = split_once_opt(without_fragment, '?');
    let path_part = path_part
        .strip_prefix("localhost/")
        .map(|_| &path_part["localhost".len()..])
        .or_else(|| path_part.strip_prefix("LOCALHOST/").map(|_| &path_part["localhost".len()..]))
        .unwrap_or(path_part);
    let decoded = percent_decode_str(path_part);
    let trimmed = strip_leading_slash_before_drive(&decoded);
    if trimmed.is_empty() {
        return None;
    }
    let (mut line, mut end_line, mut col) = fragment.map_or((0, 0, 0), parse_fragment_line_col);
    let (path_str, suffix_line, suffix_end_line, suffix_col) = if line == 0 { split_path_line_col(trimmed) } else { (trimmed, 0, 0, 0) };
    if suffix_line > 0 {
        line = suffix_line;
        end_line = suffix_end_line;
        col = suffix_col;
    }
    let cleaned = clean_path(Path::new(path_str));
    let path = workspace_root.map_or(cleaned.clone(), |root| align_to_root(&cleaned, root));
    Some(LinkTarget::Local { path, line, end_line, col })
}

fn resolve_local_path(raw_path: &str, base_dir: Option<&Path>, workspace_root: Option<&Path>, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let raw_path = strip_leading_slash_before_drive(raw_path);
    let expanded = expand_tilde(raw_path);
    let raw_path = expanded.as_deref().unwrap_or(raw_path);

    if crate::remote::fs::is_ssh_path(Path::new(raw_path)) {
        return PathBuf::from(raw_path);
    }

    if let Some(base) = base_dir
        && crate::remote::fs::is_ssh_path(base)
    {
        return clean_path(&base.join(raw_path));
    }

    // Windows drive letter (`C:/...`, `C:\...`) or UNC (`\\server\share`).
    if is_windows_drive_path(raw_path) || raw_path.starts_with(r"\\") {
        let cleaned = clean_path(Path::new(raw_path));
        return workspace_root.map_or(cleaned.clone(), |root| align_to_root(&cleaned, root));
    }

    // Leading `/` (e.g. `/Users/alice/foo` on Unix, or repo-root-relative
    // `/docs/guide.md` in Markdown / LLM output).
    if raw_path.starts_with('/') && !raw_path.starts_with("//") {
        let abs = clean_path(Path::new(raw_path));
        if exists(&abs) {
            return workspace_root.map_or(abs.clone(), |root| align_to_root(&abs, root));
        }
        let rel = raw_path.trim_start_matches('/');
        if !rel.is_empty() {
            if let Some(root) = workspace_root.filter(|p| !p.as_os_str().is_empty()) {
                let candidate = clean_path(&root.join(rel));
                if exists(&candidate) {
                    return candidate;
                }
            }
            if let Some(base) = base_dir.filter(|p| !p.as_os_str().is_empty()) {
                let candidate = clean_path(&base.join(rel));
                if exists(&candidate) {
                    return workspace_root.map_or(candidate.clone(), |root| align_to_root(&candidate, root));
                }
            }
            // On Windows, `/foo/bar` is not a drive-qualified absolute path, so
            // treat it as repo-root-relative when no drive-root file exists.
            if cfg!(windows)
                && let Some(anchor) = workspace_root.or(base_dir).filter(|p| !p.as_os_str().is_empty())
            {
                let candidate = clean_path(&anchor.join(rel));
                return workspace_root.map_or(candidate.clone(), |root| align_to_root(&candidate, root));
            }
        }
        return workspace_root.map_or(abs.clone(), |root| align_to_root(&abs, root));
    }

    let path = Path::new(raw_path);
    if path.is_absolute() {
        let cleaned = clean_path(path);
        return workspace_root.map_or(cleaned.clone(), |root| align_to_root(&cleaned, root));
    }

    // Relative path: try `base_dir` first, then fall back to `workspace_root`.
    let from_base = base_dir.filter(|p| !p.as_os_str().is_empty()).map(|base| clean_path(&base.join(path)));
    let from_root = workspace_root.filter(|p| !p.as_os_str().is_empty()).map(|root| clean_path(&root.join(path)));

    if let Some(ref candidate) = from_base
        && exists(candidate)
    {
        return workspace_root.map_or_else(|| candidate.clone(), |root| align_to_root(candidate, root));
    }
    if let Some(ref candidate) = from_root
        && exists(candidate)
    {
        return candidate.clone();
    }
    if let Some(candidate) = from_base {
        return workspace_root.map_or(candidate.clone(), |root| align_to_root(&candidate, root));
    }
    if let Some(candidate) = from_root {
        return candidate;
    }
    clean_path(path)
}

fn expand_tilde(raw: &str) -> Option<String> {
    let tail = raw.strip_prefix("~/").or_else(|| raw.strip_prefix(r"~\"))?;
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let mut path = PathBuf::from(home);
    path.push(tail);
    Some(path.to_string_lossy().into_owned())
}

fn strip_leading_slash_before_drive(input: &str) -> &str {
    let bytes = input.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' { &input[1..] } else { input }
}

fn is_windows_drive_path(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\')
}

/// Parse line, optional inclusive end line, and optional column from URL
/// fragments: `#L42`, `#L42-L50`, `#L42-50`, `#L42C10`, `#L42:10`, `#42`,
/// `#42-50`, `#42:10`, `#line=42`, `#line=42-50`.
fn parse_fragment_line_col(fragment: &str) -> (u32, u32, u32) {
    let fragment = fragment.trim();
    if fragment.is_empty() {
        return (0, 0, 0);
    }
    if let Some(rest) = fragment.strip_prefix("line=").or_else(|| fragment.strip_prefix("LINE=")) {
        return parse_line_col_numbers(rest);
    }
    let rest = fragment.strip_prefix(['L', 'l']).unwrap_or(fragment);
    parse_line_col_numbers(rest)
}

fn parse_line_col_numbers(s: &str) -> (u32, u32, u32) {
    let line_end = s.bytes().take_while(u8::is_ascii_digit).count();
    if line_end == 0 {
        return (0, 0, 0);
    }
    let Ok(line) = s[..line_end].parse::<u32>() else {
        return (0, 0, 0);
    };
    if line == 0 {
        return (0, 0, 0);
    }
    let tail = &s[line_end..];
    if tail.is_empty() {
        return (line, 0, 0);
    }
    if let Some(range_tail) = tail.strip_prefix('-') {
        let end_line = parse_range_end_line(range_tail, line);
        return (line, end_line, 0);
    }
    let Some(col_part) = tail.strip_prefix(['C', 'c', ':']) else {
        return (0, 0, 0);
    };
    let col_end = col_part.bytes().take_while(u8::is_ascii_digit).count();
    if col_end == 0 {
        return (0, 0, 0);
    }
    let after_col = &col_part[col_end..];
    let end_line = if after_col.is_empty() {
        0
    } else if let Some(range_tail) = after_col.strip_prefix('-') {
        parse_range_end_line(range_tail, line)
    } else {
        return (0, 0, 0);
    };
    let col = col_part[..col_end].parse::<u32>().unwrap_or(0);
    (line, end_line, col)
}

fn parse_range_end_line(range_tail: &str, start_line: u32) -> u32 {
    let rest = range_tail.strip_prefix(['L', 'l']).unwrap_or(range_tail);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return 0;
    }
    rest[..digits].parse::<u32>().ok().filter(|&n| n >= start_line).unwrap_or(0)
}

/// Strip a trailing `:line`, `:line-end`, or `:line:col` suffix from `path`,
/// never splitting a Windows drive prefix like `C:`.
fn split_path_line_col(path: &str) -> (&str, u32, u32, u32) {
    let Some((prefix, last)) = path.rsplit_once(':') else {
        return (path, 0, 0, 0);
    };
    if prefix.is_empty() || is_single_drive_letter(prefix) {
        return (path, 0, 0, 0);
    }
    // Check `:line-end` first (e.g. `src/main.rs:10-20`).
    if let Some((start, end)) = last.split_once('-')
        && let (Ok(line), Ok(end_line)) = (start.parse::<u32>(), end.parse::<u32>())
        && line > 0
        && end_line >= line
    {
        return (prefix, line, end_line, 0);
    }
    let Ok(last_num) = last.parse::<u32>() else {
        return (path, 0, 0, 0);
    };
    if last_num == 0 {
        return (path, 0, 0, 0);
    }
    // Check `:line:col` (e.g. `src/main.rs:42:10`).
    if let Some((base, mid)) = prefix.rsplit_once(':')
        && !base.is_empty()
        && !is_single_drive_letter(base)
        && let Ok(line) = mid.parse::<u32>()
        && line > 0
    {
        return (base, line, 0, last_num);
    }
    (prefix, last_num, 0, 0)
}

fn is_single_drive_letter(s: &str) -> bool {
    s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic()
}

fn split_once_opt(s: &str, ch: char) -> (&str, Option<&str>) {
    match s.split_once(ch) {
        Some((head, tail)) => (head, Some(tail)),
        None => (s, None),
    }
}

/// Lexically normalize `.` and `..` components without hitting the filesystem.
fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(out.components().next_back(), Some(Component::RootDir | Component::Prefix(_))) {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `path` equals `root` or lies inside `root` (case-insensitive on
/// Windows so `file:///c:/repo/dir` matches `C:\repo`).
fn is_within_root(path: &Path, root: &Path) -> bool {
    let path_clean = clean_path(path);
    let root_clean = clean_path(root);
    strip_root_components(&path_clean, &root_clean).is_some()
}

/// Rebase `path` onto `root` when it lies under `root`, preserving `root`'s
/// exact separators and Windows drive-letter casing so explorer rows and open
/// editor tabs match identically.
fn align_to_root(path: &Path, root: &Path) -> PathBuf {
    let path_clean = clean_path(path);
    let root_clean = clean_path(root);
    let Some(rest) = strip_root_components(&path_clean, &root_clean) else {
        return path_clean;
    };
    let mut aligned = root.to_path_buf();
    for component in rest {
        aligned.push(component.as_os_str());
    }
    aligned
}

fn strip_root_components<'a>(path: &'a Path, root: &Path) -> Option<Vec<Component<'a>>> {
    let mut path_iter = path.components();
    for root_comp in root.components() {
        let path_comp = path_iter.next()?;
        if !components_equal(path_comp, root_comp) {
            return None;
        }
    }
    Some(path_iter.collect())
}

fn components_equal(a: Component<'_>, b: Component<'_>) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str().to_string_lossy().eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{LinkTarget, align_to_root, is_within_root, resolve_link};

    #[test]
    fn resolves_relative_file_and_folder_links_against_base_dir() {
        let base = Path::new("/repo");
        assert_eq!(
            resolve_link("recovered/layout", Some(base), Some(base), |_| true),
            Some(LinkTarget::Local { path: PathBuf::from("/repo/recovered/layout"), line: 0, end_line: 0, col: 0 }),
        );
        assert_eq!(
            resolve_link("recovered/layout/", Some(base), Some(base), |_| true),
            Some(LinkTarget::Local { path: PathBuf::from("/repo/recovered/layout"), line: 0, end_line: 0, col: 0 }),
        );
        assert_eq!(
            resolve_link("./recovered/layout/indexes/functions.md", Some(base), Some(base), |_| true),
            Some(LinkTarget::Local { path: PathBuf::from("/repo/recovered/layout/indexes/functions.md"), line: 0, end_line: 0, col: 0 }),
        );
    }

    #[test]
    fn falls_back_to_workspace_root_when_missing_in_base_dir() {
        let root = Path::new("/repo");
        let base = Path::new("/repo/docs");
        let target = PathBuf::from("/repo/recovered/layout");
        assert_eq!(
            resolve_link("recovered/layout", Some(base), Some(root), |p| p == target),
            Some(LinkTarget::Local { path: target, line: 0, end_line: 0, col: 0 }),
        );
    }

    #[test]
    fn resolves_leading_slash_repo_relative_links_when_abs_missing() {
        let root = Path::new("/repo");
        let target = PathBuf::from("/repo/recovered/layout");
        assert_eq!(
            resolve_link("/recovered/layout", Some(root), Some(root), |p| p == target),
            Some(LinkTarget::Local { path: target, line: 0, end_line: 0, col: 0 }),
        );
    }

    #[test]
    fn parses_line_and_column_from_fragments_and_suffixes() {
        let base = Path::new("/repo");
        let check = |raw: &str, expected_path: &str, line: u32, end_line: u32, col: u32| {
            assert_eq!(
                resolve_link(raw, Some(base), Some(base), |_| false),
                Some(LinkTarget::Local { path: PathBuf::from(expected_path), line, end_line, col }),
                "input: {raw}",
            );
        };
        check("src/main.rs#L42", "/repo/src/main.rs", 42, 0, 0);
        check("src/main.rs#L42-L50", "/repo/src/main.rs", 42, 50, 0);
        check("src/main.rs#L42-50", "/repo/src/main.rs", 42, 50, 0);
        check("src/main.rs#42-50", "/repo/src/main.rs", 42, 50, 0);
        check("src/main.rs#L42C10", "/repo/src/main.rs", 42, 0, 10);
        check("src/main.rs#L42C10-L50C4", "/repo/src/main.rs", 42, 50, 10);
        check("src/main.rs#L42:10", "/repo/src/main.rs", 42, 0, 10);
        check("src/main.rs#line=18", "/repo/src/main.rs", 18, 0, 0);
        check("src/main.rs#line=18-30", "/repo/src/main.rs", 18, 30, 0);
        check("src/main.rs:42", "/repo/src/main.rs", 42, 0, 0);
        check("src/main.rs:42:10", "/repo/src/main.rs", 42, 0, 10);
        check("src/main.rs:42-50", "/repo/src/main.rs", 42, 50, 0);
        check("Makefile:12", "/repo/Makefile", 12, 0, 0);
        check("docs/guide.md#getting-started", "/repo/docs/guide.md", 0, 0, 0);
    }

    #[test]
    fn parses_file_urls_including_windows_drives_and_spaces() {
        assert_eq!(
            resolve_link("file:///C:/Users/King%20Julien/repo/recovered/layout", None, None, |_| false),
            Some(LinkTarget::Local { path: PathBuf::from("C:/Users/King Julien/repo/recovered/layout"), line: 0, end_line: 0, col: 0 }),
        );
        assert_eq!(
            resolve_link("file:///C:/Users/KingJulien/repo/src/main.rs#L99C4", None, None, |_| false),
            Some(LinkTarget::Local { path: PathBuf::from("C:/Users/KingJulien/repo/src/main.rs"), line: 99, end_line: 0, col: 4 }),
        );
        assert_eq!(
            resolve_link("file:///C:/Users/KingJulien/repo/src/tray.rs#L120-L154", None, None, |_| false),
            Some(LinkTarget::Local { path: PathBuf::from("C:/Users/KingJulien/repo/src/tray.rs"), line: 120, end_line: 154, col: 0 }),
        );
        assert_eq!(
            resolve_link("file:///tmp/notes%20file.md#L12", None, None, |_| false),
            Some(LinkTarget::Local { path: PathBuf::from("/tmp/notes file.md"), line: 12, end_line: 0, col: 0 }),
        );
        assert_eq!(
            resolve_link("/C:/Users/KingJulien/repo/recovered/layout", None, None, |_| false),
            Some(LinkTarget::Local { path: PathBuf::from("C:/Users/KingJulien/repo/recovered/layout"), line: 0, end_line: 0, col: 0 }),
        );
        assert_eq!(
            resolve_link("C:/Users/KingJulien/repo/src/main.rs:42:5", None, None, |_| false),
            Some(LinkTarget::Local { path: PathBuf::from("C:/Users/KingJulien/repo/src/main.rs"), line: 42, end_line: 0, col: 5 }),
        );
    }

    #[test]
    fn classifies_external_urls_and_ignores_in_page_anchors_and_unsafe_schemes() {
        assert_eq!(
            resolve_link("https://github.com/doveide/dove/issues/558", None, None, |_| false),
            Some(LinkTarget::External("https://github.com/doveide/dove/issues/558".into())),
        );
        assert_eq!(
            resolve_link("mailto:hello@example.com", None, None, |_| false),
            Some(LinkTarget::External("mailto:hello@example.com".into())),
        );
        assert_eq!(resolve_link("#verification", None, None, |_| false), None);
        assert_eq!(resolve_link("   ", None, None, |_| false), None);
        assert_eq!(resolve_link("javascript:alert(1)", None, None, |_| false), None);
        assert_eq!(resolve_link("data:text/plain;base64,SGk=", None, None, |_| false), None);
    }

    #[test]
    fn cleans_parent_segments_and_aligns_to_workspace_root() {
        let base = Path::new("/repo/docs");
        let root = Path::new("/repo");
        assert_eq!(
            resolve_link("../recovered/layout/", Some(base), Some(root), |_| true),
            Some(LinkTarget::Local { path: PathBuf::from("/repo/recovered/layout"), line: 0, end_line: 0, col: 0 }),
        );
        assert!(is_within_root(Path::new("/repo/recovered/layout"), root));
        assert!(!is_within_root(Path::new("/other/layout"), root));
        assert_eq!(align_to_root(Path::new("/repo/docs/../recovered/layout"), root), PathBuf::from("/repo/recovered/layout"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_aligns_lowercase_drive_file_url_to_workspace_root() {
        let root = Path::new(r"C:\Users\KingJulien\source\repo");
        let resolved = resolve_link("file:///c:/Users/KingJulien/source/repo/recovered/layout", None, Some(root), |_| false);
        assert_eq!(
            resolved,
            Some(LinkTarget::Local {
                path: PathBuf::from(r"C:\Users\KingJulien\source\repo\recovered\layout"),
                line: 0,
                end_line: 0,
                col: 0
            }),
        );
        assert!(is_within_root(Path::new("c:/users/kingjulien/source/repo/recovered/layout"), root));
    }

    #[test]
    fn selectable_text_view_link_clicks_survive_jitter_and_prior_selection() {
        use std::sync::{Arc, Mutex};

        use gpui_kit::{
            AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, SharedString, Styled as _,
            Window, WindowOptions,
            component::{
                Root,
                text::{TextView, TextViewState},
            },
            div, point, px,
        };

        struct LinkTestView {
            state: Entity<TextViewState>,
            clicks: Arc<Mutex<Vec<SharedString>>>,
        }

        impl Render for LinkTestView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let clicks = self.clicks.clone();
                div().w(px(400.)).p(px(12.)).child(TextView::new(&self.state).selectable(true).on_link_click(move |url, event, _, _| {
                    if super::is_open_click(event) {
                        clicks.lock().unwrap().push(url.clone());
                    }
                }))
            }
        }

        let cx = gpui_test::TestAppContext::single();
        let clicks = Arc::new(Mutex::new(Vec::new()));
        let captured = clicks.clone();
        let handle = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let content = cx.new(|cx| LinkTestView {
                    state: cx.new(|cx| TextViewState::markdown("The [organized codebase](recovered/layout) is ready to browse.", cx)),
                    clicks,
                });
                cx.new(|cx| Root::new(content, window, cx))
            })
            .expect("the test platform opens windows")
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        // Click well inside "organized codebase" (padding 12 px + "The " ~24 px).
        let link_pos = point(px(58.), px(22.));

        // 1. A click with 2 px of pointer jitter still opens the link.
        vcx.simulate_mouse_down(link_pos, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(point(link_pos.x + px(2.), link_pos.y), Some(MouseButton::Left), Modifiers::default());
        vcx.simulate_mouse_up(point(link_pos.x + px(2.), link_pos.y), MouseButton::Left, Modifiers::default());
        assert_eq!(captured.lock().unwrap().as_slice(), &["recovered/layout"]);

        // 2. Right-click does not open the link.
        vcx.simulate_mouse_down(link_pos, MouseButton::Right, Modifiers::default());
        vcx.simulate_mouse_up(link_pos, MouseButton::Right, Modifiers::default());
        assert_eq!(captured.lock().unwrap().len(), 1);

        // 3. A real drag selection (> 4 px) across the link does not open it.
        let drag_end = point(link_pos.x + px(40.), link_pos.y);
        vcx.simulate_mouse_down(link_pos, MouseButton::Left, Modifiers::default());
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.simulate_mouse_move(drag_end, Some(MouseButton::Left), Modifiers::default());
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::default());
        assert_eq!(captured.lock().unwrap().len(), 1);

        // 4. Clicking the link right after that selection (without a repaint
        // between mouse down and mouse up) still opens the link.
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.simulate_mouse_down(link_pos, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_up(link_pos, MouseButton::Left, Modifiers::default());
        assert_eq!(captured.lock().unwrap().len(), 2);
    }
}
