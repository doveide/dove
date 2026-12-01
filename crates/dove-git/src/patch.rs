//! Partial patches: from the [`FileDiff`] values callers make, building the
//! patches that stage, unstage or discard picked lines, and applying them
//! through `git apply`.

use std::{fs, path::Path};

use anyhow::{Result, anyhow};

use crate::cli;

/// What a diff line does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

/// One line of a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    /// The line's text, without the marker or the line break (a `\r` of a
    /// CRLF file stays).
    pub text: String,
    /// The line has no newline at the end of the file.
    pub no_newline: bool,
}

impl DiffLine {
    pub fn is_change(&self) -> bool {
        self.kind != LineKind::Context
    }
}

/// A hunk: `@@ -old_start,old_count +new_start,new_count @@ section`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// The function or section git names after the second `@@`.
    pub section: String,
    pub lines: Vec<DiffLine>,
}

impl DiffHunk {
    /// The hunk's header line.
    pub fn header(&self) -> String {
        let mut header = format!(
            "@@ -{} +{} @@",
            range(self.old_start, self.old_count),
            range(self.new_start, self.new_count)
        );
        if !self.section.is_empty() {
            header.push(' ');
            header.push_str(&self.section);
        }
        header
    }
}

fn range(start: u32, count: u32) -> String {
    if count == 1 { start.to_string() } else { format!("{start},{count}") }
}

/// How a file changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Deleted,
    Modified,
    Renamed,
}

/// One file of a diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    /// The path before (None for an added file) and after (None for a
    /// deleted one), relative to the repository root.
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub change: FileChange,
    /// The mode of an added file (`100644`, `100755`).
    pub new_mode: Option<String>,
    pub hunks: Vec<DiffHunk>,
}

impl FileDiff {
    /// The path the file goes by now.
    pub fn path(&self) -> &str {
        self.new_path.as_deref().or(self.old_path.as_deref()).unwrap_or("")
    }

    /// Whether every changed line is picked.
    pub fn covers_all(&self, picked: &dyn Fn(usize, usize) -> bool) -> bool {
        self.hunks.iter().enumerate().all(|(hunk_ix, hunk)| {
            hunk.lines
                .iter()
                .enumerate()
                .all(|(line_ix, line)| !line.is_change() || picked(hunk_ix, line_ix))
        })
    }
}

/// Which way a partial patch is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchMode {
    /// Applied as is (staging): unpicked removals stay as context and
    /// unpicked additions are left out.
    Forward,
    /// Applied with `--reverse` (unstaging, discarding): unpicked additions
    /// stay as context and unpicked removals are left out.
    Reverse,
}

/// A path for a patch header, C-quoted when git would need it.
fn quote(path: &str) -> String {
    if !path.bytes().any(|byte| matches!(byte, b'"' | b'\\' | b'\t' | b'\n' | b'\r')) {
        return path.to_string();
    }
    let mut quoted = String::from("\"");
    for ch in path.chars() {
        match ch {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\t' => quoted.push_str("\\t"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

/// The patch applying only the picked lines of `file` (`picked(hunk, line)`),
/// or None when nothing changed is picked.
///
/// In [`PatchMode::Forward`] the old side is the file as it is and the new
/// side gains the picked changes; in [`PatchMode::Reverse`] the new side is
/// the file as it is (the patch is applied with `--reverse`). The side that
/// changes is renumbered as it goes, so later hunks line up after earlier
/// ones dropped lines.
pub fn build_patch(file: &FileDiff, picked: &dyn Fn(usize, usize) -> bool, mode: PatchMode) -> Option<String> {
    let mut body = String::new();
    // Lines the changing side gained over the fixed side, in earlier hunks.
    let mut shift: i64 = 0;
    let mut any = false;
    for (hunk_ix, hunk) in file.hunks.iter().enumerate() {
        let mut lines: Vec<(char, &DiffLine)> = Vec::with_capacity(hunk.lines.len());
        let mut changes = 0;
        for (line_ix, line) in hunk.lines.iter().enumerate() {
            let pick = picked(hunk_ix, line_ix);
            let marker = match (line.kind, pick, mode) {
                (LineKind::Context, _, _) => ' ',
                (LineKind::Added, true, _) => '+',
                (LineKind::Removed, true, _) => '-',
                (LineKind::Added, false, PatchMode::Forward) => continue,
                (LineKind::Removed, false, PatchMode::Forward) => ' ',
                (LineKind::Added, false, PatchMode::Reverse) => ' ',
                (LineKind::Removed, false, PatchMode::Reverse) => continue,
            };
            if marker != ' ' {
                changes += 1;
            }
            lines.push((marker, line));
        }
        if changes == 0 {
            continue;
        }
        any = true;
        let old_count = lines.iter().filter(|(marker, _)| *marker != '+').count() as u32;
        let new_count = lines.iter().filter(|(marker, _)| *marker != '-').count() as u32;
        let (old_start, new_start) = match mode {
            PatchMode::Forward => (
                hunk.old_start,
                shifted_start(hunk.old_start, hunk.old_count, new_count, shift),
            ),
            PatchMode::Reverse => (
                shifted_start(hunk.new_start, hunk.new_count, old_count, shift),
                hunk.new_start,
            ),
        };
        shift += match mode {
            PatchMode::Forward => new_count as i64 - old_count as i64,
            PatchMode::Reverse => old_count as i64 - new_count as i64,
        };
        let header = DiffHunk {
            old_start,
            old_count,
            new_start,
            new_count,
            section: hunk.section.clone(),
            lines: Vec::new(),
        }
        .header();
        body.push_str(&header);
        body.push('\n');
        for (marker, line) in lines {
            body.push(marker);
            body.push_str(&line.text);
            body.push('\n');
            if line.no_newline {
                body.push_str("\\ No newline at end of file\n");
            }
        }
    }
    if !any {
        return None;
    }

    let path = file.path();
    let old = file.old_path.as_deref().unwrap_or(path);
    let mut patch = format!("diff --git {} {}\n", quote(&format!("a/{old}")), quote(&format!("b/{path}")));
    // Staging part of a new file creates it in the index; anything else is
    // a change to a file that exists on the side the patch applies to.
    if file.change == FileChange::Added && mode == PatchMode::Forward {
        patch.push_str(&format!(
            "new file mode {}\n--- /dev/null\n",
            file.new_mode.as_deref().unwrap_or("100644")
        ));
    } else {
        patch.push_str(&format!("--- {}\n", quote(&format!("a/{old}"))));
    }
    patch.push_str(&format!("+++ {}\n", quote(&format!("b/{path}"))));
    patch.push_str(&body);
    Some(patch)
}

/// Where a hunk starts on the side that changes, given where it starts on
/// the fixed side and the lines earlier hunks added. An empty range names the
/// line before it, so a range that becomes empty or stops being so moves by
/// one.
fn shifted_start(fixed_start: u32, fixed_count: u32, count: u32, shift: i64) -> u32 {
    let mut start = fixed_start as i64 + shift;
    if fixed_count == 0 && count > 0 {
        start += 1;
    } else if fixed_count > 0 && count == 0 {
        start -= 1;
    }
    start.max(0) as u32
}

/// Stage the picked lines of `file` (a working-tree diff).
pub fn stage_lines(root: &Path, file: &FileDiff, picked: &dyn Fn(usize, usize) -> bool) -> Result<()> {
    if file.covers_all(picked) {
        return crate::stage(root, &[file.path().to_string()]);
    }
    let patch = build_patch(file, picked, PatchMode::Forward).ok_or_else(|| anyhow!("no changed lines are picked"))?;
    cli::git_stdin(root, &["apply", "--cached", "--whitespace=nowarn", "-"], patch.as_bytes())?;
    Ok(())
}

/// Unstage the picked lines of `file` (a staged diff).
pub fn unstage_lines(root: &Path, file: &FileDiff, picked: &dyn Fn(usize, usize) -> bool) -> Result<()> {
    if file.covers_all(picked) {
        let mut paths = vec![file.path().to_string()];
        if let Some(old) = &file.old_path
            && old != file.path()
        {
            paths.push(old.clone());
        }
        return crate::unstage(root, &paths);
    }
    let patch = build_patch(file, picked, PatchMode::Reverse).ok_or_else(|| anyhow!("no changed lines are picked"))?;
    cli::git_stdin(
        root,
        &["apply", "--cached", "--reverse", "--whitespace=nowarn", "-"],
        patch.as_bytes(),
    )?;
    Ok(())
}

/// Throw away the picked lines of `file` (a working-tree diff) from the
/// working tree. Every line of an untracked file deletes the file.
pub fn discard_lines(root: &Path, file: &FileDiff, picked: &dyn Fn(usize, usize) -> bool) -> Result<()> {
    if file.covers_all(picked) {
        return discard_file(root, file);
    }
    let patch = build_patch(file, picked, PatchMode::Reverse).ok_or_else(|| anyhow!("no changed lines are picked"))?;
    cli::git_stdin(root, &["apply", "--reverse", "--whitespace=nowarn", "-"], patch.as_bytes())?;
    Ok(())
}

/// Throw away every working-tree change to `file`: restore it from the index,
/// or delete it when it is untracked.
pub fn discard_file(root: &Path, file: &FileDiff) -> Result<()> {
    let path = file.path();
    if file.change == FileChange::Added && file.old_path.is_none() && !tracked(root, path) {
        let full = root.join(path);
        fs::remove_file(&full).map_err(|err| anyhow!("deleting {path}: {err}"))?;
        return Ok(());
    }
    cli::git(root, &["checkout", "--", path])?;
    Ok(())
}

/// Whether `path` has an index entry.
fn tracked(root: &Path, path: &str) -> bool {
    cli::git(root, &["ls-files", "--", path]).is_ok_and(|out| !out.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A hunk from where it starts on each side and its lines, each led by
    /// ` `, `-` or `+`; the counts follow from them.
    fn hunk(old_start: u32, new_start: u32, section: &str, lines: &[&str]) -> DiffHunk {
        let mut diff_lines = Vec::with_capacity(lines.len());
        for line in lines {
            let (marker, text) = line.split_at(1);
            let kind = match marker {
                " " => LineKind::Context,
                "-" => LineKind::Removed,
                "+" => LineKind::Added,
                _ => panic!("no marker on {line:?}"),
            };
            diff_lines.push(DiffLine { kind, text: text.to_string(), no_newline: false });
        }
        DiffHunk {
            old_start,
            old_count: diff_lines.iter().filter(|line| line.kind != LineKind::Added).count() as u32,
            new_start,
            new_count: diff_lines.iter().filter(|line| line.kind != LineKind::Removed).count() as u32,
            section: section.to_string(),
            lines: diff_lines,
        }
    }

    /// A file changed in place.
    fn modified(path: &str, hunks: Vec<DiffHunk>) -> FileDiff {
        FileDiff {
            old_path: Some(path.to_string()),
            new_path: Some(path.to_string()),
            change: FileChange::Modified,
            new_mode: None,
            hunks,
        }
    }

    /// An untracked file, its `lines` (each led by `+`) all added.
    fn untracked(path: &str, lines: &[&str]) -> FileDiff {
        FileDiff {
            old_path: None,
            new_path: Some(path.to_string()),
            change: FileChange::Added,
            new_mode: Some("100644".to_string()),
            hunks: vec![hunk(0, 1, "", lines)],
        }
    }

    /// Two hunks of `src/queue.cpp`, the second ending without a newline.
    fn queue_diff() -> FileDiff {
        let mut file = modified(
            "src/queue.cpp",
            vec![
                hunk(1, 1, "Queue::submit", &[" one", "-two", "+TWO", "+two and a half", " three", " four"]),
                hunk(10, 11, "", &[" ten", "+ten and a bit", " eleven"]),
            ],
        );
        file.hunks[1].lines[2].no_newline = true;
        file
    }

    #[test]
    fn hunk_header_names_ranges_and_section() {
        let file = queue_diff();
        assert_eq!(file.hunks[0].header(), "@@ -1,4 +1,5 @@ Queue::submit");
        assert_eq!(file.hunks[1].header(), "@@ -10,2 +11,3 @@");
    }

    #[test]
    fn forward_patch_keeps_picked_lines_only() {
        let file = &queue_diff();
        // Pick "+TWO" (hunk 0, line 2) and "+ten and a bit" (hunk 1, line 1).
        let picked = |hunk: usize, line: usize| matches!((hunk, line), (0, 2) | (1, 1));
        let patch = build_patch(file, &picked, PatchMode::Forward).unwrap();
        let expected = "diff --git a/src/queue.cpp b/src/queue.cpp
--- a/src/queue.cpp
+++ b/src/queue.cpp
@@ -1,4 +1,5 @@ Queue::submit
 one
 two
+TWO
 three
 four
@@ -10,2 +11,3 @@
 ten
+ten and a bit
 eleven
\\ No newline at end of file
";
        assert_eq!(patch, expected);
    }

    #[test]
    fn reverse_patch_keeps_unpicked_additions_as_context() {
        let file = &queue_diff();
        // Pick "-two" only: unstaging or discarding the removal.
        let picked = |hunk: usize, line: usize| (hunk, line) == (0, 1);
        let patch = build_patch(file, &picked, PatchMode::Reverse).unwrap();
        let expected = "diff --git a/src/queue.cpp b/src/queue.cpp
--- a/src/queue.cpp
+++ b/src/queue.cpp
@@ -1,6 +1,5 @@ Queue::submit
 one
-two
 TWO
 two and a half
 three
 four
";
        assert_eq!(patch, expected);
        assert_eq!(build_patch(file, &|_, _| false, PatchMode::Reverse), None);
    }

    // `git apply` in a scratch repository.

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-git-patch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        cli::git(&dir, &["init", "-q"]).unwrap();
        cli::git(&dir, &["config", "user.name", "Dove Test"]).unwrap();
        cli::git(&dir, &["config", "user.email", "dove@example.com"]).unwrap();
        cli::git(&dir, &["config", "core.autocrlf", "false"]).unwrap();
        dir
    }

    fn index_text(root: &Path, path: &str) -> String {
        cli::git(root, &["show", &format!(":{path}")]).unwrap()
    }

    fn numbered(lines: impl IntoIterator<Item = u32>) -> String {
        lines.into_iter().map(|n| format!("line {n}\n")).collect()
    }

    #[test]
    fn partial_staging_applies_in_a_repository() {
        let root = scratch("stage");
        fs::write(root.join("f.txt"), numbered(1..=20)).unwrap();
        cli::git(&root, &["add", "f.txt"]).unwrap();
        cli::git(&root, &["commit", "-q", "-m", "base"]).unwrap();

        // Two hunks: line 2 changed with an insertion, line 17 removed and
        // two lines added at the end.
        let mut text = numbered(1..=1);
        text.push_str("line 2 changed\nline 2b\n");
        text.push_str(&numbered(3..=16));
        text.push_str(&numbered(18..=20));
        text.push_str("tail a\ntail b\n");
        fs::write(root.join("f.txt"), &text).unwrap();

        // The working tree against the index, as `git diff -U3` has it.
        let file = &modified(
            "f.txt",
            vec![
                hunk(1, 1, "", &[" line 1", "-line 2", "+line 2 changed", "+line 2b", " line 3", " line 4", " line 5"]),
                hunk(
                    14,
                    15,
                    "line 13",
                    &[" line 14", " line 15", " line 16", "-line 17", " line 18", " line 19", " line 20", "+tail a", "+tail b"],
                ),
            ],
        );
        // Pick the insertion "line 2b" and "tail b"; leave the rest.
        let pick = |hunk: usize, line: usize| {
            let line = &file.hunks[hunk].lines[line];
            line.kind == LineKind::Added && (line.text == "line 2b" || line.text == "tail b")
        };
        stage_lines(&root, file, &pick).unwrap();
        let mut expected = numbered(1..=2);
        expected.push_str("line 2b\n");
        expected.push_str(&numbered(3..=20));
        expected.push_str("tail b\n");
        assert_eq!(index_text(&root, "f.txt"), expected);
        // The working tree is untouched.
        assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), text);

        // Unstage "line 2b" again, from the index against HEAD.
        let file = &modified(
            "f.txt",
            vec![
                hunk(1, 1, "", &[" line 1", " line 2", "+line 2b", " line 3", " line 4", " line 5"]),
                hunk(18, 19, "line 17", &[" line 18", " line 19", " line 20", "+tail b"]),
            ],
        );
        let pick = |hunk: usize, line: usize| file.hunks[hunk].lines[line].text == "line 2b";
        unstage_lines(&root, file, &pick).unwrap();
        let mut expected = numbered(1..=20);
        expected.push_str("tail b\n");
        assert_eq!(index_text(&root, "f.txt"), expected);

        // Discard the removal of line 17 from the working tree, against the
        // index as it is now.
        let file = &modified(
            "f.txt",
            vec![
                hunk(1, 1, "", &[" line 1", "-line 2", "+line 2 changed", "+line 2b", " line 3", " line 4", " line 5"]),
                hunk(
                    14,
                    15,
                    "line 13",
                    &[" line 14", " line 15", " line 16", "-line 17", " line 18", " line 19", " line 20", "+tail a", " tail b"],
                ),
            ],
        );
        let pick = |hunk: usize, line: usize| {
            let line = &file.hunks[hunk].lines[line];
            line.kind == LineKind::Removed && line.text == "line 17"
        };
        discard_lines(&root, file, &pick).unwrap();
        let worktree = fs::read_to_string(root.join("f.txt")).unwrap();
        assert!(worktree.contains("line 16\nline 17\nline 18\n"));
        assert!(worktree.contains("line 2 changed\nline 2b\n"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_staging_of_an_untracked_file() {
        let root = scratch("untracked");
        fs::write(root.join("seed.txt"), "seed\n").unwrap();
        cli::git(&root, &["add", "seed.txt"]).unwrap();
        cli::git(&root, &["commit", "-q", "-m", "seed"]).unwrap();
        fs::write(root.join("new.txt"), "a\nb\nc").unwrap();

        let mut file = untracked("new.txt", &["+a", "+b", "+c"]);
        file.hunks[0].lines[2].no_newline = true;
        let pick = |_: usize, line: usize| line != 1;
        stage_lines(&root, &file, &pick).unwrap();
        assert_eq!(index_text(&root, "new.txt"), "a\nc");

        // Discarding every line of an untracked file deletes it.
        fs::write(root.join("other.txt"), "x\n").unwrap();
        let file = untracked("other.txt", &["+x"]);
        discard_lines(&root, &file, &|_, _| true).unwrap();
        assert!(!root.join("other.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
