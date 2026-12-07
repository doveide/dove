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
    format!("Write the commit message for this staged change:\n\n{}", clip(staged))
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
    format!("Explain this commit, \"{summary}\":\n\n{}", clip(diff))
}

pub const PREREVIEW_SYSTEM: &str = "You pre-review pull requests for the person about to read them. List at most five things worth a look, most important first. Write each on one line as KIND | what to look at, in under ten words | path:line, where KIND is risk (a likely bug), idea (a simplification or duplication) or nit (small cleanups). Give the line in the new version of the file. Write nothing else.";

pub fn prereview_prompt(title: &str, diff: &str) -> String {
    format!("Pull request \"{title}\":\n\n{}", clip(diff))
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
        assert_eq!(commit_message("```\nMake the gutter debounce configurable\n\nAdds a setting.\n```\n"), "Make the gutter debounce configurable\n\nAdds a setting.");
        assert_eq!(commit_message("\"Fix the build\""), "Fix the build");
    }

    #[test]
    fn findings_are_read_line_by_line() {
        let answer = "Here you go:\n- risk | Posts without a date are dropped | src/index.ts:44\nidea | formatDate repeats lib/date.ts | src/format.ts:12\nnit | 2 unused imports | src/feed.ts:1\nnit | no place given\n";
        assert_eq!(
            findings(answer),
            [
                Finding { kind: FindingKind::Risk, title: "Posts without a date are dropped".into(), path: "src/index.ts".into(), line: 44 },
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
}
