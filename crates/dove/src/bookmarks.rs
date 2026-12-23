//! Project bookmarks: GPUI-free model for marking lines across files,
//! cycling forward/backward with wrap-around, and tracking line edits.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A bookmarked line in a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    /// Absolute (or workspace-resolved) path to the file.
    pub path: PathBuf,
    /// 0-based line index in the file.
    pub line: usize,
    /// Optional label or trimmed line text preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Format `<relative_path>:<1-based_line>` (with `/` separators) when `path`
/// lives under `project_root`, falling back to `<absolute_path>:<1-based_line>`.
pub fn format_file_location(path: &Path, project_root: Option<&Path>, line_0_based: usize) -> String {
    let display = display_path(path, project_root);
    format!("{display}:{}", line_0_based + 1)
}

/// Format `path` relative to `project_root` with `/` separators when inside
/// the project, otherwise its full path string.
pub fn display_path(path: &Path, project_root: Option<&Path>) -> String {
    if let Some(root) = project_root
        && let Ok(rel) = path.strip_prefix(root)
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    path.to_string_lossy().into_owned()
}

/// Canonical comparison key for paths so bookmarks sort deterministically
/// across platforms and match even if separator styles differ.
fn path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) { raw.to_ascii_lowercase() } else { raw }
}

fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

/// Sorted, deduplicated collection of project bookmarks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkStore {
    bookmarks: Vec<Bookmark>,
}

impl BookmarkStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_bookmarks(mut bookmarks: Vec<Bookmark>) -> Self {
        Self::sort_and_dedup(&mut bookmarks);
        Self { bookmarks }
    }

    fn sort_and_dedup(bookmarks: &mut Vec<Bookmark>) {
        bookmarks.sort_by(|a, b| path_key(&a.path).cmp(&path_key(&b.path)).then_with(|| a.line.cmp(&b.line)));
        bookmarks.dedup_by(|later, earlier| same_path(&later.path, &earlier.path) && later.line == earlier.line);
    }

    pub fn all(&self) -> &[Bookmark] {
        &self.bookmarks
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.bookmarks.len()
    }

    /// Whether `(path, line)` currently has a bookmark.
    #[cfg(test)]
    pub fn contains(&self, path: &Path, line: usize) -> bool {
        self.bookmarks.iter().any(|b| same_path(&b.path, path) && b.line == line)
    }

    /// Toggle a bookmark at `(path, line)`. Returns `true` if added, `false` if removed.
    pub fn toggle(&mut self, path: PathBuf, line: usize, label: Option<String>) -> bool {
        if let Some(pos) = self.bookmarks.iter().position(|b| same_path(&b.path, &path) && b.line == line) {
            self.bookmarks.remove(pos);
            return false;
        }
        let cleaned = label.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        self.bookmarks.push(Bookmark { path, line, label: cleaned });
        Self::sort_and_dedup(&mut self.bookmarks);
        true
    }

    /// All bookmarks in `path`, sorted by ascending line number.
    #[cfg(test)]
    pub fn for_file(&self, path: &Path) -> Vec<&Bookmark> {
        self.bookmarks.iter().filter(|b| same_path(&b.path, path)).collect()
    }

    /// 0-based line indices bookmarked in `path`, sorted ascending.
    pub fn lines_for_file(&self, path: &Path) -> Vec<usize> {
        self.bookmarks.iter().filter(|b| same_path(&b.path, path)).map(|b| b.line).collect()
    }

    /// Next bookmark strictly after `(current_path, current_line)` in canonical
    /// `(path, line)` order, wrapping around to the first bookmark.
    pub fn next_after(&self, current_path: Option<&Path>, current_line: usize) -> Option<&Bookmark> {
        if self.bookmarks.is_empty() {
            return None;
        }
        let Some(current_path) = current_path else {
            return self.bookmarks.first();
        };
        let cur_key = path_key(current_path);
        let found = self.bookmarks.iter().find(|b| {
            let key = path_key(&b.path);
            key > cur_key || (key == cur_key && b.line > current_line)
        });
        found.or_else(|| self.bookmarks.first())
    }

    /// Previous bookmark strictly before `(current_path, current_line)` in
    /// canonical `(path, line)` order, wrapping around to the last bookmark.
    pub fn prev_before(&self, current_path: Option<&Path>, current_line: usize) -> Option<&Bookmark> {
        if self.bookmarks.is_empty() {
            return None;
        }
        let Some(current_path) = current_path else {
            return self.bookmarks.last();
        };
        let cur_key = path_key(current_path);
        let found = self.bookmarks.iter().rev().find(|b| {
            let key = path_key(&b.path);
            key < cur_key || (key == cur_key && b.line < current_line)
        });
        found.or_else(|| self.bookmarks.last())
    }

    /// Adjust bookmark line numbers in `path` after lines are inserted
    /// (`line_delta > 0`) or deleted (`line_delta < 0`) starting at `edit_line`.
    /// Returns `true` if any bookmark line changed.
    pub fn adjust_for_edit(&mut self, path: &Path, edit_line: usize, line_delta: isize) -> bool {
        if line_delta == 0 {
            return false;
        }
        let mut changed = false;
        for bookmark in &mut self.bookmarks {
            if !same_path(&bookmark.path, path) {
                continue;
            }
            if line_delta > 0 {
                if bookmark.line >= edit_line {
                    bookmark.line = bookmark.line.saturating_add(line_delta as usize);
                    changed = true;
                }
            } else {
                let removed = line_delta.unsigned_abs();
                if bookmark.line >= edit_line + removed {
                    bookmark.line -= removed;
                    changed = true;
                } else if bookmark.line > edit_line {
                    bookmark.line = edit_line;
                    changed = true;
                }
            }
        }
        if changed {
            Self::sort_and_dedup(&mut self.bookmarks);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_adds_sorts_deduplicates_and_removes() {
        let mut store = BookmarkStore::new();
        let a = PathBuf::from("/proj/src/a.rs");
        let b = PathBuf::from("/proj/src/b.rs");

        assert!(store.toggle(b.clone(), 10, Some("  fn beta()  ".into())));
        assert!(store.toggle(a.clone(), 20, Some("let x = 1;".into())));
        assert!(store.toggle(a.clone(), 5, None));

        assert_eq!(store.len(), 3);
        assert!(store.contains(&a, 5));
        assert!(store.contains(&a, 20));
        assert!(store.contains(&b, 10));
        assert_eq!(store.lines_for_file(&a), vec![5, 20]);
        assert_eq!(store.for_file(&b)[0].label.as_deref(), Some("fn beta()"));

        // Toggling an existing bookmark removes it.
        assert!(!store.toggle(a.clone(), 20, None));
        assert_eq!(store.len(), 2);
        assert!(!store.contains(&a, 20));
        assert_eq!(store.lines_for_file(&a), vec![5]);
    }

    #[test]
    fn next_and_previous_wrap_across_multiple_files() {
        let a = PathBuf::from("/proj/a.rs");
        let b = PathBuf::from("/proj/b.rs");
        let c = PathBuf::from("/proj/c.rs");

        let store = BookmarkStore::from_bookmarks(vec![
            Bookmark { path: c.clone(), line: 3, label: None },
            Bookmark { path: a.clone(), line: 12, label: None },
            Bookmark { path: a.clone(), line: 2, label: None },
            Bookmark { path: b.clone(), line: 7, label: None },
        ]);

        // Forward walk from a.rs:0 -> a:2 -> a:12 -> b:7 -> c:3 -> wraps to a:2
        assert_eq!(store.next_after(Some(&a), 0).map(|bm| (&bm.path, bm.line)), Some((&a, 2)));
        assert_eq!(store.next_after(Some(&a), 2).map(|bm| (&bm.path, bm.line)), Some((&a, 12)));
        assert_eq!(store.next_after(Some(&a), 12).map(|bm| (&bm.path, bm.line)), Some((&b, 7)));
        assert_eq!(store.next_after(Some(&b), 7).map(|bm| (&bm.path, bm.line)), Some((&c, 3)));
        assert_eq!(store.next_after(Some(&c), 3).map(|bm| (&bm.path, bm.line)), Some((&a, 2)));

        // Backward walk from a.rs:2 -> wraps to c:3 -> b:7 -> a:12 -> a:2
        assert_eq!(store.prev_before(Some(&a), 2).map(|bm| (&bm.path, bm.line)), Some((&c, 3)));
        assert_eq!(store.prev_before(Some(&c), 3).map(|bm| (&bm.path, bm.line)), Some((&b, 7)));
        assert_eq!(store.prev_before(Some(&b), 7).map(|bm| (&bm.path, bm.line)), Some((&a, 12)));
        assert_eq!(store.prev_before(Some(&a), 12).map(|bm| (&bm.path, bm.line)), Some((&a, 2)));

        // From a file with no bookmarks between a and b:
        let mid = PathBuf::from("/proj/ab.rs");
        assert_eq!(store.next_after(Some(&mid), 50).map(|bm| (&bm.path, bm.line)), Some((&b, 7)));
        assert_eq!(store.prev_before(Some(&mid), 0).map(|bm| (&bm.path, bm.line)), Some((&a, 12)));

        // With no active file, next picks first and prev picks last.
        assert_eq!(store.next_after(None, 0).map(|bm| (&bm.path, bm.line)), Some((&a, 2)));
        assert_eq!(store.prev_before(None, 0).map(|bm| (&bm.path, bm.line)), Some((&c, 3)));
    }

    #[test]
    fn adjust_for_edit_shifts_and_deduplicates_lines() {
        let a = PathBuf::from("/proj/a.rs");
        let b = PathBuf::from("/proj/b.rs");
        let mut store = BookmarkStore::from_bookmarks(vec![
            Bookmark { path: a.clone(), line: 2, label: None },
            Bookmark { path: a.clone(), line: 10, label: None },
            Bookmark { path: a.clone(), line: 12, label: None },
            Bookmark { path: b.clone(), line: 10, label: None },
        ]);

        // Inserting 3 lines at line 5 shifts 10 -> 13 and 12 -> 15, leaves line 2 and b.rs alone.
        assert!(store.adjust_for_edit(&a, 5, 3));
        assert_eq!(store.lines_for_file(&a), vec![2, 13, 15]);
        assert_eq!(store.lines_for_file(&b), vec![10]);

        // Deleting 4 lines at line 12 clamps 13 and 15 into 12 and deduplicates them.
        assert!(store.adjust_for_edit(&a, 12, -4));
        assert_eq!(store.lines_for_file(&a), vec![2, 12]);
    }

    #[test]
    fn format_file_location_uses_relative_path_when_in_project_and_absolute_outside() {
        let root = Path::new("/workspace/dove");
        let inside = Path::new("/workspace/dove/crates/dove/src/main.rs");
        let outside = Path::new("/etc/hosts");

        assert_eq!(format_file_location(inside, Some(root), 41), "crates/dove/src/main.rs:42");
        assert_eq!(format_file_location(outside, Some(root), 0), "/etc/hosts:1");
        assert_eq!(format_file_location(inside, None, 9), "/workspace/dove/crates/dove/src/main.rs:10");
    }

    #[test]
    fn bookmark_store_round_trips_json() {
        let store = BookmarkStore::from_bookmarks(vec![
            Bookmark { path: PathBuf::from("/proj/a.rs"), line: 4, label: Some("fn main()".into()) },
            Bookmark { path: PathBuf::from("/proj/b.rs"), line: 19, label: None },
        ]);
        let json = serde_json::to_string(&store).unwrap();
        let decoded: BookmarkStore = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, store);
    }
}
