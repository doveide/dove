//! The view's AI actions as prompts and the parsing of their answers:
//! "Write it" (a commit message from what is staged), "Explain this
//! commit", "Pre-review with AI" (what in a pull request is worth a look)
//! and "Combine with AI" (one version of conflicting lines that keeps both
//! sides' intent). The model call itself is `dove_agents::native::complete`,
//! made off the UI thread; what is here is pure.

/// The role whose model answers: quick, cheap questions.
pub const ROLE: &str = "runner";

/// Diffs longer than this are cut before they are sent.
const DIFF_LIMIT: usize = 24_000;

fn clip(diff: &str) -> &str {
    if diff.len() <= DIFF_LIMIT {
        return diff;
    }
    let mut end = DIFF_LIMIT;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    &diff[..end]
}

/// `diff` as it is sent: the files in "Never send these files" left out,
/// then cut to length.
fn sendable(diff: &str) -> String {
    clip(&without(diff, |path| crate::ai::never_send(None, std::path::Path::new(path)))).to_owned()
}

/// `diff` (git's unified diff) with the text of each file `held` says to
/// leave out replaced by a note under the file's `diff --git` line.
fn without(diff: &str, held: impl Fn(&str) -> bool) -> String {
    let mut kept = String::with_capacity(diff.len());
    let mut file = String::new();
    let flush = |file: &mut String, kept: &mut String| {
        if file_held(file, &held) {
            let header = file.split_inclusive('\n').next().unwrap_or_default();
            kept.push_str(header);
            if !header.ends_with('\n') {
                kept.push('\n');
            }
            kept.push_str(crate::ai::LEFT_OUT);
            kept.push('\n');
        } else {
            kept.push_str(file);
        }
        file.clear();
    };
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            flush(&mut file, &mut kept);
        }
        file.push_str(line);
    }
    flush(&mut file, &mut kept);
    kept
}

/// Whether one file's part of a diff names a path `held` says to leave out:
/// in its `diff --git` line, or the lines before its first hunk.
fn file_held(file: &str, held: &impl Fn(&str) -> bool) -> bool {
    let mut lines = file.lines();
    let Some(first) = lines.next() else { return false };
    let Some(header) = first.strip_prefix("diff --git ") else { return false };
    let mut paths: Vec<&str> = Vec::new();
    if let Some((a, b)) = header.strip_prefix("a/").and_then(|rest| rest.split_once(" b/")) {
        paths.extend([a, b]);
    }
    for line in lines.take_while(|line| !line.starts_with("@@")) {
        let path = ["--- a/", "+++ b/", "rename from ", "rename to ", "copy from ", "copy to "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix));
        paths.extend(path.map(|path| path.trim_end_matches('\t')));
    }
    paths.iter().any(|path| held(path))
}

pub const COMMIT_SYSTEM: &str = "You write git commit messages. Answer with the message only: a summary line in the imperative mood under 60 characters, then a blank line, then one or two plain sentences saying what changed and why. No code fences, no bullet points, no quotes around it.";

const COMMIT_SUMMARY_SYSTEM: &str = "You write git commit messages. Answer with the message only: one summary line in the imperative mood under 60 characters, nothing after it. No code fences, no quotes around it.";

const COMMIT_CONVENTIONAL_SYSTEM: &str = "You write git commit messages in the Conventional Commits style. Answer with the message only: a summary line `type(scope): summary` under 72 characters, where type is one of feat, fix, docs, style, refactor, perf, test, build, ci or chore and the scope is the part of the code it touches (leave out the parentheses when none fits), the summary in the imperative mood; then a blank line, then one or two plain sentences saying what changed and why. No code fences, no bullet points, no quotes around it.";

/// The instructions for "Write it" in the style Settings › Git and GitHub ›
/// Messages AI writes picks (`git.ai_message_style`).
pub fn commit_system(style: &str) -> &'static str {
    match style {
        "summary" => COMMIT_SUMMARY_SYSTEM,
        "conventional" => COMMIT_CONVENTIONAL_SYSTEM,
        _ => COMMIT_SYSTEM,
    }
}

/// The question for "Write it": the staged diff.
pub fn commit_prompt(staged: &str) -> String {
    format!("Write the commit message for this staged change:\n\n{}", sendable(staged))
}

/// The message in an answer: fences and quotes taken off, blank lines at
/// the ends gone.
pub fn commit_message(answer: &str) -> String {
    let lines: Vec<&str> = answer.lines().filter(|line| !line.trim_start().starts_with("```")).collect();
    let text = lines.join("\n");
    let text = text.trim().trim_matches(['"', '\'', '`']).trim();
    text.to_string()
}

pub const EXPLAIN_SYSTEM: &str = "You explain git commits to the person who will review them. Answer in one or two plain sentences: what the commit changes and why it matters. No preamble, no lists, no code.";

pub fn explain_prompt(summary: &str, diff: &str) -> String {
    format!("Explain this commit, \"{summary}\":\n\n{}", sendable(diff))
}

pub const PREREVIEW_SYSTEM: &str = "You pre-review pull requests for the person about to read them. List at most five things worth a look, most important first. Write each on one line as KIND | what to look at, in under ten words | path:line, where KIND is risk (a likely bug), idea (a simplification or duplication) or nit (small cleanups). Give the line in the new version of the file. Write nothing else.";

pub fn prereview_prompt(title: &str, diff: &str) -> String {
    format!("Pull request \"{title}\":\n\n{}", sendable(diff))
}

/// What a pre-review found worth a look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub kind: FindingKind,
    pub title: String,
    pub path: String,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindingKind {
    /// A likely bug (a warning triangle).
    Risk,
    /// A simplification (a light bulb).
    Idea,
    /// Something small (a check).
    Nit,
}

/// The findings in a pre-review's answer; lines that are not findings are
/// left out.
pub fn findings(answer: &str) -> Vec<Finding> {
    answer
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches(['-', '*', ' ']).trim();
            let mut parts = line.split('|').map(str::trim);
            let kind = match parts.next()?.to_ascii_lowercase().as_str() {
                "risk" => FindingKind::Risk,
                "idea" => FindingKind::Idea,
                "nit" => FindingKind::Nit,
                _ => return None,
            };
            let title = parts.next()?.to_string();
            let (path, line) = parts.next()?.rsplit_once(':')?;
            let line = line.trim().parse().ok()?;
            (!title.is_empty() && !path.is_empty()).then(|| Finding { kind, title, path: path.trim().to_string(), line })
        })
        .take(5)
        .collect()
}

pub const COMBINE_SYSTEM: &str = "You resolve git merge conflicts. Given two versions of the same lines, write one version that keeps what each side meant. Answer with a first line starting WHY: and saying in under twelve words what the result keeps, then the resolved lines in one code block, nothing else.";

pub fn combine_prompt(path: &str, before: &str, ours: &str, theirs_name: &str, theirs: &str, after: &str) -> String {
    format!(
        "In {path}, these lines conflict.\n\nThe lines before:\n```\n{before}\n```\n\nYours:\n```\n{ours}\n```\n\n{theirs_name}'s:\n```\n{theirs}\n```\n\nThe lines after:\n```\n{after}\n```"
    )
}

/// The resolution in a combine answer: why, and the lines.
pub fn combined(answer: &str) -> Option<(String, Vec<String>)> {
    let why = answer
        .lines()
        .find_map(|line| line.trim().strip_prefix("WHY:").map(|why| why.trim().trim_end_matches('.').to_string()))
        .unwrap_or_default();
    let start = answer.find("```")?;
    let rest = &answer[start + 3..];
    let body_start = rest.find('\n')? + 1;
    let end = rest[body_start..].find("```")?;
    let lines: Vec<String> = rest[body_start..body_start + end].lines().map(str::to_string).collect();
    Some((why, lines))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_commit_message_comes_out_clean() {
        assert_eq!(
            commit_message("```\nMake the gutter debounce configurable\n\nAdds a setting.\n```\n"),
            "Make the gutter debounce configurable\n\nAdds a setting."
        );
        assert_eq!(commit_message("\"Fix the build\""), "Fix the build");
    }

    #[test]
    fn findings_are_read_line_by_line() {
        let answer = "Here you go:\n- risk | Posts without a date are dropped | src/index.ts:44\nidea | formatDate repeats lib/date.ts | src/format.ts:12\nnit | 2 unused imports | src/feed.ts:1\nnit | no place given\n";
        assert_eq!(
            findings(answer),
            [
                Finding {
                    kind: FindingKind::Risk,
                    title: "Posts without a date are dropped".into(),
                    path: "src/index.ts".into(),
                    line: 44
                },
                Finding { kind: FindingKind::Idea, title: "formatDate repeats lib/date.ts".into(), path: "src/format.ts".into(), line: 12 },
                Finding { kind: FindingKind::Nit, title: "2 unused imports".into(), path: "src/feed.ts".into(), line: 1 },
            ]
        );
    }

    #[test]
    fn a_combined_answer_gives_why_and_lines() {
        let answer = "WHY: keeps your setting and Ana's tab width.\n```rust\n        let tab_width = editorconfig::tab_width(path);\n        let debounce = settings.gutter.debounce();\n```";
        let (why, lines) = combined(answer).unwrap();
        assert_eq!(why, "keeps your setting and Ana's tab width");
        assert_eq!(lines, ["        let tab_width = editorconfig::tab_width(path);", "        let debounce = settings.gutter.debounce();"]);
        assert_eq!(combined("no code here"), None);
    }

    #[test]
    fn long_diffs_are_cut_on_a_character() {
        let long = "é".repeat(DIFF_LIMIT);
        let cut = clip(&long);
        assert!(cut.len() <= DIFF_LIMIT && cut.chars().all(|c| c == 'é'));
    }

    #[test]
    fn files_never_sent_are_left_out_of_a_diff() {
        let diff = "commit abc\n\ndiff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-a\n+b\n\
                    diff --git a/.env b/.env\nnew file mode 100644\n--- /dev/null\n+++ b/.env\n@@ -0,0 +1 @@\n+KEY=hunter2\n\
                    diff --git a/old.txt b/secrets/new.txt\nsimilarity index 90%\nrename from old.txt\nrename to secrets/new.txt\n@@ -1 +1 @@\n-x\n+TOKEN\n";
        let defaults: Vec<String> = dove_agent::privacy::DEFAULT_NEVER_SEND.iter().map(|pattern| (*pattern).to_owned()).collect();
        let kept = without(diff, |path| dove_agent::privacy::matches(&defaults, path, false));
        assert!(kept.starts_with(
            "commit abc\n\ndiff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-a\n+b\n"
        ));
        assert!(kept.contains(&format!("diff --git a/.env b/.env\n{}\n", crate::ai::LEFT_OUT)));
        assert!(kept.contains(&format!("diff --git a/old.txt b/secrets/new.txt\n{}\n", crate::ai::LEFT_OUT)));
        assert!(!kept.contains("hunter2") && !kept.contains("TOKEN"));
    }
}
