//! Work across branches: changes put aside (stashes), two branches
//! compared, and how far the branch and its upstream moved apart before a
//! pull.

use std::path::Path;

use anyhow::Result;

use crate::cli;

/// Changes put aside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// Its place in the list: `stash@{index}`.
    pub index: usize,
    /// What it holds, as named when it was put aside.
    pub name: String,
    /// The branch it was put aside on.
    pub branch: Option<String>,
    /// When, seconds since the Unix epoch.
    pub time: i64,
    pub files: usize,
}

impl Stash {
    fn reference(index: usize) -> String {
        format!("stash@{{{index}}}")
    }
}

/// A stash's name for `paths` (relative, with `/`): their file names, "lib.rs
/// and Cargo.toml", "a.rs, b.rs and 3 more".
pub fn stash_name(paths: &[String]) -> String {
    let names: Vec<&str> = paths.iter().map(|path| path.rsplit('/').next().unwrap_or(path)).collect();
    match names.as_slice() {
        [] => "Changes".to_owned(),
        [one] => (*one).to_owned(),
        [one, two] => format!("{one} and {two}"),
        [one, two, three] => format!("{one}, {two} and {three}"),
        [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
    }
}

/// Read a stash's reflog subject: "On main: name" for a named stash,
/// "WIP on main: 1a2b3c4 subject" otherwise. `(branch, name)`.
pub fn parse_subject(subject: &str) -> (Option<String>, String) {
    let (head, rest) = match subject.split_once(": ") {
        Some(split) => split,
        None => return (None, subject.to_owned()),
    };
    let branch = head.strip_prefix("WIP on ").or_else(|| head.strip_prefix("On ")).map(str::to_owned);
    let name = if head.starts_with("WIP on ") { rest.split_once(' ').map_or(rest, |(_, subject)| subject) } else { rest };
    (branch, name.to_owned())
}

/// Every stash, newest first.
pub fn stashes(root: &Path) -> Result<Vec<Stash>> {
    let text = cli::git(root, &["stash", "list", "--format=%gs%x00%ct"])?;
    let mut stashes = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let Some((subject, time)) = line.split_once('\0') else { continue };
        let (branch, name) = parse_subject(subject);
        let reference = Stash::reference(index);
        let files = cli::git(root, &["stash", "show", "--include-untracked", "--name-only", &reference])
            .or_else(|_| cli::git(root, &["stash", "show", "--name-only", &reference]))
            .map(|names| names.lines().filter(|name| !name.trim().is_empty()).count())
            .unwrap_or(0);
        stashes.push(Stash { index, name, branch, time: time.trim().parse().unwrap_or_default(), files });
    }
    Ok(stashes)
}

/// Put every uncommitted change aside (untracked files too) as `name`.
pub fn stash_push(root: &Path, name: &str) -> Result<()> {
    cli::git(root, &["stash", "push", "--include-untracked", "-m", name]).map(drop)
}

/// Bring stash `index` back into the working tree, dropping it once it
/// applied cleanly.
pub fn stash_apply(root: &Path, index: usize) -> Result<()> {
    cli::git(root, &["stash", "pop", "--quiet", &Stash::reference(index)]).map(drop)
}

/// Throw stash `index` away.
pub fn stash_drop(root: &Path, index: usize) -> Result<()> {
    cli::git(root, &["stash", "drop", "--quiet", &Stash::reference(index)]).map(drop)
}

/// One file that differs between two branches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

/// `head` against `base`: its commits ahead (not in `base`), behind (in
/// `base` only), and the files its side changed since they parted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    pub ahead: usize,
    pub behind: usize,
    pub files: Vec<FileDiff>,
}

impl Comparison {
    pub fn added(&self) -> usize {
        self.files.iter().map(|file| file.added).sum()
    }

    pub fn removed(&self) -> usize {
        self.files.iter().map(|file| file.removed).sum()
    }
}

/// Compare branch `head` with `base`.
pub fn compare(root: &Path, base: &str, head: &str) -> Result<Comparison> {
    let (behind, ahead) = left_right(root, &format!("{base}...{head}"))?;
    let numstat = cli::git(root, &["diff", "--numstat", "--no-renames", &format!("{base}...{head}")])?;
    let files = numstat
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let (added, removed, path) = (fields.next()?, fields.next()?, fields.next()?);
            Some(FileDiff { path: path.to_owned(), added: added.parse().unwrap_or(0), removed: removed.parse().unwrap_or(0) })
        })
        .collect();
    Ok(Comparison { ahead, behind, files })
}

/// `git rev-list --left-right --count range`: (left only, right only).
fn left_right(root: &Path, range: &str) -> Result<(usize, usize)> {
    let counts = cli::git(root, &["rev-list", "--left-right", "--count", range])?;
    let mut counts = counts.split_whitespace().map(|count| count.parse::<usize>().unwrap_or(0));
    Ok((counts.next().unwrap_or(0), counts.next().unwrap_or(0)))
}

/// The commits on `head` and not on `base`, newest first (none when either
/// is unknown here).
pub fn commits_between(root: &Path, base: &str, head: &str) -> Vec<String> {
    cli::git(root, &["rev-list", &format!("{base}..{head}")]).map(|ids| ids.lines().map(str::to_owned).collect()).unwrap_or_default()
}

/// The URL remote `name` is configured with, if it has one: as written in
/// the config, before any `url.<base>.insteadOf` rewrites it (a GitHub
/// remote fetched through a mirror is still a GitHub remote).
pub fn remote_url(root: &Path, name: &str) -> Option<String> {
    cli::git(root, &["config", "--get", &format!("remote.{name}.url")]).ok().map(|url| url.trim().to_owned()).filter(|url| !url.is_empty())
}

/// Whether `name` names a commit here (a branch, a remote branch, an id).
pub fn exists(root: &Path, name: &str) -> bool {
    cli::git(root, &["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]).is_ok()
}

/// Whether the checked-out branch has commits its upstream doesn't (or
/// no upstream at all): a push is due before a pull request opens.
pub fn unpushed(root: &Path) -> bool {
    crate::sync::upstream(root).is_none() || cli::git(root, &["rev-list", "--count", "@{u}..HEAD"]).is_ok_and(|count| count.trim() != "0")
}

/// The branch and its upstream, both moved since they parted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Diverged {
    /// Commits on the upstream the branch doesn't have.
    pub theirs: usize,
    /// Commits on the branch the upstream doesn't have.
    pub ours: usize,
    /// Whether putting ours on top of theirs meets no line both changed.
    pub clean: bool,
}

/// How the checked-out branch and its upstream moved apart; `None` when
/// one of them contains the other (a pull is a plain fast-forward or
/// nothing) or there's no upstream.
pub fn diverged(root: &Path) -> Result<Option<Diverged>> {
    if crate::sync::upstream(root).is_none() {
        return Ok(None);
    }
    let (ours, theirs) = left_right(root, "HEAD...@{u}")?;
    if ours == 0 || theirs == 0 {
        return Ok(None);
    }
    let clean = match cli::git(root, &["merge-tree", "--write-tree", "--quiet", "HEAD", "@{u}"]) {
        Ok(_) => true,
        // Exit status 1: the merge has conflicts.
        Err(error) if !format!("{error:#}").contains("usage") && !format!("{error:#}").contains("unknown option") => false,
        // A git older than 2.38: no file changed on both sides.
        Err(_) => {
            let base = cli::git(root, &["merge-base", "HEAD", "@{u}"])?;
            let base = base.trim();
            let mine = cli::git(root, &["diff", "--name-only", base, "HEAD"])?;
            let upstream = cli::git(root, &["diff", "--name-only", base, "@{u}"])?;
            !mine.lines().any(|path| upstream.lines().any(|other| other == path))
        }
    };
    Ok(Some(Diverged { theirs, ours, clean }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn stash_names_list_the_files() {
        let paths = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(stash_name(&paths(&["crates/x/src/lib.rs", "crates/x/Cargo.toml"])), "lib.rs and Cargo.toml");
        assert_eq!(stash_name(&paths(&["a.rs"])), "a.rs");
        assert_eq!(stash_name(&paths(&["a.rs", "b.rs", "c.rs"])), "a.rs, b.rs and c.rs");
        assert_eq!(stash_name(&paths(&["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"])), "a.rs, b.rs and 3 more");
    }

    #[test]
    fn stash_subjects_give_the_branch_and_the_name() {
        assert_eq!(parse_subject("On feat/gutter-debounce: lib.rs and Cargo.toml"), (Some("feat/gutter-debounce".into()), "lib.rs and Cargo.toml".into()));
        assert_eq!(parse_subject("WIP on main: 1a2b3c4 Experiment: tree-sitter gutter"), (Some("main".into()), "Experiment: tree-sitter gutter".into()));
    }

    #[test]
    fn a_github_remote_fetched_through_a_mirror_is_still_github() {
        let root = scratch("remote-url");
        cli::git(&root, &["remote", "add", "origin", "https://github.com/doveide/dove.git"]).unwrap();
        cli::git(&root, &["config", "url./srv/mirror/dove.git.insteadOf", "https://github.com/doveide/dove.git"]).unwrap();
        assert_eq!(remote_url(&root, "origin").as_deref(), Some("https://github.com/doveide/dove.git"));
        assert_eq!(remote_url(&root, "upstream"), None);
        let _ = fs::remove_dir_all(&root);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-branchwork-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.name", "Sam"], &["config", "user.email", "sam@dove.dev"], &["config", "core.autocrlf", "false"]] {
            cli::git(&dir, args).unwrap();
        }
        dir
    }

    fn commit(root: &Path, file: &str, text: &str) {
        fs::write(root.join(file), text).unwrap();
        cli::git(root, &["add", "-A"]).unwrap();
        cli::git(root, &["commit", "-qm", &format!("{file}: {text}")]).unwrap();
    }

    #[test]
    fn put_aside_then_brought_back_or_dropped() {
        let root = scratch("stash");
        commit(&root, "a.txt", "1\n");
        fs::write(root.join("a.txt"), "2\n").unwrap();
        fs::write(root.join("new.txt"), "n\n").unwrap();
        stash_push(&root, "a.txt and new.txt").unwrap();
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "1\n");
        assert!(!root.join("new.txt").exists());
        fs::write(root.join("a.txt"), "3\n").unwrap();
        stash_push(&root, "a.txt").unwrap();
        let list = stashes(&root).unwrap();
        assert_eq!(list.iter().map(|s| (s.index, s.name.as_str(), s.files)).collect::<Vec<_>>(), [(0, "a.txt", 1), (1, "a.txt and new.txt", 2)]);
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        stash_drop(&root, 0).unwrap();
        stash_apply(&root, 0).unwrap();
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "2\n");
        assert!(root.join("new.txt").exists());
        assert!(stashes(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn branches_compare_by_commits_and_files() {
        let root = scratch("compare");
        commit(&root, "a.txt", "1\n");
        cli::git(&root, &["checkout", "-qb", "feat"]).unwrap();
        commit(&root, "a.txt", "1\n2\n");
        commit(&root, "b.txt", "b\n");
        cli::git(&root, &["checkout", "-q", "main"]).unwrap();
        commit(&root, "c.txt", "c\n");
        let comparison = compare(&root, "main", "feat").unwrap();
        assert_eq!((comparison.ahead, comparison.behind), (2, 1));
        assert_eq!(comparison.files, [FileDiff { path: "a.txt".into(), added: 1, removed: 0 }, FileDiff { path: "b.txt".into(), added: 1, removed: 0 }]);
        assert_eq!((comparison.added(), comparison.removed()), (2, 0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn divergence_says_whether_both_sides_changed_the_same_lines() {
        let origin = scratch("diverged-origin");
        commit(&origin, "a.txt", "a\n");
        commit(&origin, "b.txt", "b\n");
        let clone = std::env::temp_dir().join(format!("dove-branchwork-diverged-clone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&clone);
        cli::git(&origin, &["clone", "-q", "-c", "core.autocrlf=false", &origin.to_string_lossy(), &clone.to_string_lossy()]).unwrap();
        for args in [&["config", "user.name", "Ana"][..], &["config", "user.email", "ana@dove.dev"], &["config", "core.autocrlf", "false"]] {
            cli::git(&clone, args).unwrap();
        }
        assert_eq!(diverged(&clone).unwrap(), None);
        commit(&origin, "a.txt", "a theirs\n");
        commit(&clone, "b.txt", "b mine\n");
        cli::git(&clone, &["fetch", "-q"]).unwrap();
        assert_eq!(diverged(&clone).unwrap(), Some(Diverged { theirs: 1, ours: 1, clean: true }));
        commit(&clone, "a.txt", "a mine\n");
        assert_eq!(diverged(&clone).unwrap(), Some(Diverged { theirs: 1, ours: 2, clean: false }));
        let _ = fs::remove_dir_all(&origin);
        let _ = fs::remove_dir_all(&clone);
    }
}
