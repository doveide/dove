//! A file's and a line's history: what a commit changed in numbers, and
//! how one line read in each commit that changed it.

use std::path::Path;

use anyhow::Result;

use crate::{cli, log::CommitInfo, sync};

/// How big a commit is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

/// The files commit `id` changed and its lines added and removed.
pub fn commit_stat(root: &Path, id: &str) -> Result<Stat> {
    Ok(parse_numstat(&cli::git(root, &["show", "--numstat", "--format=", "--no-renames", id])?))
}

/// Read `--numstat` lines (`added<TAB>removed<TAB>path`, `-` for binary).
pub fn parse_numstat(text: &str) -> Stat {
    let mut stat = Stat::default();
    for line in text.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(added), Some(removed), Some(_)) = (fields.next(), fields.next(), fields.next()) else { continue };
        stat.files += 1;
        stat.added += added.parse::<usize>().unwrap_or(0);
        stat.removed += removed.parse::<usize>().unwrap_or(0);
    }
    stat
}

/// How a line read after one commit changed it: the lines it replaced and
/// the lines it wrote (the first version only writes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineVersion {
    pub commit: CommitInfo,
    pub removed: Vec<String>,
    pub added: Vec<String>,
}

/// The versions of line `line` (1-based) of `path` as it is on disk,
/// newest first, at most `limit`; none while the line is not committed.
pub fn line_versions(root: &Path, path: &str, line: u32, limit: usize) -> Result<Vec<LineVersion>> {
    let Some((id, line, path)) = committed_line(root, path, line)? else { return Ok(Vec::new()) };
    let (limit, range) = (format!("-{limit}"), format!("-L{line},{line}:{path}"));
    let format = sync::LOG_FORMAT.replace("--format=", "--format=%x01");
    Ok(parse_line_log(&cli::git(root, &["log", &format, &limit, "--no-color", &range, &id])?))
}

/// Where line `line` (1-based) of `path` as it is on disk was last changed:
/// that commit, the line's number there and the file's name then. Lines
/// added or removed above it since move it from its place in the commit.
/// `None` while the line itself is not committed.
pub(crate) fn committed_line(root: &Path, path: &str, line: u32) -> Result<Option<(String, u32, String)>> {
    let blame = cli::git(root, &["blame", "--porcelain", &format!("-L{line},{line}"), "--", path])?;
    let mut header = blame.lines().next().unwrap_or_default().split_whitespace();
    let (Some(id), Some(line)) = (header.next(), header.next().and_then(|line| line.parse().ok())) else {
        anyhow::bail!("git blame said nothing of line {line} of {path}");
    };
    if id.bytes().all(|byte| byte == b'0') {
        return Ok(None);
    }
    let file = blame.lines().find_map(|line| line.strip_prefix("filename ")).unwrap_or(path);
    Ok(Some((id.to_owned(), line, file.to_owned())))
}

/// Read `git log -L` with each commit's header after a `\x01`.
pub fn parse_line_log(text: &str) -> Vec<LineVersion> {
    let mut versions: Vec<LineVersion> = Vec::new();
    let mut in_hunk = false;
    for line in text.lines() {
        if let Some(header) = line.strip_prefix('\x01') {
            in_hunk = false;
            if let Some(commit) = sync::log_lines(header).ok().and_then(|mut commits| commits.pop()) {
                versions.push(LineVersion { commit, removed: Vec::new(), added: Vec::new() });
            }
            continue;
        }
        let Some(version) = versions.last_mut() else { continue };
        if line.starts_with("@@") {
            in_hunk = true;
        } else if line.starts_with("diff --git") {
            in_hunk = false;
        } else if in_hunk {
            if let Some(removed) = line.strip_prefix('-') {
                version.removed.push(removed.to_owned());
            } else if let Some(added) = line.strip_prefix('+') {
                version.added.push(added.to_owned());
            }
        }
    }
    versions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_counts_files_and_lines() {
        let stat = parse_numstat("12\t3\tcrates/a.rs\n-\t-\tlogo.png\n14\t4\tcrates/b.rs\n");
        assert_eq!(stat, Stat { files: 3, added: 26, removed: 7 });
    }

    #[test]
    fn each_version_has_what_it_replaced_and_wrote() {
        let log = [
            "\x01c2\0c1\0Worker\0w@dove.dev\x00300\0Make the debounce configurable",
            "",
            "diff --git a/g.rs b/g.rs",
            "--- a/g.rs",
            "+++ b/g.rs",
            "@@ -41,1 +41,1 @@",
            "-    let debounce = Duration::from_millis(150);",
            "+    let debounce = settings.gutter.debounce();",
            "\x01c1\0\0Sam Ortiz\0s@dove.dev\x00100\0Split gutter",
            "",
            "diff --git a/g.rs b/g.rs",
            "--- /dev/null",
            "+++ b/g.rs",
            "@@ -0,0 +41,1 @@",
            "+    let debounce = Duration::from_millis(80);",
        ]
        .join("\n");
        let versions = parse_line_log(&log);
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].commit.summary, "Make the debounce configurable");
        assert_eq!(versions[0].removed, ["    let debounce = Duration::from_millis(150);"]);
        assert_eq!(versions[0].added, ["    let debounce = settings.gutter.debounce();"]);
        assert_eq!(versions[1].commit.author, "Sam Ortiz");
        assert!(versions[1].removed.is_empty());
        assert_eq!(versions[1].added, ["    let debounce = Duration::from_millis(80);"]);
    }

    #[test]
    fn a_line_read_through_its_commits() {
        let root = std::env::temp_dir().join(format!("dove-line-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| cli::git(&root, args).unwrap();
        git(&["init", "-q"]);
        git(&["config", "user.name", "Sam"]);
        git(&["config", "user.email", "sam@dove.dev"]);
        git(&["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("a.rs"), "fn a() {\n    let d = 80;\n}\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "First"]);
        std::fs::write(root.join("a.rs"), "fn a() {\n    let d = 150;\n}\n").unwrap();
        git(&["commit", "-qam", "Second"]);
        let versions = line_versions(&root, "a.rs", 2, 10).unwrap();
        assert_eq!(versions.iter().map(|v| v.commit.summary.as_str()).collect::<Vec<_>>(), ["Second", "First"]);
        assert_eq!(versions[0].removed, ["    let d = 80;"]);
        assert_eq!(versions[0].added, ["    let d = 150;"]);
        let head = git(&["rev-parse", "HEAD"]);
        assert_eq!(commit_stat(&root, head.trim()).unwrap(), Stat { files: 1, added: 1, removed: 1 });

        // Lines not committed above it: the line is read where it is now.
        std::fs::write(root.join("a.rs"), "// new\n// new\nfn a() {\n    let d = 150;\n}\n").unwrap();
        let versions = line_versions(&root, "a.rs", 4, 10).unwrap();
        assert_eq!(versions.iter().map(|v| v.commit.summary.as_str()).collect::<Vec<_>>(), ["Second", "First"]);
        assert!(line_versions(&root, "a.rs", 1, 10).unwrap().is_empty(), "a line not committed has no history");
        let _ = std::fs::remove_dir_all(&root);
    }
}
