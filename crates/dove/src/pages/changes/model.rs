//! What the Changes view says, worked out with no UI: how a path is shown
//! on a row ("lib.rs  dove-git/src"), how much of a file is staged, the
//! Commit button's words, the "Not committed yet" line, ages ("2h ago",
//! "yesterday"), and which of the working tree's files are yours rather
//! than an agent's.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

use dove_git::{ChangeKind, FileStatus};

/// How much of a file is staged: the row's checkbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staged {
    No,
    /// Some of its changes (a dash), with how many blocks of how many when
    /// known ("2 of 3 blocks").
    Partly,
    All,
}

impl Staged {
    pub fn of(file: &FileStatus) -> Self {
        match (file.staged.is_some(), file.unstaged.is_some()) {
            (true, false) => Staged::All,
            (true, true) => Staged::Partly,
            _ => Staged::No,
        }
    }
}

/// One of your changed files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mine {
    /// Relative to the repository, with `/`.
    pub path: String,
    pub staged: Staged,
    /// What changed, for the letter on the right.
    pub kind: ChangeKind,
    pub added: usize,
    pub removed: usize,
}

/// Your files: the repository's changed files that no agent has pending,
/// and every staged file, an agent's too: the next commit takes it.
/// `pending` holds the agents' files, absolute. What is staged comes first
/// (it is what the next commit takes), each part as the file tree lists
/// them: folders first. Files just kept from an agent (`arrived`: when, and
/// their place in what was kept) come after your own, in the order kept.
pub fn mine(files: &[FileStatus], root: &Path, pending: &HashSet<PathBuf>, arrived: &HashMap<String, (Instant, usize)>) -> Vec<Mine> {
    let mut mine: Vec<Mine> = files
        .iter()
        .filter(|file| file.staged.is_some() || !pending.contains(&root.join(&file.path)))
        .map(|file| Mine {
            path: file.path.clone(),
            staged: Staged::of(file),
            // What the file is to the commit: its staged change when it has
            // one, else what is on disk.
            kind: file.staged.or(file.unstaged).unwrap_or(ChangeKind::Modified),
            added: file.staged_stat.added + file.unstaged_stat.added,
            removed: file.staged_stat.deleted + file.unstaged_stat.deleted,
        })
        .collect();
    mine.sort_by(|a, b| {
        (a.staged == Staged::No)
            .cmp(&(b.staged == Staged::No))
            .then_with(|| arrived.get(&a.path).cmp(&arrived.get(&b.path)))
            .then_with(|| crate::changes::tree_order(&a.path, &b.path))
    });
    mine
}

/// A path as a row shows it: the name, and the folder it is in by its last
/// two names ("dove-git/src"), or by one when the first is only a
/// container of packages ("crates/dove-git" is "dove-git").
pub fn name_and_folder(path: &str) -> (String, String) {
    let path = path.trim_end_matches('/');
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    const CONTAINERS: &[&str] = &["crates", "packages", "apps", "libs", "modules", "projects"];
    let shown = match parts.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first, last] if CONTAINERS.contains(first) => (*last).to_owned(),
        [.., a, b] => format!("{a}/{b}"),
    };
    (name.to_owned(), shown)
}

/// The folder a header shows beside the name: the whole folder.
pub fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The Commit button's words for `staged` files of yours.
pub fn commit_label(staged: usize, amend: bool) -> String {
    match (staged, amend) {
        (0, true) => "Amend message".into(),
        (0, false) => "Nothing staged".into(),
        (1, true) => "Amend with 1 file".into(),
        (n, true) => format!("Amend with {n} files"),
        (1, false) => "Commit 1 file".into(),
        (n, false) => format!("Commit {n} files"),
    }
}

/// "3 files", "1 file".
pub fn files(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// The "Not committed yet" row's second line: "2 yours · 3 from agents".
pub fn uncommitted(mine: usize, agents: usize) -> String {
    match (mine, agents) {
        (mine, 0) => format!("{mine} yours"),
        (0, agents) => format!("{agents} from agents"),
        (mine, agents) => format!("{mine} yours · {agents} from agents"),
    }
}

/// How long ago something was, `seconds` ago, as the history says it:
/// "now", "4 min ago", "2h ago", "yesterday", "3 days ago", "2 weeks ago".
pub fn ago(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (minute, hour, day) = (60, 3600, 86_400);
    match seconds {
        s if s < minute => "now".into(),
        s if s < hour => format!("{} min ago", s / minute),
        s if s < day => format!("{}h ago", s / hour),
        s if s < 14 * day => match super::gitkit::days_back(s) {
            ..=1 => "yesterday".into(),
            days => format!("{days} days ago"),
        },
        s if s < 60 * day => format!("{} weeks ago", s / (7 * day)),
        s => format!("{} months ago", s / (30 * day)),
    }
}

/// How old a branch is, for its row: "3 weeks old", "2 days old".
pub fn age(seconds: i64) -> String {
    let words = ago(seconds);
    match words.as_str() {
        "now" => "new".into(),
        "yesterday" => "1 day old".into(),
        "1h ago" => "1 hour old".into(),
        _ => words.replace(" ago", " old").replace("h old", " hours old"),
    }
}

/// The one-line summary a pull request row gives of where it stands.
pub fn review_words(state: crate::github::ReviewState, mine: bool) -> &'static str {
    use crate::github::ReviewState;
    match state {
        ReviewState::ChangesRequested => "Changes requested",
        ReviewState::Approved => "Approved",
        ReviewState::Requested => "Waiting for your review",
        ReviewState::Required if mine => "Waiting for review",
        ReviewState::Required => "Awaiting review",
        ReviewState::None if mine => "No reviews yet",
        ReviewState::None => "Open",
    }
}

/// Puts an agent's files in the order it first wrote them (`edited`: every
/// edit's path, oldest first), the order the task went in; files it never
/// edited (seen only on disk) go last, as they were.
pub fn in_edit_order<T>(files: &mut [T], path_of: impl Fn(&T) -> Option<&Path>, edited: &[PathBuf]) {
    files.sort_by_key(|file| path_of(file).and_then(|path| edited.iter().position(|edit| edit == path)).unwrap_or(usize::MAX));
}

/// How big a unified diff is ("6 files · +210 −88").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffSize {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

/// The size of `diff`, as `git diff` or `gh pr diff` print it. A file's
/// header lines (up to its first `@@`) are not lines of it, whatever they
/// start with.
pub fn diff_size(diff: &str) -> DiffSize {
    let mut size = DiffSize::default();
    let mut header = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            size.files += 1;
            header = true;
        } else if line.starts_with("@@") {
            header = false;
        } else if !header && line.starts_with('+') {
            size.added += 1;
        } else if !header && line.starts_with('-') {
            size.removed += 1;
        }
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_git::LineStat;

    fn status(path: &str, staged: Option<ChangeKind>, unstaged: Option<ChangeKind>) -> FileStatus {
        FileStatus {
            path: path.into(),
            staged,
            unstaged,
            staged_stat: LineStat { added: 1, deleted: 0 },
            unstaged_stat: LineStat { added: 2, deleted: 3 },
        }
    }

    #[test]
    fn your_files_leave_out_what_agents_have_pending() {
        let root = Path::new("/r");
        let files = [
            status("Cargo.lock", None, Some(ChangeKind::Modified)),
            status("crates/dove-git/src/lib.rs", Some(ChangeKind::Modified), None),
            status("crates/dove-git/src/gutter.rs", None, Some(ChangeKind::Modified)),
            status("Cargo.toml", Some(ChangeKind::Modified), Some(ChangeKind::Modified)),
            status("new.txt", None, Some(ChangeKind::Untracked)),
            status("docs/notes.md", None, Some(ChangeKind::Modified)),
        ];
        let pending = HashSet::from([root.join("crates/dove-git/src/gutter.rs")]);
        let mine = mine(&files, root, &pending, &HashMap::new());
        let rows: Vec<_> = mine.iter().map(|file| (file.path.as_str(), file.staged, file.kind)).collect();
        assert_eq!(
            rows,
            [
                ("crates/dove-git/src/lib.rs", Staged::All, ChangeKind::Modified),
                ("Cargo.toml", Staged::Partly, ChangeKind::Modified),
                ("docs/notes.md", Staged::No, ChangeKind::Modified),
                ("Cargo.lock", Staged::No, ChangeKind::Modified),
                ("new.txt", Staged::No, ChangeKind::Untracked),
            ],
            "staged first, each part as the file tree lists them: folders first"
        );
        assert_eq!((mine[1].added, mine[1].removed), (3, 3), "staged and unstaged lines add up");
    }

    #[test]
    fn files_just_kept_follow_yours_in_the_order_kept() {
        let root = Path::new("/r");
        let files = [
            status("crates/dove-git/src/lib.rs", Some(ChangeKind::Modified), None),
            status("crates/dove/src/settings.rs", None, Some(ChangeKind::Modified)),
            status("crates/dove-git/src/gutter.rs", None, Some(ChangeKind::Modified)),
            status("crates/dove-git/Cargo.toml", None, Some(ChangeKind::Modified)),
            status("docs/settings.md", None, Some(ChangeKind::Modified)),
        ];
        let now = Instant::now();
        let arrived = HashMap::from([
            ("crates/dove-git/src/gutter.rs".to_string(), (now, 0)),
            ("crates/dove/src/settings.rs".to_string(), (now, 1)),
            ("docs/settings.md".to_string(), (now, 2)),
        ]);
        let paths: Vec<_> = mine(&files, root, &HashSet::new(), &arrived).into_iter().map(|file| file.path).collect();
        assert_eq!(
            paths,
            [
                "crates/dove-git/src/lib.rs",
                "crates/dove-git/Cargo.toml",
                "crates/dove-git/src/gutter.rs",
                "crates/dove/src/settings.rs",
                "docs/settings.md"
            ],
            "staged, then yours, then the kept files as the agent listed them"
        );
    }

    #[test]
    fn rows_show_a_name_and_a_short_folder() {
        assert_eq!(name_and_folder("crates/dove-git/src/lib.rs"), ("lib.rs".into(), "dove-git/src".into()));
        assert_eq!(name_and_folder("crates/dove-git/Cargo.toml"), ("Cargo.toml".into(), "dove-git".into()));
        assert_eq!(name_and_folder("docs/settings.md"), ("settings.md".into(), "docs".into()));
        assert_eq!(name_and_folder("Cargo.toml"), ("Cargo.toml".into(), String::new()));
        assert_eq!(name_and_folder("a/b/c/d.rs"), ("d.rs".into(), "b/c".into()));
        assert_eq!(folder_of("crates/dove-git/src/gutter.rs"), "crates/dove-git/src");
    }

    #[test]
    fn the_commit_button_counts_what_is_staged() {
        assert_eq!(commit_label(0, false), "Nothing staged");
        assert_eq!(commit_label(1, false), "Commit 1 file");
        assert_eq!(commit_label(3, false), "Commit 3 files");
        assert_eq!(commit_label(0, true), "Amend message");
        assert_eq!(uncommitted(2, 3), "2 yours · 3 from agents");
        assert_eq!(uncommitted(2, 0), "2 yours");
        assert_eq!(uncommitted(0, 1), "1 from agents");
    }

    #[test]
    fn ages_read_like_the_history() {
        assert_eq!(ago(5), "now");
        assert_eq!(ago(4 * 60 + 10), "4 min ago");
        assert_eq!(ago(2 * 3600 + 59), "2h ago");
        assert_eq!(ago(86_400), "yesterday");
        assert_eq!(ago(3 * 86_400), "3 days ago");
        assert_eq!(ago(21 * 86_400), "3 weeks ago");
        assert_eq!(age(21 * 86_400), "3 weeks old");
        assert_eq!(age(3 * 3600), "3 hours old");
        assert_eq!(age(90 * 60), "1 hour old");
        assert_eq!(ago(-10), "now", "a clock ahead of the commit");
    }

    #[test]
    fn agent_files_go_in_the_order_they_were_first_written() {
        let edited: Vec<PathBuf> =
            ["/r/gutter.rs", "/r/settings.rs", "/r/gutter.rs", "/r/docs/settings.md"].iter().map(PathBuf::from).collect();
        // The change set lists them in tree order.
        let mut files = vec![Some("/r/docs/settings.md"), None, Some("/r/settings.rs"), Some("/r/gutter.rs")];
        in_edit_order(&mut files, |file| file.map(Path::new), &edited);
        assert_eq!(files, [Some("/r/gutter.rs"), Some("/r/settings.rs"), Some("/r/docs/settings.md"), None]);
    }

    #[test]
    fn a_diff_is_measured_without_its_headers() {
        let diff = "diff --git a/q.sql b/q.sql\n--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n--- a comment\n+-- a better comment\n select 1;\ndiff --git a/new.rs b/new.rs\nnew file mode 100644\n--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,2 @@\n+fn a() {}\n+fn b() {}\n";
        assert_eq!(diff_size(diff), DiffSize { files: 2, added: 3, removed: 1 });
    }

    #[test]
    fn a_staged_file_an_agent_has_pending_is_yours_to_commit() {
        let root = Path::new("/r");
        let files = [
            status("a.rs", Some(ChangeKind::Modified), None),
            status("b.rs", Some(ChangeKind::Modified), None),
            status("c.rs", None, Some(ChangeKind::Modified)),
        ];
        let pending = HashSet::from([root.join("b.rs"), root.join("c.rs")]);
        let paths: Vec<_> = mine(&files, root, &pending, &HashMap::new()).into_iter().map(|file| file.path).collect();
        assert_eq!(paths, ["a.rs", "b.rs"], "the commit takes b.rs too");
    }
}
