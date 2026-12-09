use core::prelude::v1::test;

use std::path::{Path, PathBuf};

use super::*;
use crate::session::testing::TempDir;

/// `home/code/repo` (a git repository) under a scratch directory, and an
/// empty agent directory.
struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new();
        tmp.mkdir("home/code/repo/.git");
        tmp.mkdir("agent");
        Self { tmp }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.tmp.path().join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        self.tmp.write(relative, text);
    }

    fn found(&self, cwd: &str) -> Vec<ContextFile> {
        let cwd = self.path(cwd);
        std::fs::create_dir_all(&cwd).unwrap();
        discover_context_files(&cwd, &self.path("home"), &self.path("agent"))
    }

    /// `(path below the scratch dir, depth)` of what `cwd` finds.
    fn summary(&self, cwd: &str) -> Vec<(String, usize)> {
        self.found(cwd)
            .into_iter()
            .map(|file| {
                let relative = file.path.strip_prefix(self.tmp.path()).unwrap().to_string_lossy().replace('\\', "/");
                (relative, file.depth)
            })
            .collect()
    }
}

fn pair(path: &str, depth: usize) -> (String, usize) {
    (path.to_owned(), depth)
}

#[test]
fn personal_then_root_down_to_the_working_directory() {
    let w = World::new();
    w.write("agent/AGENTS.md", "personal");
    w.write("home/code/repo/AGENTS.md", "root agents");
    w.write("home/code/repo/CLAUDE.md", "root claude");
    w.write("home/code/repo/.github/copilot-instructions.md", "root copilot");
    w.write("home/code/repo/.dove/rules/b-style.md", "rule b");
    w.write("home/code/repo/.dove/rules/a-tests.md", "rule a");
    w.write("home/code/repo/.dove/rules/notes.txt", "not markdown");
    w.write("home/code/repo/crates/CLAUDE.md", "crates claude");
    w.write("home/code/repo/crates/core/AGENTS.md", "core agents");
    assert_eq!(
        w.summary("home/code/repo/crates/core"),
        [
            pair("agent/AGENTS.md", 0),
            pair("home/code/repo/AGENTS.md", 2),
            pair("home/code/repo/CLAUDE.md", 2),
            pair("home/code/repo/.github/copilot-instructions.md", 2),
            pair("home/code/repo/.dove/rules/a-tests.md", 2),
            pair("home/code/repo/.dove/rules/b-style.md", 2),
            pair("home/code/repo/crates/CLAUDE.md", 1),
            pair("home/code/repo/crates/core/AGENTS.md", 0),
        ]
    );
    let found = w.found("home/code/repo/crates/core");
    assert_eq!(found[0].scope, ContextScope::User);
    assert!(found[1..].iter().all(|file| file.scope == ContextScope::Project));
    assert_eq!(found[7].content, "core agents");
}

#[test]
fn nothing_above_the_repository_root_and_only_the_cwd_outside_one() {
    let w = World::new();
    w.write("home/AGENTS.md", "home");
    w.write("home/code/CLAUDE.md", "above the root");
    w.write("home/code/repo/AGENTS.md", "root");
    assert_eq!(w.summary("home/code/repo/src"), [pair("home/code/repo/AGENTS.md", 1)]);

    // No repository: the working directory's own files only.
    w.write("home/loose/AGENTS.md", "loose");
    w.write("home/loose/inner/AGENTS.md", "inner");
    assert_eq!(w.summary("home/loose/inner"), [pair("home/loose/inner/AGENTS.md", 0)]);

    // A worktree's `.git` is a file; it marks the root the same way.
    w.write("home/tree/.git", "gitdir: elsewhere");
    w.write("home/tree/AGENTS.md", "tree root");
    assert_eq!(w.summary("home/tree/a"), [pair("home/tree/AGENTS.md", 1)]);
}

#[test]
fn only_the_personal_file_in_the_agent_directory_counts_for_the_user() {
    let w = World::new();
    w.write("home/.agents/AGENTS.md", "not dove's");
    w.write("home/.claude/CLAUDE.md", "not dove's");
    w.write("home/code/repo/.claude/CLAUDE.md", "not a known file");
    w.write("home/code/repo/.dove/AGENTS.md", "not a known file");
    assert!(w.summary("home/code/repo").is_empty());
    w.write("agent/AGENTS.md", "mine");
    assert_eq!(w.summary("home/code/repo"), [pair("agent/AGENTS.md", 0)]);
}

#[test]
fn the_same_bytes_are_read_once_and_nothing_else_is_merged() {
    let w = World::new();
    w.write("agent/AGENTS.md", "Use tabs.\n");
    w.write("home/code/repo/AGENTS.md", "Use tabs.\n");
    w.write("home/code/repo/CLAUDE.md", "Run tests.\n");
    w.write("home/code/repo/src/AGENTS.md", "Run tests.\n");
    assert_eq!(w.summary("home/code/repo/src"), [pair("agent/AGENTS.md", 0), pair("home/code/repo/CLAUDE.md", 1)]);

    // Containment, or a difference in whitespace, is not a duplicate.
    w.write("home/code/repo/src/AGENTS.md", "Run tests.\n\nShip it.\n");
    w.write("home/code/repo/AGENTS.md", "Use tabs.\r\n");
    assert_eq!(w.found("home/code/repo/src").len(), 4);
}

#[test]
fn the_prompt_labels_each_file_with_its_path() {
    let w = World::new();
    w.write("agent/AGENTS.md", "personal");
    w.write("home/code/repo/.dove/rules/style.md", "style");
    let cwd = w.path("home/code/repo");
    let inputs = crate::prompt::PromptInputs::discover(&cwd, None, &w.path("home"), &w.path("agent"));
    let project = crate::prompt::build_system_prompt(&inputs).remove(1);
    // The prompt writes paths with `/` on every platform.
    let personal =
        format!("<file path=\"{}\">\npersonal\n</file>", w.path("agent").join("AGENTS.md").display().to_string().replace('\\', "/"));
    let rule = "<file path=\".dove/rules/style.md\">\nstyle\n</file>".to_owned();
    let (at_personal, at_rule) = (project.find(&personal), project.find(&rule));
    assert!(at_personal.is_some() && at_rule.is_some(), "{project}");
    assert!(at_personal < at_rule, "personal first");
}

#[test]
fn imports_expand_in_place() {
    let w = World::new();
    w.write("home/code/repo/docs/style.md", "STYLE @more/deep.md");
    w.write("home/code/repo/docs/more/deep.md", "DEEP");
    w.write("home/shared.md", "SHARED");
    w.write("home/code/repo/my notes.md", "SPACED");
    let file = w.path("home/code/repo/AGENTS.md");
    let home = w.path("home");
    let expand = |text: &str| expand_imports(text, &file, &home);
    assert_eq!(expand("See @docs/style.md."), "See STYLE DEEP.");
    assert_eq!(expand("mail me@example.com or git@docs/style.md"), "mail me@example.com or git@docs/style.md");
    assert_eq!(expand("`@docs/style.md` stays"), "`@docs/style.md` stays");
    assert_eq!(expand("```\n@docs/style.md\n```\n@docs/style.md"), "```\n@docs/style.md\n```\nSTYLE DEEP");
    assert_eq!(expand("@missing.md here"), "@missing.md here");
    assert_eq!(expand("@~/shared.md"), "SHARED");
    assert_eq!(expand("me: @AGENTS.md"), "me: @AGENTS.md");
    assert_eq!(expand(r"@my\ notes.md!"), "SPACED!");
}

#[test]
fn imports_nest_four_levels_and_never_repeat() {
    let w = World::new();
    for level in 1..=6 {
        w.write(&format!("home/code/repo/f{level}.md"), &format!("L{level} @f{}.md", level + 1));
    }
    let file = w.path("home/code/repo/AGENTS.md");
    let expanded = expand_imports("@f1.md", &file, &w.path("home"));
    assert_eq!(expanded, "L1 L2 L3 L4 @f5.md");
    let twice = expand_imports("@f6.md and @f6.md", &file, &w.path("home"));
    assert_eq!(twice, "L6 @f7.md and @f6.md");
}

#[test]
fn comments_for_maintainers_are_left_out() {
    let w = World::new();
    w.write(
        "home/code/repo/AGENTS.md",
        "Keep.\n<!-- maintainers only -->\n<!--\nlong\n-->\n```\n<!-- code -->\n```\nInline <!-- stays -->\n",
    );
    let content = &w.found("home/code/repo")[0].content;
    assert_eq!(content, "Keep.\n```\n<!-- code -->\n```\nInline <!-- stays -->\n");
}

#[test]
fn large_files_are_cut_at_a_paragraph_with_a_note() {
    let w = World::new();
    let paragraph = "word ".repeat(200);
    let big: Vec<&str> = std::iter::repeat_n(paragraph.as_str(), 60).collect();
    w.write("home/code/repo/AGENTS.md", &format!("repo\n\n{}", big.join("\n\n")));
    let found = w.found("home/code/repo");
    let content = &found[0].content;
    assert!(content.len() <= FILE_LIMIT, "{}", content.len());
    assert!(content.ends_with(']') && content.contains("dove cut this file here"));
    let kept = content.rsplit_once("\n\n").unwrap().0;
    assert!(kept.ends_with("word"), "cut between paragraphs");

    // All files together stay under the total; the closest keep their room.
    for dir in ["home/code/repo/a", "home/code/repo/a/b", "home/code/repo/a/b/c"] {
        w.write(&format!("{dir}/AGENTS.md"), &format!("{dir}\n\n{}", big.join("\n\n")));
    }
    let found = w.found("home/code/repo/a/b/c");
    assert_eq!(found.len(), 4);
    // Notes of files left without room may go past the total.
    assert!(found.iter().map(|f| f.content.len()).sum::<usize>() <= TOTAL_LIMIT + 512);
    let farthest = &found[0].content;
    assert!(farthest.contains("dove cut") && farthest.len() < FILE_LIMIT / 4, "the farthest file gets what is left");
    assert!(found[3].content.len() > FILE_LIMIT / 2);
}

#[test]
fn an_unknown_home_skips_home_rules() {
    let w = World::new();
    w.write("home/code/repo/AGENTS.md", "repo");
    w.write("home/code/repo/x.md", "X");
    let cwd = w.path("home/code/repo");
    let found = discover_context_files(&cwd, Path::new(""), &w.path("agent"));
    assert_eq!(found.len(), 1);
    assert_eq!(expand_imports("@~/x.md @x.md", &cwd.join("AGENTS.md"), Path::new("")), "@~/x.md X");
}
