//! Sibling-project boundary detection: flags reads and shell commands that
//! wander into a sibling folder outside the task's project (`cwd`) when the
//! user never mentioned that folder, posting a chat notice and reminding the
//! agent to stay inside its project.

use std::{
    collections::{BTreeMap, HashSet},
    path::{Component, Path, PathBuf},
};

use dove_llm::{Content, Json, ToolResultMessage};

use crate::tools::{scratch::Scratch, util};

#[derive(Default)]
pub(crate) struct Boundary {
    /// Sibling folder names (lowercased) already flagged in this turn.
    noted: HashSet<String>,
}

impl Boundary {
    pub(crate) fn new_turn(&mut self) {
        self.noted.clear();
    }

    /// Inspect a step's calls for reads or shell commands targeting an
    /// unmentioned sibling folder outside `cwd` (and `roots`/`scratch`).
    /// Appends a `<system-reminder>` to the last tool result when new sibling
    /// folders are touched, and returns user-facing chat notices to emit.
    pub(crate) fn observe(
        &mut self,
        cwd: &Path,
        roots: &[PathBuf],
        scratch: &Scratch,
        user_prompts: &[String],
        calls: &[(String, String, Json)],
        results: &mut [ToolResultMessage],
    ) -> Vec<String> {
        let mut hits: BTreeMap<String, (usize, bool)> = BTreeMap::new();
        for (_, name, args) in calls {
            match name.as_str() {
                "read" | "search" | "files" => {
                    for path in read_paths(args) {
                        let resolved = util::resolve_path_in(cwd, path, Some(scratch));
                        if let Some(sibling) = sibling_folder(&resolved, cwd, roots, scratch) {
                            let entry = hits.entry(sibling).or_default();
                            entry.0 += 1;
                        }
                    }
                }
                "bash" => {
                    let command = args.get("command").and_then(Json::as_str).unwrap_or_default();
                    for target in shell_dir_targets(command) {
                        let resolved = util::resolve_path_in(cwd, &target, Some(scratch));
                        if let Some(sibling) = sibling_folder(&resolved, cwd, roots, scratch) {
                            let entry = hits.entry(sibling).or_default();
                            entry.1 = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if hits.is_empty() {
            return Vec::new();
        }
        let project = cwd.file_name().and_then(|name| name.to_str()).unwrap_or("this project");
        let mut notices = Vec::new();
        let mut fresh_names = Vec::new();
        for (sibling, (reads, used_bash)) in hits {
            let key = sibling.to_ascii_lowercase();
            if self.noted.contains(&key) || mentioned_by_user(user_prompts, &sibling) {
                continue;
            }
            self.noted.insert(key);
            let notice = if reads > 1 {
                format!("Read {reads} files in `{sibling}`, outside this project (`{project}`).")
            } else if reads == 1 && !used_bash {
                format!("Read a file in `{sibling}`, outside this project (`{project}`).")
            } else {
                format!("Looked in sibling folder `{sibling}`, outside this project (`{project}`).")
            };
            notices.push(notice);
            fresh_names.push(format!("`{sibling}`"));
        }
        if !fresh_names.is_empty()
            && let Some(last) = results.last_mut()
        {
            let listed = fresh_names.join(", ");
            let text = format!(
                "\n\n<system-reminder reason=\"project-boundary\">You accessed sibling folder {listed} outside this project (`{project}`), \
                 which the user did not mention. Stay inside `{project}` and work only on this project's task unless the user asks about \
                 another folder.</system-reminder>"
            );
            last.content.push(Content::Text { text, text_signature: None });
        }
        notices
    }
}

fn read_paths(args: &Json) -> Vec<&str> {
    let mut out = Vec::new();
    if let Some(path) = args.get("path").and_then(Json::as_str)
        && !path.is_empty()
    {
        out.push(path);
    }
    if let Some(paths) = args.get("paths").and_then(Json::as_array) {
        for value in paths {
            if let Some(path) = value.as_str()
                && !path.is_empty()
            {
                out.push(path);
            }
        }
    }
    out
}

/// Extract directory arguments from `cd <dir>`, `pushd <dir>`, and `git -C <dir>`
/// segments inside a shell command.
fn shell_dir_targets(command: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for segment in command.split(['\n', ';', '|']).flat_map(|part| part.split("&&")) {
        let tokens = split_words(segment);
        let mut i = 0;
        while i < tokens.len() {
            match tokens[i].as_str() {
                "cd" | "pushd" => {
                    let mut next = i + 1;
                    while next < tokens.len() && tokens[next].starts_with('-') && tokens[next] != "-" {
                        next += 1;
                    }
                    if let Some(dir) = tokens.get(next)
                        && !dir.is_empty()
                        && dir != "-"
                        && !dir.starts_with('$')
                    {
                        targets.push(dir.clone());
                    }
                    i = next + 1;
                }
                "git" => {
                    if tokens.get(i + 1).map(String::as_str) == Some("-C")
                        && let Some(dir) = tokens.get(i + 2)
                        && !dir.is_empty()
                        && !dir.starts_with('$')
                    {
                        targets.push(dir.clone());
                        i += 3;
                        continue;
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
    }
    targets
}

fn split_words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in segment.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn mentioned_by_user(user_prompts: &[String], sibling: &str) -> bool {
    let needle = sibling.to_ascii_lowercase();
    user_prompts.iter().any(|prompt| prompt.to_ascii_lowercase().contains(&needle))
}

/// If `resolved` lies inside a sibling directory of `cwd` (same parent folder,
/// different top-level directory name) and is outside `cwd`, `roots`, and
/// `scratch`, returns that sibling directory's name.
fn sibling_folder(resolved: &Path, cwd: &Path, roots: &[PathBuf], scratch: &Scratch) -> Option<String> {
    if scratch.holds(resolved) {
        return None;
    }
    let resolved = lexical(resolved);
    let cwd = lexical(cwd);
    if is_within(&resolved, &cwd) || roots.iter().any(|root| is_within(&resolved, &lexical(root))) {
        return None;
    }
    let parent = cwd.parent()?;
    if !is_within(&resolved, parent) {
        return None;
    }
    let rel = strip_prefix_folded(&resolved, parent)?;
    let first = rel.components().find_map(|component| match component {
        Component::Normal(part) => part.to_str(),
        _ => None,
    })?;
    if first.is_empty() || first.starts_with('.') {
        return None;
    }
    let own = cwd.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    if dove_os::paths::fold_ascii_case(first.to_owned()) == dove_os::paths::fold_ascii_case(own.to_owned()) {
        return None;
    }
    Some(first.to_owned())
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn key(path: &Path) -> String {
    let text = util::slash(path).trim_end_matches('/').to_owned();
    dove_os::paths::fold_ascii_case(text)
}

fn is_within(path: &Path, root: &Path) -> bool {
    let (path, root) = (key(path), key(root));
    if root.is_empty() {
        return false;
    }
    path.strip_prefix(&root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn strip_prefix_folded(path: &Path, root: &Path) -> Option<PathBuf> {
    let path_str = util::slash(path);
    let root_str = util::slash(root);
    let root_trimmed = root_str.trim_end_matches('/');
    let folded_path = dove_os::paths::fold_ascii_case(path_str.clone());
    let folded_root = dove_os::paths::fold_ascii_case(root_trimmed.to_owned());
    let rest = folded_path.strip_prefix(&folded_root)?;
    if !rest.starts_with('/') {
        return None;
    }
    let start = root_trimmed.len() + 1;
    Some(PathBuf::from(&path_str[start..]))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use dove_llm::{Content, ToolResultMessage};
    use serde_json::json;

    use super::*;

    fn empty_result(id: &str, name: &str) -> ToolResultMessage {
        ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: vec![Content::Text { text: "ok".into(), text_signature: None }],
            is_error: false,
            timestamp: 0,
        }
    }

    fn test_paths() -> (PathBuf, Scratch) {
        let base = std::env::temp_dir().join("dove-boundary-test");
        let cwd = base.join("feat-c");
        let scratch = Scratch::new(&base, "boundary-test");
        (cwd, scratch)
    }

    #[test]
    fn sibling_read_and_cd_are_flagged_and_reminded_once() {
        let (cwd, scratch) = test_paths();
        let prompts = vec!["Create a C project built with CMake".to_owned()];
        let calls = vec![
            ("c1".into(), "bash".into(), json!({ "command": "cd ../feat-rust && git diff README.md" })),
            ("c2".into(), "read".into(), json!({ "path": "../feat-rust/src/main.rs" })),
            ("c3".into(), "read".into(), json!({ "path": "../feat-rust/Cargo.toml" })),
        ];
        let mut results = vec![empty_result("c1", "bash"), empty_result("c2", "read"), empty_result("c3", "read")];
        let mut boundary = Boundary::default();
        let notices = boundary.observe(&cwd, &[], &scratch, &prompts, &calls, &mut results);
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("feat-rust"), "{}", notices[0]);
        assert!(notices[0].contains("outside this project"), "{}", notices[0]);
        let added = results.last().unwrap().content.iter().any(|block| match block {
            Content::Text { text, .. } => text.contains("reason=\"project-boundary\"") && text.contains("feat-rust"),
            _ => false,
        });
        assert!(added, "expected project-boundary reminder on last result");
        // Second step in same turn does not spam the same sibling again.
        let mut more = vec![empty_result("c4", "read")];
        let again = boundary.observe(
            &cwd,
            &[],
            &scratch,
            &prompts,
            &[("c4".into(), "read".into(), json!({ "path": "../feat-rust/lib.rs" }))],
            &mut more,
        );
        assert!(again.is_empty());
    }

    #[test]
    fn mentioned_sibling_and_in_project_reads_are_not_flagged() {
        let (cwd, scratch) = test_paths();
        let prompts = vec!["Compare this CMake layout against feat-rust".to_owned()];
        let calls = vec![
            ("c1".into(), "read".into(), json!({ "path": "../feat-rust/README.md" })),
            ("c2".into(), "read".into(), json!({ "path": "src/main.c" })),
            ("c3".into(), "bash".into(), json!({ "command": "cd build && ctest" })),
        ];
        let mut results = vec![empty_result("c1", "read"), empty_result("c2", "read"), empty_result("c3", "bash")];
        let mut boundary = Boundary::default();
        let notices = boundary.observe(&cwd, &[], &scratch, &prompts, &calls, &mut results);
        assert!(notices.is_empty(), "unexpected notices: {notices:?}");
    }

    #[test]
    fn git_minus_c_to_unmentioned_sibling_is_flagged() {
        let (cwd, scratch) = test_paths();
        let prompts = vec!["Build the C project".to_owned()];
        let calls = vec![("c1".into(), "bash".into(), json!({ "command": "git -C ../other-repo status" }))];
        let mut results = vec![empty_result("c1", "bash")];
        let mut boundary = Boundary::default();
        let notices = boundary.observe(&cwd, &[], &scratch, &prompts, &calls, &mut results);
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("other-repo"), "{}", notices[0]);
    }
}
