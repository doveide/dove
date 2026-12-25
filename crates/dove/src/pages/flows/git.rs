//! What the Flows pages ask git about a flow file: its commits, the file at
//! one of them, who the user is, the three sides of a conflict, the
//! project's page on GitHub. All blocking: call off the UI thread.

use std::path::{Path, PathBuf};

use dove_flow::versions::{Commit, Me};

fn git(root: &Path, args: &[&str]) -> Option<String> {
    dove_git::cli::git_read(root, args).ok()
}

/// The repository root holding `path` (`None` outside git).
pub fn toplevel(path: &Path) -> Option<PathBuf> {
    let dir = if path.is_dir() { path } else { path.parent()? };
    git(dir, &["rev-parse", "--show-toplevel"]).map(|text| PathBuf::from(text.trim())).filter(|root| !root.as_os_str().is_empty())
}

/// `path` relative to `root`, with `/`.
pub fn relative(root: &Path, path: &Path) -> String {
    let root = dunce(root);
    let path = dunce(path);
    path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().replace('\\', "/")
}

/// Without Windows' `\\?\` and with one case for the drive, so prefixes compare.
fn dunce(path: &Path) -> PathBuf {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let mut text = text.to_owned();
    if text.as_bytes().get(1) == Some(&b':') {
        text[..1].make_ascii_lowercase();
    }
    PathBuf::from(text)
}

/// Fields of `git log --format` apart.
const SEP: char = '\u{1f}';

/// One `git log` line (`%h␟%an␟%ae␟%at␟%s`) as a commit (no file yet).
pub fn parse_log_line(line: &str) -> Option<Commit> {
    let mut parts = line.split(SEP);
    let hash = parts.next()?.trim().to_owned();
    let author = parts.next()?.to_owned();
    let email = parts.next()?.to_owned();
    let at = parts.next()?.trim().parse().ok()?;
    let subject = parts.next().unwrap_or_default().to_owned();
    (!hash.is_empty()).then_some(Commit { hash, author, email, at, subject, flow: None })
}

/// The commits that changed `rel`, newest first, each with the file as it
/// was then (at most `limit`).
pub fn log(root: &Path, rel: &str, limit: usize) -> Vec<Commit> {
    let format = format!("--format=%h{SEP}%an{SEP}%ae{SEP}%at{SEP}%s");
    let count = format!("-n{limit}");
    let Some(text) = git(root, &["log", &count, &format, "--", rel]) else { return Vec::new() };
    text.lines()
        .filter_map(parse_log_line)
        .map(|mut commit| {
            commit.flow = show(root, &commit.hash, rel).and_then(|text| dove_flow::parse(&text).ok());
            commit
        })
        .collect()
}

/// The file `rel` at `rev` (`HEAD`, a hash, `:2` for a conflict's side).
pub fn show(root: &Path, rev: &str, rel: &str) -> Option<String> {
    let spec = format!("{rev}:{rel}");
    git(root, &["show", &spec])
}

/// Who the user is to git.
pub fn me(root: &Path) -> Me {
    let config = |key: &str| git(root, &["config", key]).map(|text| text.trim().to_owned()).unwrap_or_default();
    Me { name: config("user.name"), email: config("user.email") }
}

/// The current branch (`None` when detached).
pub fn branch(root: &Path) -> Option<String> {
    git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|text| text.trim().to_owned())
        .filter(|branch| !branch.is_empty() && branch != "HEAD")
}

/// `origin`'s page on GitHub: `https://github.com/owner/repo`.
pub fn github_page(root: &Path) -> Option<String> {
    web_url(git(root, &["remote", "get-url", "origin"])?.trim())
}

/// A GitHub remote as its web page: `git@github.com:o/r.git` and
/// `https://github.com/o/r(.git)` → `https://github.com/o/r`.
pub fn web_url(remote: &str) -> Option<String> {
    let rest = remote
        .strip_prefix("git@github.com:")
        .or_else(|| remote.strip_prefix("ssh://git@github.com/"))
        .or_else(|| remote.strip_prefix("https://github.com/"))
        .or_else(|| remote.strip_prefix("http://github.com/"))?;
    let rest = rest.trim_end_matches('/').trim_end_matches(".git");
    (rest.split('/').count() == 2).then(|| format!("https://github.com/{rest}"))
}

/// Marks `rel` solved (after a merge was saved).
pub fn add(root: &Path, rel: &str) -> bool {
    git(root, &["add", "--", rel]).is_some()
}

/// Who wrote the other side of a merge or a cherry-pick in progress
/// (`MERGE_HEAD`'s or `CHERRY_PICK_HEAD`'s), if any. Not a rebase's:
/// `REBASE_HEAD` is your own commit there.
pub fn their_author(root: &Path) -> Option<String> {
    ["MERGE_HEAD", "CHERRY_PICK_HEAD"]
        .iter()
        .find_map(|head| git(root, &["log", "-1", "--format=%an", head]))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// The commit HEAD is on, resolved in-process without spawning `git`.
pub fn head(root: &Path) -> Option<String> {
    let dir = crate::projects::git_dir(root)?;
    let raw = std::fs::read_to_string(dir.join("HEAD")).ok()?;
    let trimmed = raw.trim();
    if let Some(reference) = trimmed.strip_prefix("ref:") {
        let reference = reference.trim();
        let ref_path = dir.join(reference);
        if let Ok(oid) = std::fs::read_to_string(&ref_path) {
            let oid = oid.trim();
            if !oid.is_empty() {
                return Some(oid.to_owned());
            }
        }
        // Worktrees store shared refs under commondir; packed refs live in `packed-refs`.
        let common = std::fs::read_to_string(dir.join("commondir"))
            .ok()
            .map(|rel| {
                let rel = PathBuf::from(rel.trim());
                if rel.is_absolute() { rel } else { dir.join(rel) }
            })
            .unwrap_or(dir);
        if let Ok(oid) = std::fs::read_to_string(common.join(reference)) {
            let oid = oid.trim();
            if !oid.is_empty() {
                return Some(oid.to_owned());
            }
        }
        if let Ok(packed) = std::fs::read_to_string(common.join("packed-refs")) {
            for line in packed.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((oid, name)) = line.split_once(' ')
                    && name.trim() == reference
                {
                    return Some(oid.to_owned());
                }
            }
        }
        return None;
    }
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Whether `old` is an ancestor of `new` (HEAD moved forward: a pull, not a
/// switch to another branch).
pub fn moved_forward(root: &Path, old: &str, new: &str) -> bool {
    git(root, &["merge-base", "--is-ancestor", old, new]).is_some()
}

/// The project flow files (`.dove/flows/*.json`, relative) that the commits
/// from `old` to `new` changed.
pub fn flows_changed(root: &Path, old: &str, new: &str) -> Vec<String> {
    let Some(text) = git(root, &["diff", "--name-only", old, new, "--", dove_flow::project::DIR]) else { return Vec::new() };
    text.lines().map(str::trim).filter(|rel| rel.ends_with(".json")).map(str::to_owned).collect()
}

/// The newest commit of `range` (`old..new`) that changed `rel`: hash,
/// author, email, subject.
pub fn last_change(root: &Path, range: &str, rel: &str) -> Option<Commit> {
    let format = format!("--format=%h{SEP}%an{SEP}%ae{SEP}%at{SEP}%s");
    git(root, &["log", "-1", &format, range, "--", rel]).and_then(|text| parse_log_line(text.trim()))
}

/// A unified diff of two texts (git's own, on temporary files).
pub fn diff_texts(old: &str, new: &str, old_name: &str, new_name: &str) -> anyhow::Result<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dove-flow-diff-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    diff_texts_in(&dir, old, new, old_name, new_name)
}

fn diff_texts_in(dir: &Path, old: &str, new: &str, old_name: &str, new_name: &str) -> anyhow::Result<String> {
    use anyhow::{Context as _, ensure};
    std::fs::create_dir(dir).with_context(|| format!("creating temporary diff folder {}", dir.display()))?;
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.to_path_buf());
    let (a, b) = (dir.join(old_name), dir.join(new_name));
    ensure!(a.parent() == Some(dir) && b.parent() == Some(dir), "invalid diff operand name");
    std::fs::write(&a, old).with_context(|| format!("writing {}", a.display()))?;
    std::fs::write(&b, new).with_context(|| format!("writing {}", b.display()))?;
    dove_git::cli::diff_no_index(dir, &a, &b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn no_index_equal_and_different_texts() {
        assert_eq!(diff_texts("same\n", "same\n", "a.json", "b.json").unwrap(), "");
        let patch = diff_texts("old\n", "new\n", "a.json", "b.json").unwrap();
        assert!(patch.starts_with("diff --git "), "{patch}");
        assert!(patch.contains("-old") && patch.contains("+new"), "{patch}");
    }

    #[test]
    fn no_index_invalid_operand_reports_error_and_cleans_temporary_files() {
        let dir = std::env::temp_dir().join(format!(
            "dove-test-diff-cleanup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let result = diff_texts_in(&dir, "old", "new", "old.json", "missing/subdir.json");
        assert!(result.is_err(), "{result:?}");
        assert!(!dir.exists(), "temporary operands removed on error");
        assert_eq!(diff_texts_in(&dir, "same", "same", "old.json", "new.json").unwrap(), "");
        assert!(!dir.exists(), "temporary operands removed on success");
    }

    #[test]
    fn log_lines_and_remotes_read() {
        let commit = parse_log_line("4f2a91c\u{1f}Sam Ortiz\u{1f}sam@x.dev\u{1f}1765131600\u{1f}Coder gets the explanation").unwrap();
        assert_eq!((commit.hash.as_str(), commit.author.as_str(), commit.at), ("4f2a91c", "Sam Ortiz", 1_765_131_600));
        assert_eq!(commit.subject, "Coder gets the explanation");
        assert_eq!(parse_log_line("garbage"), None);
        assert_eq!(web_url("git@github.com:doveide/dove.git").as_deref(), Some("https://github.com/doveide/dove"));
        assert_eq!(web_url("https://github.com/doveide/dove").as_deref(), Some("https://github.com/doveide/dove"));
        assert_eq!(web_url("https://gitlab.com/a/b"), None);
        assert_eq!(relative(Path::new("C:\\dev\\dove"), Path::new("C:\\dev\\dove\\.dove\\flows\\x.json")), ".dove/flows/x.json");
    }

    #[test]
    fn head_reads_symbolic_detached_and_packed_refs_without_spawning_git() {
        let root = std::env::temp_dir().join(format!("dove-flow-head-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let git_dir = root.join(".git");
        std::fs::create_dir_all(git_dir.join("refs").join("heads")).unwrap();

        // Loose ref
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(git_dir.join("refs").join("heads").join("main"), "0123456789abcdef0123456789abcdef01234567\n").unwrap();
        assert_eq!(head(&root).as_deref(), Some("0123456789abcdef0123456789abcdef01234567"));

        // Packed ref
        std::fs::remove_file(git_dir.join("refs").join("heads").join("main")).unwrap();
        std::fs::write(git_dir.join("packed-refs"), "# pack-refs with: peeled\nfedcba9876543210fedcba9876543210fedcba98 refs/heads/main\n")
            .unwrap();
        assert_eq!(head(&root).as_deref(), Some("fedcba9876543210fedcba9876543210fedcba98"));

        // Detached HEAD
        std::fs::write(git_dir.join("HEAD"), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n").unwrap();
        assert_eq!(head(&root).as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
