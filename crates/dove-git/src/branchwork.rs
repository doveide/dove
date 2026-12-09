//! Work across branches: changes put aside (stashes), two branches
//! compared, and how far the branch and its upstream moved apart before a
//! pull.

use std::path::Path;

use anyhow::Result;

use crate::cli;

/// Changes put aside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// Its place in the list when it was read: `stash@{index}`.
    pub index: usize,
    /// Its commit's id: what Apply and Drop look for, as the list's
    /// places move when stashes are added or dropped.
    pub id: String,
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

    /// Where this stash is in the list now: it moves when a stash is put
    /// aside or dropped after the list was read.
    fn now(&self, root: &Path) -> Result<String> {
        let ids = cli::git(root, &["stash", "list", "--format=%H"])?;
        match ids.lines().position(|id| id.trim() == self.id) {
            Some(index) => Ok(Self::reference(index)),
            None => anyhow::bail!("“{}” is no longer among the changes put aside.", self.name),
        }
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
    let text = cli::git(root, &["stash", "list", "--format=%gs%x00%ct%x00%H"])?;
    let mut stashes = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let mut fields = line.split('\0');
        let (Some(subject), Some(time), Some(id)) = (fields.next(), fields.next(), fields.next()) else { continue };
        let (branch, name) = parse_subject(subject);
        let reference = Stash::reference(index);
        let files = cli::git(root, &["stash", "show", "--include-untracked", "--name-only", &reference])
            .or_else(|_| cli::git(root, &["stash", "show", "--name-only", &reference]))
            .map(|names| names.lines().filter(|name| !name.trim().is_empty()).count())
            .unwrap_or(0);
        stashes.push(Stash { index, id: id.trim().to_owned(), name, branch, time: time.trim().parse().unwrap_or_default(), files });
    }
    Ok(stashes)
}

/// Put `paths` (relative, with `/`) aside as `name`, untracked ones too; a
/// staged rename named by its new path takes its old path along. Every
/// other change stays where it is (an agent's edits in the same checkout).
pub fn stash_push(root: &Path, name: &str, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        anyhow::bail!("there is nothing to put aside");
    }
    let repo = crate::open(root)?;
    let head = repo.head().and_then(|head| head.peel_to_tree()).ok();
    let with_old = |paths: &[String]| -> Result<Vec<String>> {
        let mut all = paths.to_vec();
        if let Some(head) = &head {
            all.extend(crate::renamed_from(&repo, head, paths)?);
        }
        Ok(all)
    };
    let named = with_old(paths)?;
    let changed: Vec<String> = crate::file_statuses(&repo)?.into_iter().map(|file| file.path).collect();
    // Everything but the changes not named: a path naming a staged deletion
    // matches no file, and git refuses the whole stash for it.
    let others: Vec<String> =
        with_old(&changed)?.into_iter().filter(|path| !named.contains(path)).map(|path| format!(":(exclude,literal){path}")).collect();
    let mut args = vec!["stash", "push", "--include-untracked", "-m", name, "--", ":/"];
    args.extend(others.iter().map(String::as_str));
    cli::git(root, &args).map(drop)
}

/// Bring `stash` back into the working tree, dropping it once it applied
/// cleanly.
pub fn stash_apply(root: &Path, stash: &Stash) -> Result<()> {
    cli::git(root, &["stash", "pop", "--quiet", &stash.now(root)?]).map(drop)
}

/// Throw `stash` away.
pub fn stash_drop(root: &Path, stash: &Stash) -> Result<()> {
    cli::git(root, &["stash", "drop", "--quiet", &stash.now(root)?]).map(drop)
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

/// Why switching to `branch` (a remote branch "origin/x" when `remote`)
/// can't work, in words, before anything is put aside or committed for it;
/// `None` when it can. Git checks a branch out in one worktree only.
pub fn switch_problem(root: &Path, branch: &str, remote: bool) -> Option<String> {
    let local = if remote { branch.split_once('/').map_or(branch, |(_, name)| name) } else { branch };
    let listed = cli::git(root, &["worktree", "list", "--porcelain"]).ok()?;
    let here = cli::git(root, &["rev-parse", "--show-toplevel"]).ok()?;
    let here = Path::new(here.trim());
    let here = here.canonicalize().unwrap_or_else(|_| here.to_path_buf());
    let wanted = format!("branch refs/heads/{local}");
    let mut folder = None;
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            folder = Some(Path::new(path));
        } else if line == wanted
            && let Some(folder) = folder
            && folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf()) != here
        {
            return Some(format!("{local} is checked out in another folder ({}): open that folder to work on it.", folder.display()));
        }
    }
    None
}

/// What was done with the uncommitted changes before switching branches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Carried {
    /// They come along as they are.
    Along,
    /// Put aside with [`stash_push`]: the newest stash.
    Stashed,
    /// Committed as this.
    Committed(crate::sync::Made),
}

/// Switch as [`crate::sync::switch`] does once the changes were `carried`.
/// When git refuses, the changes come back as they were: the stash is
/// brought back, the commit taken back (its changes staged).
pub fn switch_carried(root: &Path, branch: &str, remote: bool, carried: &Carried) -> Result<()> {
    let Err(error) = crate::sync::switch(root, branch, remote) else { return Ok(()) };
    let restored = match carried {
        Carried::Along => Ok(()),
        // Put aside just now: the newest stash.
        Carried::Stashed => cli::git(root, &["stash", "pop", "--quiet", "stash@{0}"]).map(drop),
        Carried::Committed(made) => crate::sync::undo_commit(root, made).map(drop),
    };
    match restored {
        Ok(()) => Err(error),
        Err(restoring) => Err(anyhow::anyhow!("{error:#}\nYour changes couldn't be put back: {restoring:#}")),
    }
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
        assert_eq!(
            parse_subject("On feat/gutter-debounce: lib.rs and Cargo.toml"),
            (Some("feat/gutter-debounce".into()), "lib.rs and Cargo.toml".into())
        );
        assert_eq!(
            parse_subject("WIP on main: 1a2b3c4 Experiment: tree-sitter gutter"),
            (Some("main".into()), "Experiment: tree-sitter gutter".into())
        );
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
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Sam"],
            &["config", "user.email", "sam@dove.dev"],
            &["config", "core.autocrlf", "false"],
        ] {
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
        stash_push(&root, "a.txt and new.txt", &["a.txt".into(), "new.txt".into()]).unwrap();
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "1\n");
        assert!(!root.join("new.txt").exists());
        fs::write(root.join("a.txt"), "3\n").unwrap();
        stash_push(&root, "a.txt", &["a.txt".into()]).unwrap();
        let list = stashes(&root).unwrap();
        assert_eq!(
            list.iter().map(|s| (s.index, s.name.as_str(), s.files)).collect::<Vec<_>>(),
            [(0, "a.txt", 1), (1, "a.txt and new.txt", 2)]
        );
        assert_eq!(list[0].branch.as_deref(), Some("main"));
        stash_drop(&root, &list[0]).unwrap();
        stash_apply(&root, &list[1]).unwrap();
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
        assert_eq!(
            comparison.files,
            [FileDiff { path: "a.txt".into(), added: 1, removed: 0 }, FileDiff { path: "b.txt".into(), added: 1, removed: 0 }]
        );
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
        for args in [&["config", "user.name", "Ana"][..], &["config", "user.email", "ana@dove.dev"], &["config", "core.autocrlf", "false"]]
        {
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

    #[test]
    fn putting_aside_takes_only_the_files_named() {
        let root = scratch("stash-named");
        commit(&root, "mine.txt", "1\n");
        commit(&root, "agent.txt", "1\n");
        commit(&root, "old.txt", "moved\n");
        commit(&root, "gone.txt", "deleted\n");
        fs::write(root.join("mine.txt"), "2\n").unwrap();
        fs::write(root.join("agent.txt"), "2\n").unwrap();
        fs::write(root.join("mine new.txt"), "n\n").unwrap();
        fs::write(root.join("agent new.txt"), "n\n").unwrap();
        cli::git(&root, &["mv", "old.txt", "new.txt"]).unwrap();
        cli::git(&root, &["rm", "-q", "gone.txt"]).unwrap();
        let named = ["mine.txt".into(), "mine new.txt".into(), "new.txt".into(), "gone.txt".into()];
        stash_push(&root, "mine.txt, mine new.txt and 2 more", &named).unwrap();
        assert_eq!(fs::read_to_string(root.join("mine.txt")).unwrap(), "1\n");
        assert!(!root.join("mine new.txt").exists());
        assert!(root.join("old.txt").exists() && !root.join("new.txt").exists(), "a rename goes aside whole");
        assert!(root.join("gone.txt").exists(), "a staged deletion goes aside");
        assert_eq!(fs::read_to_string(root.join("agent.txt")).unwrap(), "2\n", "an agent's edit stays");
        assert!(root.join("agent new.txt").exists(), "an agent's new file stays");
        stash_apply(&root, &stashes(&root).unwrap()[0]).unwrap();
        assert_eq!(fs::read_to_string(root.join("mine.txt")).unwrap(), "2\n");
        assert!(
            root.join("mine new.txt").exists()
                && root.join("new.txt").exists()
                && !root.join("old.txt").exists()
                && !root.join("gone.txt").exists()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_remote_branch_with_a_local_one_switches_to_it() {
        let origin = scratch("remote-local-origin");
        commit(&origin, "a.txt", "a\n");
        let clone = std::env::temp_dir().join(format!("dove-branchwork-remote-local-clone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&clone);
        cli::git(&origin, &["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()]).unwrap();
        cli::git(&clone, &["switch", "-q", "-c", "feat"]).unwrap();
        crate::sync::switch(&clone, "origin/main", true).unwrap();
        assert_eq!(crate::sync::head_now(&clone).1.as_deref(), Some("main"));
        let _ = fs::remove_dir_all(&origin);
        let _ = fs::remove_dir_all(&clone);
    }

    #[test]
    fn a_switch_git_refuses_gives_the_changes_back() {
        let root = scratch("switch-refused");
        commit(&root, "a.txt", "1\n");
        cli::git(&root, &["branch", "feat"]).unwrap();
        let tree = std::env::temp_dir().join(format!("dove-branchwork-switch-refused-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tree);
        cli::git(&root, &["worktree", "add", "-q", &tree.to_string_lossy(), "feat"]).unwrap();
        assert!(switch_problem(&root, "feat", false).is_some_and(|problem| problem.starts_with("feat is checked out in another folder")));
        assert_eq!(switch_problem(&root, "main", false), None);
        assert_eq!(switch_problem(&tree, "feat", false), None, "the folder it is checked out in");

        fs::write(root.join("a.txt"), "2\n").unwrap();
        stash_push(&root, "a.txt", &["a.txt".into()]).unwrap();
        assert!(switch_carried(&root, "feat", false, &Carried::Stashed).is_err());
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "2\n", "the stash came back");
        assert!(stashes(&root).unwrap().is_empty());

        let (before, _) = crate::sync::head_now(&root);
        cli::git(&root, &["commit", "-qam", "carried"]).unwrap();
        let made = crate::sync::Made::now(&root, before.clone(), false).unwrap();
        assert!(switch_carried(&root, "feat", false, &Carried::Committed(made)).is_err());
        assert_eq!(crate::sync::head_now(&root).0, before, "no commit is left behind");
        assert_eq!(cli::git(&root, &["diff", "--cached", "--name-only"]).unwrap().trim(), "a.txt", "its change is staged");
        let _ = fs::remove_dir_all(&tree);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_and_drop_act_on_the_stash_shown_after_another_was_put_aside() {
        let root = scratch("stash-moved");
        commit(&root, "a.txt", "1\n");
        commit(&root, "b.txt", "1\n");
        fs::write(root.join("a.txt"), "2\n").unwrap();
        stash_push(&root, "a.txt", &["a.txt".into()]).unwrap();
        let shown = stashes(&root).unwrap();
        // Put aside elsewhere (a terminal, an agent) before the list is read again.
        fs::write(root.join("b.txt"), "2\n").unwrap();
        cli::git(&root, &["stash", "push", "-q", "-m", "b.txt"]).unwrap();
        stash_drop(&root, &shown[0]).unwrap();
        let left = stashes(&root).unwrap();
        assert_eq!(left.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["b.txt"], "the newer stash stays");
        let error = stash_apply(&root, &shown[0]).unwrap_err().to_string();
        assert!(error.contains("no longer"), "{error}");
        stash_apply(&root, &left[0]).unwrap();
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "2\n");
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "1\n");
        let _ = fs::remove_dir_all(&root);
    }
}
