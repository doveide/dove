//! Who last changed each line of a file (`git blame`), for the editor's
//! blame column and the note at the end of the line you're on.

use std::path::Path;

use anyhow::Result;

use crate::cli;

/// The id git blame gives lines no commit has yet.
const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

/// A commit that last changed some lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlameCommit {
    /// The full hex id (all zeros for lines not committed yet).
    pub id: String,
    pub author: String,
    pub email: String,
    /// Author time, seconds since the Unix epoch.
    pub time: i64,
    pub summary: String,
}

impl BlameCommit {
    pub fn short_id(&self) -> &str {
        &self.id[..self.id.len().min(7)]
    }

    /// Lines changed in the working tree (or the editor) and not committed.
    pub fn is_uncommitted(&self) -> bool {
        self.id == UNCOMMITTED
    }
}

/// A file's blame: its commits, and for each line (0-based) the index of
/// the commit that last changed it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    pub lines: Vec<usize>,
}

/// Consecutive lines last changed by one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// The first line, 0-based.
    pub start: usize,
    pub len: usize,
    /// Index into [`Blame::commits`].
    pub commit: usize,
}

impl Blame {
    /// The commit that last changed `line` (0-based).
    pub fn commit_of(&self, line: usize) -> Option<&BlameCommit> {
        self.commits.get(*self.lines.get(line)?)
    }

    /// The run of lines holding `line`.
    pub fn run_at(&self, line: usize) -> Option<Run> {
        let commit = *self.lines.get(line)?;
        let start = (0..line).rev().take_while(|&at| self.lines[at] == commit).last().unwrap_or(line);
        let end = (line..self.lines.len()).take_while(|&at| self.lines[at] == commit).last().unwrap_or(line);
        Some(Run { start, len: end + 1 - start, commit })
    }
}

/// How recent a change is, for the colour of its lines' mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Age {
    Today,
    ThisWeek,
    ThisMonth,
    Older,
}

impl Age {
    /// The age of a change made at `time`, `now` (seconds since the epoch).
    pub fn of(time: i64, now: i64) -> Self {
        const DAY: i64 = 24 * 60 * 60;
        match now.saturating_sub(time) {
            age if age < DAY => Self::Today,
            age if age < 7 * DAY => Self::ThisWeek,
            age if age < 31 * DAY => Self::ThisMonth,
            _ => Self::Older,
        }
    }
}

/// The blame of `relative` (with `/`) in the repository at `root`: of the
/// file on disk, or of `contents` when given (an editor's unsaved text).
pub fn file(root: &Path, relative: &str, contents: Option<&str>) -> Result<Blame> {
    let porcelain = match contents {
        Some(contents) => cli::git_stdin(root, &["blame", "--porcelain", "--contents", "-", "--", relative], contents.as_bytes())?,
        None => cli::git(root, &["blame", "--porcelain", "--", relative])?,
    };
    Ok(parse(&porcelain))
}

/// The repository's `user.email`, to call your commits "you".
pub fn me(root: &Path) -> Option<String> {
    cli::git(root, &["config", "user.email"]).ok().map(|email| email.trim().to_owned()).filter(|email| !email.is_empty())
}

/// Read `git blame --porcelain`: each line's header names its commit and
/// final line; a commit's details follow its first header only.
pub fn parse(porcelain: &str) -> Blame {
    let mut blame = Blame::default();
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut current: Option<usize> = None;
    for line in porcelain.lines() {
        if line.starts_with('\t') {
            current = None;
            continue;
        }
        if current.is_none() {
            let mut fields = line.split(' ');
            let (Some(id), Some(_), Some(final_line)) = (fields.next(), fields.next(), fields.next()) else { continue };
            let Ok(final_line) = final_line.parse::<usize>() else { continue };
            if id.len() != 40 || final_line == 0 {
                continue;
            }
            let commit = *index.entry(id).or_insert_with(|| {
                blame.commits.push(BlameCommit { id: id.to_owned(), ..BlameCommit::default() });
                blame.commits.len() - 1
            });
            if blame.lines.len() < final_line {
                blame.lines.resize(final_line, commit);
            }
            blame.lines[final_line - 1] = commit;
            current = Some(commit);
            continue;
        }
        let Some(commit) = current.and_then(|ix| blame.commits.get_mut(ix)) else { continue };
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "author" => commit.author = value.to_owned(),
            "author-mail" => commit.email = value.trim_start_matches('<').trim_end_matches('>').to_owned(),
            "author-time" => commit.time = value.parse().unwrap_or_default(),
            "summary" => commit.summary = value.to_owned(),
            _ => {}
        }
    }
    blame
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn porcelain() -> String {
        [
            format!("{A} 1 1 2"),
            "author Sam Ortiz".into(),
            "author-mail <sam@dove.dev>".into(),
            "author-time 1000".into(),
            "summary Split gutter into its own crate".into(),
            "filename gutter.rs".into(),
            "\tpub struct GutterWatcher {".into(),
            format!("{A} 2 2"),
            "\t    debounce: Duration,".into(),
            format!("{UNCOMMITTED} 3 3 1"),
            "author Not Committed Yet".into(),
            "author-mail <not.committed.yet>".into(),
            "author-time 3000".into(),
            "summary Version of gutter.rs from gutter.rs".into(),
            "filename gutter.rs".into(),
            "\t    task: Task<()>,".into(),
            format!("{B} 4 4 1"),
            "author Lena K".into(),
            "author-mail <lena@dove.dev>".into(),
            "author-time 2000".into(),
            "summary Fix flicker on save".into(),
            "previous cccccccccccccccccccccccccccccccccccccccc gutter.rs".into(),
            "filename gutter.rs".into(),
            "\t}".into(),
            format!("{A} 5 5 1"),
            "filename gutter.rs".into(),
            "\t".into(),
        ]
        .join("\n")
    }

    #[test]
    fn each_line_gets_the_commit_that_last_changed_it() {
        let blame = parse(&porcelain());
        assert_eq!(blame.lines, [0, 0, 1, 2, 0]);
        let sam = blame.commit_of(1).unwrap();
        assert_eq!((sam.author.as_str(), sam.email.as_str(), sam.time), ("Sam Ortiz", "sam@dove.dev", 1000));
        assert_eq!(sam.summary, "Split gutter into its own crate");
        assert!(blame.commit_of(2).unwrap().is_uncommitted());
        assert_eq!(blame.commit_of(3).unwrap().summary, "Fix flicker on save");
        assert_eq!(blame.commit_of(9), None);
    }

    #[test]
    fn a_run_is_the_lines_around_one_from_the_same_commit() {
        let blame = parse(&porcelain());
        assert_eq!(blame.run_at(1), Some(Run { start: 0, len: 2, commit: 0 }));
        assert_eq!(blame.run_at(3), Some(Run { start: 3, len: 1, commit: 2 }));
        assert_eq!(blame.run_at(4), Some(Run { start: 4, len: 1, commit: 0 }));
    }

    #[test]
    fn ages_go_from_today_to_older() {
        const DAY: i64 = 86_400;
        let now = 100 * DAY;
        assert_eq!(Age::of(now - 2 * 3600, now), Age::Today);
        assert_eq!(Age::of(now - 5 * DAY, now), Age::ThisWeek);
        assert_eq!(Age::of(now - 21 * DAY, now), Age::ThisMonth);
        assert_eq!(Age::of(now - 40 * DAY, now), Age::Older);
    }

    #[test]
    fn blames_the_file_or_the_editors_text() {
        let root = std::env::temp_dir().join(format!("dove-blame-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| cli::git(&root, args).unwrap();
        git(&["init", "-q"]);
        git(&["config", "user.name", "Sam"]);
        git(&["config", "user.email", "sam@dove.dev"]);
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "First"]);
        let blame = file(&root, "a.txt", None).unwrap();
        assert_eq!(blame.lines.len(), 2);
        assert_eq!(blame.commit_of(0).unwrap().summary, "First");
        let edited = file(&root, "a.txt", Some("zero\none\ntwo\n")).unwrap();
        assert!(edited.commit_of(0).unwrap().is_uncommitted());
        assert_eq!(edited.commit_of(2).unwrap().summary, "First");
        let _ = std::fs::remove_dir_all(&root);
    }
}
