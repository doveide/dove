//! Property-based parser-equivalence, permission-monotonicity, and atomic-edit
//! rollback invariants (`#502`).

use std::{
    ops::Deref,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use dove_agent::{
    approval::{ApprovalMode, ApprovalPolicy, Decision},
    permissions::{
        request::{paths, reaches_outside},
        rules::{self, Effect, Rule, Target},
    },
    tools::{
        AskAnswer, AskQuestion, Tier, Tool, ToolTier, ToolUi,
        edit::{self, EditTool},
        write,
    },
};
use proptest::prelude::*;
use serde_json::json;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("dove-prop-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct NoUi;
impl ToolUi for NoUi {
    fn ask(&self, _questions: Vec<AskQuestion>) -> Option<Vec<AskAnswer>> {
        None
    }
}

fn assert_superset(permission_paths: &[String], tool_paths: &[String]) -> Result<(), TestCaseError> {
    for path in tool_paths {
        prop_assert!(
            permission_paths.iter().any(|seen| seen == path),
            "permissions::request::paths ({permission_paths:?}) missing tool path {path:?}"
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    /// Parser-equivalence invariant: across `write`, `edit` (`replace`, `move`,
    /// valid and malformed unified `diff`), `permissions::request::paths` is
    /// always a superset of `tools::write::paths` / `tools::edit::touched_paths`;
    /// purely in-project calls report `!reaches_outside`, while any escaping
    /// traversal (including `op: "move"` `to` targets, malformed diffs, and
    /// Windows `..\` paths) is caught.
    #[test]
    fn write_and_edit_paths_are_strict_superset_and_catch_escapes(
        top_name in "[a-z][a-z0-9_-]{0,10}\\.rs",
        nested_name in "[a-z][a-z0-9_-]{0,10}\\.rs",
        move_dest in "[a-z][a-z0-9_-]{0,10}\\.rs",
        escape_name in "[a-z][a-z0-9_-]{0,10}\\.txt",
        redundant_subdir in any::<bool>(),
    ) {
        let project = TempDir::new("superset");
        let in_project_sub = format!("sub/{nested_name}");
        let in_project_dest = format!("moved/{move_dest}");

        // 1. Positive in-project cases: superset holds and !reaches_outside.
        let in_proj_write = json!({
            "path": top_name,
            "content": "fn a() {}\n",
            "files": [
                { "path": in_project_sub, "content": "fn b() {}\n" }
            ]
        });
        let write_tool_paths: Vec<String> = write::paths(&in_proj_write).into_iter().map(str::to_owned).collect();
        assert_superset(&paths(&in_proj_write), &write_tool_paths)?;
        prop_assert!(!reaches_outside("write", &in_proj_write, project.path()));

        let in_proj_edit = json!({
            "files": [
                { "kind": "replace", "path": top_name, "edits": [{ "old": "a", "new": "b" }] },
                { "kind": "file", "path": in_project_sub, "op": "move", "to": in_project_dest },
                {
                    "kind": "diff",
                    "diff": format!("--- a/{top_name}\n+++ b/{top_name}\n@@ -1 +1 @@\n-old\n+new\n")
                }
            ]
        });
        assert_superset(&paths(&in_proj_edit), &edit::touched_paths(&in_proj_edit))?;
        prop_assert!(!reaches_outside("edit", &in_proj_edit, project.path()));

        // 2. Escaping POSIX traversal across write, edit move (`to`), valid diff, and malformed diff.
        let escape = if redundant_subdir {
            format!("sub/../../{escape_name}")
        } else {
            format!("../{escape_name}")
        };

        let escape_write = json!({
            "path": top_name,
            "content": "fn a() {}\n",
            "files": [
                { "path": nested_name, "content": "fn b() {}\n" },
                { "path": escape, "content": "pwn\n" }
            ]
        });
        let escape_write_paths: Vec<String> = write::paths(&escape_write).into_iter().map(str::to_owned).collect();
        assert_superset(&paths(&escape_write), &escape_write_paths)?;
        prop_assert!(reaches_outside("write", &escape_write, project.path()));

        let escape_move = json!({
            "kind": "file",
            "path": top_name,
            "op": "move",
            "to": escape
        });
        assert_superset(&paths(&escape_move), &edit::touched_paths(&escape_move))?;
        prop_assert!(reaches_outside("edit", &escape_move, project.path()));

        let valid_diff_args = json!({
            "kind": "diff",
            "diff": format!("--- a/{escape}\n+++ b/{escape}\n@@ -1 +1 @@\n-old\n+new\n")
        });
        assert_superset(&paths(&valid_diff_args), &edit::touched_paths(&valid_diff_args))?;
        prop_assert!(reaches_outside("edit", &valid_diff_args, project.path()));

        // Malformed unified diff (bad hunk body so strict udiff::parse fails) must still be caught.
        let malformed_diff_args = json!({
            "kind": "diff",
            "diff": format!("--- a/{escape}\n+++ b/{escape}\n@@ -1 +1 @@\nMALFORMED_LINE\n+new\n")
        });
        let malformed_seen = paths(&malformed_diff_args);
        assert_superset(&malformed_seen, &edit::touched_paths(&malformed_diff_args))?;
        prop_assert!(malformed_seen.iter().any(|p| p == &escape));
        prop_assert!(reaches_outside("edit", &malformed_diff_args, project.path()));

        // 3. Windows `..\` traversal paths: superset on all platforms, and reaches_outside on Windows.
        let win_escape = if redundant_subdir {
            format!("sub\\..\\..\\{escape_name}")
        } else {
            format!("..\\{escape_name}")
        };
        let win_write = json!({
            "files": [
                { "path": top_name, "content": "ok\n" },
                { "path": win_escape, "content": "pwn\n" }
            ]
        });
        let win_write_paths: Vec<String> = write::paths(&win_write).into_iter().map(str::to_owned).collect();
        assert_superset(&paths(&win_write), &win_write_paths)?;

        let win_move = json!({
            "kind": "file",
            "path": top_name,
            "op": "move",
            "to": win_escape
        });
        assert_superset(&paths(&win_move), &edit::touched_paths(&win_move))?;

        let win_diff = json!({
            "kind": "diff",
            "diff": format!("--- a/{win_escape}\n+++ b/{win_escape}\n@@ -1 +1 @@\n-old\n+new\n")
        });
        assert_superset(&paths(&win_diff), &edit::touched_paths(&win_diff))?;

        #[cfg(windows)]
        {
            prop_assert!(reaches_outside("write", &win_write, project.path()));
            prop_assert!(reaches_outside("edit", &win_move, project.path()));
            prop_assert!(reaches_outside("edit", &win_diff, project.path()));
        }
    }

    /// Algebraic monotonicity invariant: adding benign leading/trailing
    /// whitespace or harmless redirections never flips a denied bash command
    /// to Allow across diverse command patterns.
    #[test]
    fn benign_whitespace_and_redirections_never_flip_deny_to_allow(
        (cmd, arg_prefix) in prop_oneof![
            Just(("curl", "https://example.com/")),
            Just(("wget", "https://example.com/")),
            Just(("git fetch", "origin/")),
            Just(("npm install", "pkg-")),
            Just(("rm", "tmp-")),
            Just(("ssh", "host-")),
        ],
        lead_spaces in "[ \t]{0,4}",
        tail_spaces in "[ \t]{0,4}",
        redir in prop_oneof![
            Just(""),
            Just(" 2>&1"),
            Just(" >/dev/null"),
            Just(" 2>/dev/null"),
            Just(" >/dev/null 2>&1"),
        ],
        arg in "[a-z0-9_-]{1,12}",
    ) {
        let root = TempDir::new("mono");
        let project = root.join("proj");
        let agent = root.join("agent");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&agent).unwrap();

        rules::add(
            &rules::user_file(&agent),
            Rule {
                effect: Effect::Deny,
                target: Target::Command,
                patterns: vec![format!("{cmd} *")],
                from: None,
                added: 0,
                once: false,
                project: None,
            },
        )
        .unwrap();

        let mut policy = ApprovalPolicy::new(ApprovalMode::Write);
        policy.agent_dir = Some(agent);
        policy.project = Some(project.clone());

        let base = format!("{cmd} {arg_prefix}{arg}");
        let mutated = format!("{lead_spaces}{base}{redir}{tail_spaces}");

        let tier = ToolTier { tier: Tier::Exec, override_reason: None };
        let base_dec = policy.decide_call("bash", &json!({ "command": base }), &tier, Some(&project));
        let mut_dec = policy.decide_call("bash", &json!({ "command": mutated }), &tier, Some(&project));

        prop_assert!(matches!(base_dec, Decision::Deny(_)));
        prop_assert!(matches!(mut_dec, Decision::Deny(_)));
    }

    /// Parser-equivalence invariant for `browser` and `web`: every URL in
    /// top-level `url` or nested inside `steps` is evaluated by permission
    /// rules, across schemes, ports, paths, queries/fragments, and mixed
    /// local + external steps.
    #[test]
    fn browser_steps_urls_never_bypass_domain_deny(
        scheme in prop_oneof![Just("http"), Just("https")],
        sub in "[a-z]{1,8}",
        port in prop_oneof![Just(""), Just(":8080"), Just(":8443")],
        path in "[a-z0-9/_-]{1,12}",
        suffix in prop_oneof![Just(""), Just("?q=1"), Just("#top"), Just("?a=b#c")],
        step_op in prop_oneof![Just("open"), Just("goto"), Just("navigate")],
        local_first in any::<bool>(),
    ) {
        let root = TempDir::new("browser");
        let project = root.join("proj");
        let agent = root.join("agent");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&agent).unwrap();

        rules::add(
            &rules::user_file(&agent),
            Rule {
                effect: Effect::Deny,
                target: Target::Site,
                patterns: vec![format!("{sub}.example.test")],
                from: None,
                added: 0,
                once: false,
                project: None,
            },
        )
        .unwrap();

        let mut policy = ApprovalPolicy::new(ApprovalMode::Write);
        policy.agent_dir = Some(agent);
        policy.project = Some(project.clone());

        let url = format!("{scheme}://{sub}.example.test{port}/{path}{suffix}");
        let local_step = json!({ "op": "open", "url": "http://localhost:3000/ok" });
        let denied_step = json!({ "op": step_op, "url": url });
        let steps = if local_first { vec![local_step, denied_step] } else { vec![denied_step, local_step] };

        let tier = ToolTier { tier: Tier::Read, override_reason: None };
        let top_dec = policy.decide_call("browser", &json!({ "url": url }), &tier, Some(&project));
        let steps_dec = policy.decide_call("browser", &json!({ "steps": steps }), &tier, Some(&project));
        let web_dec = policy.decide_call("web", &json!({ "url": url }), &tier, Some(&project));

        prop_assert!(matches!(top_dec, Decision::Deny(_)));
        prop_assert!(matches!(steps_dec, Decision::Deny(_)));
        prop_assert!(matches!(web_dec, Decision::Deny(_)));
    }

    /// Atomic multi-file edit rollback invariant: if a multi-file `edit` call
    /// stages file A validly and fails on file B (non-matching search text),
    /// the call fails in staging (`no_match`, never `edit_args`) and file A
    /// remains byte-identical on disk.
    #[test]
    fn failed_multifile_edit_leaves_original_files_byte_identical(
        a_body in "[a-zA-Z0-9_ ]{5,40}\n",
        b_body in "[a-zA-Z0-9_ ]{5,40}\n",
    ) {
        let dir = TempDir::new("atomic-edit");
        let a_path = dir.join("a.txt");
        let b_path = dir.join("b.txt");
        let a_initial = format!("header\n{a_body}footer\n");
        let b_initial = format!("header\n{b_body}footer\n");
        std::fs::write(&a_path, &a_initial).unwrap();
        std::fs::write(&b_path, &b_initial).unwrap();

        let snapshots = dove_agent::EditStore::default();
        let abort = dove_llm::AbortSignal::default();
        let ui = NoUi;
        let checks = dove_agent::tools::bash::CheckRuns::default();
        let progress = |_: &str| {};
        let card = |_: dove_agent_model::ToolCard| {};
        let cx = dove_agent::ToolCx {
            cwd: dir.path(),
            call_id: "prop-edit",
            item_id: "prop-edit-item",
            agent: None,
            abort: &abort,
            progress: &progress,
            card: &card,
            snapshots: &snapshots,
            ui: &ui,
            spawner: None,
            artifacts_dir: dir.path(),
            agent_dir: dir.path(),
            env: &[],
            scratch: None,
            after: None,
            checks: &checks,
            commit_check: None,
            owns: &[],
            owns_narrow: &[],
        };
        let tool = EditTool::default();
        let out = tool.run(
            json!({
                "files": [
                    { "path": "a.txt", "old": "header", "new": "CHANGED" },
                    { "path": "b.txt", "old": "@@SENTINEL_NEVER_IN_B_BODY@@", "new": "NEVER" }
                ]
            }),
            &cx,
        );
        prop_assert!(out.is_error);
        prop_assert_ne!(out.details.error_kind, Some("edit_args"));
        prop_assert_eq!(out.details.error_kind, Some("no_match"));
        prop_assert_eq!(std::fs::read_to_string(&a_path).unwrap(), a_initial);
        prop_assert_eq!(std::fs::read_to_string(&b_path).unwrap(), b_initial);
    }
}
