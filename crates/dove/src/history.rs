//! Back and forward through the files that were in front, as a browser
//! goes through pages.

use std::path::{Path, PathBuf};

/// The most files kept; the oldest go first.
const MAX: usize = 50;

/// The files that were in front, oldest first, and which one is now.
#[derive(Default)]
pub struct History {
    files: Vec<PathBuf>,
    at: usize,
}

impl History {
    /// `path` came to the front: it follows the current one, and what was
    /// ahead (after going back) is dropped. Going back or forward brings the
    /// current file to the front, which changes nothing.
    pub fn visit(&mut self, path: &Path) {
        if self.files.get(self.at).is_some_and(|current| current == path) {
            return;
        }
        self.files.truncate(self.at + 1);
        self.files.push(path.to_path_buf());
        if self.files.len() > MAX {
            self.files.remove(0);
        }
        self.at = self.files.len() - 1;
    }

    pub fn can_go_back(&self) -> bool {
        self.at > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.at + 1 < self.files.len()
    }

    /// Step back; the file to show.
    pub fn back(&mut self) -> Option<&Path> {
        self.can_go_back().then(|| {
            self.at -= 1;
            self.files[self.at].as_path()
        })
    }

    /// Step forward; the file to show.
    pub fn forward(&mut self) -> Option<&Path> {
        self.can_go_forward().then(|| {
            self.at += 1;
            self.files[self.at].as_path()
        })
    }

    /// The files that were in front, the latest first, each once: Ctrl K's
    /// "Where you were".
    pub fn recent(&self, limit: usize) -> Vec<PathBuf> {
        let mut recent: Vec<PathBuf> = Vec::with_capacity(limit);
        let seen = if self.files.is_empty() { &[][..] } else { &self.files[..=self.at] };
        for path in seen.iter().rev() {
            if recent.len() == limit {
                break;
            }
            if !recent.contains(path) {
                recent.push(path.clone());
            }
        }
        recent
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn visited(files: &[&str]) -> History {
        let mut history = History::default();
        for file in files {
            history.visit(Path::new(file));
        }
        history
    }

    #[test]
    fn recent_files_come_latest_first_once_each() {
        let history = visited(&["a", "b", "a", "c", "b"]);
        let recent: Vec<PathBuf> = history.recent(3);
        assert_eq!(recent, [PathBuf::from("b"), PathBuf::from("c"), PathBuf::from("a")]);
        assert!(History::default().recent(3).is_empty());
    }

    #[test]
    fn back_then_forward_returns_to_where_it_was() {
        let mut history = visited(&["a", "b", "c"]);
        assert_eq!(history.back(), Some(Path::new("b")));
        assert_eq!(history.back(), Some(Path::new("a")));
        assert_eq!(history.back(), None);
        assert_eq!(history.forward(), Some(Path::new("b")));
    }

    #[test]
    fn the_file_gone_back_to_coming_to_the_front_keeps_what_is_ahead() {
        let mut history = visited(&["a", "b"]);
        history.back();
        history.visit(Path::new("a"));
        assert!(history.can_go_forward());
    }

    #[test]
    fn another_file_after_going_back_drops_what_was_ahead() {
        let mut history = visited(&["a", "b", "c"]);
        history.back();
        history.visit(Path::new("d"));
        assert!(!history.can_go_forward());
        assert_eq!(history.back(), Some(Path::new("b")));
    }

    #[test]
    fn the_oldest_files_go_first() {
        let mut history = History::default();
        for ix in 0..MAX + 5 {
            history.visit(Path::new(&ix.to_string()));
        }
        let mut steps = 0;
        while history.back().is_some() {
            steps += 1;
        }
        assert_eq!(steps, MAX - 1);
    }
}
