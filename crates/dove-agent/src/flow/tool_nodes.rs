//! Tool nodes (flow-design.md §3.6): Run command, Run tests, Build, Commit
//! and MCP tool call the engine's own tools (`bash`, `build`, the MCP hub)
//! with a [`ToolCx`] the run builds, approved by the session's policy, each
//! shown as a tool item in the chat. Owned by the interpreter slice.

use std::{
    collections::HashSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command as Process,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use dove_agent_model::{Event, NodeState, ToolCall, ToolCard, ToolKind, ToolStatus};
use dove_flow::{CommitMessage, NodeKind};
use dove_llm::{AbortSignal, Json};
use serde_json::{Map, json};

use super::{
    FlowRun, NodePath, Payload, control, report,
    run::{first_line, tail},
};
use crate::{
    approval::{ALLOW_ALWAYS, ALLOW_ONCE, Decision, approval_request},
    mcp::mcp_tool_name,
    tools::{AskAnswer, AskQuestion, EditStore, Tier, Tool, ToolCx, ToolOutput, ToolTier, ToolUi},
};

/// What a tool node keeps of its output for the next node (the tail).
const OUTPUT_CHARS: usize = 16_000;

/// Tool nodes run headless: nobody answers `ask`.
struct NoUi;

impl ToolUi for NoUi {
    fn ask(&self, _questions: Vec<AskQuestion>) -> Option<Vec<AskAnswer>> {
        None
    }
}

/// Run the tool node `path` of `kind` on `token` in `cwd`; the outputs that
/// fire: `yes`/`no` (Run tests, Build) or `then`/`failed`, and `output`.
pub(super) fn run(
    run: &FlowRun,
    path: &NodePath,
    kind: &NodeKind,
    token: &Payload,
    cwd: &Path,
    abort: &AbortSignal,
) -> Vec<(String, Payload)> {
    let input = run.latest(path, "input").unwrap_or_else(|| token.clone());
    let title = run.title(path);
    run.set_node(path, NodeState::Running, None);
    let (ok, mut text, data) = match kind {
        NodeKind::RunCommand { command, timeout_secs, .. } => {
            match report::render_command(command, &report::Vars::of_input(run, &input), crate::tools::bash::shell().kind) {
                Ok(command) => {
                    if run.is_in_main_repo(cwd) {
                        run.mark_untracked_mutation();
                    }
                    let mut args = json!({ "command": command });
                    if let Some(timeout) = timeout_secs {
                        args["timeout"] = json!(timeout);
                    }
                    call(run, &title, "bash", args, cwd, abort)
                }
                Err(error) => (false, error, None),
            }
        }
        NodeKind::RunTests { filter, command, .. } => {
            let mut args = json!({ "op": "test" });
            if let Some(filter) = filter.as_deref().filter(|filter| !filter.trim().is_empty()) {
                args["filter"] = json!(filter);
            }
            if let Some(command) = command.as_deref().filter(|command| !command.trim().is_empty()) {
                args["command"] = json!(command);
            }
            call(run, &title, "build", args, cwd, abort)
        }
        NodeKind::Build { check_only, .. } => {
            call(run, &title, "build", json!({ "op": if *check_only { "check" } else { "build" } }), cwd, abort)
        }
        NodeKind::Commit { message, push } => commit(run, &title, message, *push, &input, cwd, abort),
        NodeKind::McpTool { server, tool, args, .. } => {
            if run.is_in_main_repo(cwd) {
                run.mark_untracked_mutation();
            }
            mcp(run, &title, server, tool, args, &input, cwd, abort)
        }
        NodeKind::OpenPullRequest { title: pr_title, draft } => {
            let changes = run.latest(path, "changes").unwrap_or_else(|| input.clone());
            open_pull_request(run, &title, pr_title, *draft, &changes, cwd, abort)
        }
        _ => (false, format!("{title} isn't a tool node"), None),
    };
    if !ok
        && matches!(kind, NodeKind::RunTests { .. } | NodeKind::Build { .. })
        && let Some(pddmin_diag) = run.localize_test_failure(path, cwd, kind, abort)
    {
        text = format!("{pddmin_diag}\n\n{text}");
    }
    let detail = outcome_line(&text, ok);
    if ok {
        run.set_node(path, NodeState::Done, Some(detail.clone()));
    } else {
        run.set_node(path, NodeState::Failed(detail.as_str().into()), None);
    }
    let output = Payload {
        from: Some(path.clone()),
        text: tail(&text, OUTPUT_CHARS).to_owned(),
        data,
        files: Vec::new(),
        ok: Some(ok),
        ..Payload::default()
    };
    let checks = matches!(kind, NodeKind::RunTests { .. } | NodeKind::Build { .. });
    let passed = || Payload { text: if ok { "yes" } else { "no" }.to_owned(), data: Some(Json::Bool(ok)), ..output.clone() };
    if checks && !run.hops(path, "then").is_empty() {
        // Wired the design's way: `then` goes on either way and `passed`
        // carries yes or no.
        let port = if ok { "yes" } else { "no" };
        return vec![
            ("output".to_owned(), output.clone()),
            ("passed".to_owned(), passed()),
            (port.to_owned(), output.clone()),
            ("then".to_owned(), output),
        ];
    }
    let (pass, fail) = if checks { ("yes", "no") } else { ("then", "failed") };
    let port = if ok { pass } else { fail };
    if !ok && !run.hops(path, fail).iter().any(|hop| hop.kind == dove_flow::WireKind::RunsNext) {
        run.fail(format!("{title}: {detail}"));
    }
    let mut fires = vec![("output".to_owned(), output.clone())];
    if checks {
        fires.push(("passed".to_owned(), passed()));
    }
    if matches!(kind, NodeKind::OpenPullRequest { .. }) {
        fires.push(("url".to_owned(), output.clone()));
    }
    fires.push((port.to_owned(), output));
    fires
}

/// What a node's output says in a few words: "2 of 14 failed", "14 tests
/// pass" (from the last line that counts passed and failed tests: cargo's
/// "test result", pytest's and jest's summaries), else its first line.
fn outcome_line(text: &str, ok: bool) -> String {
    let count = |line: &str, word: &str| -> Option<u32> {
        let words: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == ',' || c == ';').filter(|word| !word.is_empty()).collect();
        words.windows(2).find_map(|pair| if pair[1].trim_end_matches(['.', ':']) == word { pair[0].parse().ok() } else { None })
    };
    let counted = text.lines().rev().find_map(|line| {
        let line = line.to_lowercase();
        let (passed, failed) = (count(&line, "passed"), count(&line, "failed"));
        (passed.is_some() || failed.is_some()).then(|| (passed.unwrap_or(0), failed.unwrap_or(0)))
    });
    match counted {
        Some((passed, failed)) if failed > 0 => format!("{failed} of {} failed", passed + failed),
        Some((1, _)) => "1 test passes".to_owned(),
        Some((passed, _)) if passed > 0 => format!("{passed} tests pass"),
        _ => first_line(text, if ok { "done" } else { "failed" }),
    }
}

/// What the pull-request node runs, as it is approved: judged as this
/// command line, so its push asks like any other.
const PR_COMMAND: &str = "git add -- <files> && git switch -c <branch> && git commit && git push -u origin <branch> && gh pr create";

/// Max path arguments passed on one git command line (keeps well below OS ARG_MAX).
const GIT_PATH_CHUNK: usize = 200;

fn run_process(program: &Path, cwd: &Path, args: &[&str]) -> Result<String, String> {
    run_process_env(program, cwd, &[], args)
}

fn run_process_env(program: &Path, cwd: &Path, env: &[(&str, &OsStr)], args: &[&str]) -> Result<String, String> {
    let mut cmd = Process::new(program);
    dove_os::spawn::quiet(&mut cmd);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let output = cmd.args(args).current_dir(cwd).output().map_err(|error| format!("can't run {}: {error}", program.display()))?;
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if output.status.success() { Ok(text) } else { Err(text.trim().to_owned()) }
}

/// Filter `changed` paths down to those git can stage without failing on
/// untracked paths that were deleted before staging.
fn stageable_paths(git: &Path, top: &Path, base_ref: Option<&str>, changed: Vec<String>) -> Result<Vec<String>, String> {
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    let tracked_raw = match base_ref {
        Some(rev) => run_process(git, top, &["ls-tree", "-r", "--name-only", "-z", rev]).unwrap_or_default(),
        None => run_process(git, top, &["ls-files", "-z"])?,
    };
    let tracked: HashSet<&str> = tracked_raw.split('\0').filter(|p| !p.is_empty()).collect();
    // Skip files that were untracked at baseline and deleted during the run:
    // git doesn't track them and passing a non-existent untracked path to
    // `git add` fails with `did not match any files`.
    Ok(changed.into_iter().filter(|rel| top.join(rel).symlink_metadata().is_ok() || tracked.contains(rel.as_str())).collect())
}

/// Stage ONLY the paths created, modified, or deleted by `run` since its baseline
/// snapshot (never running blind `git add -A` that would sweep unrelated
/// pre-existing untracked or dirty files). Returns `(repo_root, staged_paths)`.
fn stage_flow_changes(run: &FlowRun, git: &Path, cwd: &Path) -> Result<(PathBuf, Vec<String>), String> {
    let top = PathBuf::from(run_process(git, cwd, &["rev-parse", "--show-toplevel"])?.trim());
    let changed = run.flow_changed_paths(&top)?;
    let stage_paths = stageable_paths(git, &top, None, changed)?;
    for chunk in stage_paths.chunks(GIT_PATH_CHUNK) {
        let mut args: Vec<&str> = Vec::with_capacity(chunk.len() + 4);
        args.extend(["--literal-pathspecs", "add", "-A", "--"]);
        args.extend(chunk.iter().map(String::as_str));
        run_process(git, &top, &args)?;
    }
    Ok((top, stage_paths))
}

/// Preview the staged diff stat for `stage_paths` against `base_ref` (or `HEAD`)
/// using a scratch `GIT_INDEX_FILE` so `.git/index` stays untouched before
/// `git switch -c`.
fn preview_staged_stat(git: &Path, top: &Path, base_ref: Option<&str>, stage_paths: &[String]) -> Result<String, String> {
    if stage_paths.is_empty() {
        return Ok(String::new());
    }
    let scratch = std::env::temp_dir().join(format!("dove-pr-stat-{}.index", uuid::Uuid::now_v7()));
    let env = [("GIT_INDEX_FILE", scratch.as_os_str())];
    let run_in_scratch = |args: &[&str]| run_process_env(git, top, &env, args);
    let result = (|| -> Result<String, String> {
        let base_tree = match base_ref {
            Some(rev) => Some(rev.to_owned()),
            None => head_commit(git, top),
        };
        if let Some(ref tree) = base_tree {
            run_in_scratch(&["read-tree", tree])?;
        }
        for chunk in stage_paths.chunks(GIT_PATH_CHUNK) {
            let mut args: Vec<&str> = Vec::with_capacity(chunk.len() + 4);
            args.extend(["--literal-pathspecs", "add", "-A", "--"]);
            args.extend(chunk.iter().map(String::as_str));
            run_in_scratch(&args)?;
        }
        if stage_paths.len() <= GIT_PATH_CHUNK {
            let mut args: Vec<&str> = Vec::with_capacity(stage_paths.len() + 6);
            args.extend(["--literal-pathspecs", "diff", "--staged", "--stat"]);
            if let Some(ref tree) = base_tree {
                args.push(tree.as_str());
            }
            args.push("--");
            args.extend(stage_paths.iter().map(String::as_str));
            run_in_scratch(&args)
        } else if let Some(ref tree) = base_tree {
            run_in_scratch(&["diff", "--staged", "--stat", tree.as_str()])
        } else {
            run_in_scratch(&["diff", "--staged", "--stat"])
        }
    })();
    let _ = std::fs::remove_file(&scratch);
    result
}

fn repo_git_lock_for(run: &FlowRun, git: &Path, top: &Path) -> Arc<Mutex<()>> {
    if let Some(origin) = run.git_origin() {
        return super::run::repo_git_lock(&origin.common_dir);
    }
    let common = run_process(git, top, &["rev-parse", "--git-common-dir"])
        .ok()
        .map(|raw| {
            let p = Path::new(raw.trim());
            if p.is_absolute() { p.to_path_buf() } else { top.join(p) }
        })
        .unwrap_or_else(|| top.to_path_buf());
    super::run::repo_git_lock(&common)
}

fn current_branch(git: &Path, top: &Path) -> Result<String, String> {
    if let Ok(branch) = run_process(git, top, &["symbolic-ref", "--short", "HEAD"]) {
        let branch = branch.trim();
        if !branch.is_empty() {
            return Ok(branch.to_owned());
        }
    }
    Ok(run_process(git, top, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_owned())
}

fn head_commit(git: &Path, top: &Path) -> Option<String> {
    run_process(git, top, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok().map(|sha| sha.trim().to_owned()).filter(|sha| !sha.is_empty())
}

fn resolve_default_ref(git: &Path, top: &Path, default: &str) -> Option<String> {
    let local = format!("refs/heads/{default}");
    if run_process(git, top, &["show-ref", "--verify", "--quiet", &local]).is_ok() {
        return Some(local);
    }
    let remote = format!("refs/remotes/origin/{default}");
    if run_process(git, top, &["show-ref", "--verify", "--quiet", &remote]).is_ok() {
        return Some(remote);
    }
    None
}

enum BranchBase {
    /// Branch directly from current `HEAD`.
    CurrentHead,
    /// Must branch from this revision (e.g. `HEAD` moved onto another branch
    /// while this run was executing); never silently stack onto that branch.
    Required(String),
    /// Prefer branching from this revision (e.g. default branch when starting on
    /// an earlier `flow/*` branch), falling back to `HEAD` if local edits conflict.
    Preferred(String),
}

impl BranchBase {
    fn rev(&self) -> Option<&str> {
        match self {
            Self::CurrentHead => None,
            Self::Required(rev) | Self::Preferred(rev) => Some(rev.as_str()),
        }
    }
}

#[allow(clippy::too_many_arguments)] // combines current git state with FlowRun origin metadata to pick the branch start point
fn resolve_branch_base(
    git: &Path,
    top: &Path,
    common_dir: Option<&Path>,
    current: &str,
    current_head: Option<&str>,
    default: Option<&str>,
    start_branch: Option<&str>,
    start_head: Option<&str>,
) -> BranchBase {
    let differs_from_head = |rev: &str| -> bool {
        let Some(target_sha) = run_process(git, top, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
            .ok()
            .map(|sha| sha.trim().to_owned())
            .filter(|sha| !sha.is_empty())
        else {
            return false;
        };
        current_head.is_none_or(|head| head != target_sha)
    };

    if let Some(start) = start_branch
        && start != current
    {
        if let Some(sha) = start_head
            && differs_from_head(sha)
        {
            return BranchBase::Required(sha.to_owned());
        }
        if let Some(def_ref) = default.and_then(|def| resolve_default_ref(git, top, def))
            && differs_from_head(&def_ref)
        {
            return BranchBase::Required(def_ref);
        }
    }

    if current.starts_with("flow/") {
        if let Some(def_ref) = default.and_then(|def| resolve_default_ref(git, top, def))
            && differs_from_head(&def_ref)
        {
            return BranchBase::Preferred(def_ref);
        }
        if let Some(common) = common_dir
            && let Some(base_sha) = super::run::flow_branch_base(common, current)
            && differs_from_head(&base_sha)
        {
            return BranchBase::Preferred(base_sha);
        }
    }

    BranchBase::CurrentHead
}

fn switch_to_new_branch(git: &Path, top: &Path, branch: &str, base: &BranchBase) -> Result<(), String> {
    match base {
        BranchBase::CurrentHead => {
            run_process(git, top, &["switch", "-c", branch])?;
            Ok(())
        }
        BranchBase::Required(rev) => {
            run_process(git, top, &["switch", "--no-track", "-c", branch, rev])?;
            Ok(())
        }
        BranchBase::Preferred(rev) => {
            if run_process(git, top, &["switch", "--no-track", "-c", branch, rev]).is_ok() {
                return Ok(());
            }
            run_process(git, top, &["switch", "-c", branch])?;
            Ok(())
        }
    }
}

enum GhRunner {
    Program(PathBuf),
    #[cfg(test)]
    Hook(crate::runtime::GhHook),
}

impl GhRunner {
    fn resolve(run: &FlowRun) -> Option<Self> {
        #[cfg(test)]
        if let Some(hook) = run.cx.shared.hooks.gh.clone() {
            return Some(Self::Hook(hook));
        }
        #[cfg(not(test))]
        let _ = run;
        dove_os::paths::find_program("gh").map(Self::Program)
    }

    fn run(&self, cwd: &Path, args: &[&str]) -> Result<String, String> {
        match self {
            Self::Program(program) => run_process(program, cwd, args),
            #[cfg(test)]
            Self::Hook(hook) => hook(cwd, args),
        }
    }
}

fn diff_staged_stat(git: &Path, top: &Path, stage_paths: &[String]) -> Result<String, String> {
    if stage_paths.is_empty() {
        return Ok(String::new());
    }
    if stage_paths.len() <= GIT_PATH_CHUNK {
        let mut args: Vec<&str> = Vec::with_capacity(stage_paths.len() + 5);
        args.extend(["--literal-pathspecs", "diff", "--staged", "--stat", "--"]);
        args.extend(stage_paths.iter().map(String::as_str));
        run_process(git, top, &args)
    } else {
        run_process(git, top, &["diff", "--staged", "--stat"])
    }
}

fn commit_staged_paths(git: &Path, top: &Path, message: &str, stage_paths: &[String]) -> Result<String, String> {
    if !stage_paths.is_empty() && stage_paths.len() <= GIT_PATH_CHUNK {
        let mut args: Vec<&str> = Vec::with_capacity(stage_paths.len() + 5);
        args.extend(["--literal-pathspecs", "commit", "-m", message, "--"]);
        args.extend(stage_paths.iter().map(String::as_str));
        run_process(git, top, &args)
    } else {
        run_process(git, top, &["commit", "-m", message])
    }
}

/// Open a pull request for what the run changed: a new unique branch unless on
/// one known not to be the default or another flow's `flow/*` branch, a commit
/// of the flow's changes (message written by the light model), push, then
/// `gh pr create`. The PR's URL is the output.
fn open_pull_request(
    run: &FlowRun,
    title: &str,
    pr_title: &str,
    draft: bool,
    changes: &Payload,
    cwd: &Path,
    abort: &AbortSignal,
) -> (bool, String, Option<Json>) {
    let item = Item::new(run, title, ToolKind::Execute);
    // Both found before anything changes: a dove started from the Finder
    // or a desktop menu may not have them on its `PATH`.
    let (Some(git), Some(gh)) = (dove_os::paths::find_program("git"), GhRunner::resolve(run)) else {
        let error = "Opening a pull request needs `git` and GitHub's `gh`; dove can't find them.".to_owned();
        item.finish(run, false, &error, None);
        return (false, error, None);
    };
    let tier = ToolTier { tier: Tier::Exec, override_reason: None };
    if let Err(error) =
        approve(run, "bash", &json!({ "command": PR_COMMAND }), &tier, title, Some(PR_COMMAND.to_owned()), &item.call.id, abort)
    {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let result = (|| -> Result<String, String> {
        let (top, branch, subject) = {
            let top = PathBuf::from(run_process(&git, cwd, &["rev-parse", "--show-toplevel"])?.trim());
            let repo_lock = repo_git_lock_for(run, &git, &top);
            let _git_guard = repo_lock.lock().unwrap_or_else(PoisonError::into_inner);

            let current = current_branch(&git, &top)?;
            let current_head = head_commit(&git, &top);
            let default = run_process(&git, &top, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
                .ok()
                .map(|head| head.trim().trim_start_matches("origin/").to_owned());
            let origin = run.git_origin().cloned();
            let start_branch = origin.as_ref().and_then(|o| o.start_branch.as_deref());
            let start_head = origin.as_ref().and_then(|o| o.start_head.as_deref());
            let own_branch = run.pr_branch();
            let make_branch = needs_own_branch(&current, default.as_deref(), start_branch, own_branch.as_deref());
            let branch_base = if make_branch {
                resolve_branch_base(
                    &git,
                    &top,
                    origin.as_ref().map(|o| o.common_dir.as_path()),
                    &current,
                    current_head.as_deref(),
                    default.as_deref(),
                    start_branch,
                    start_head,
                )
            } else {
                BranchBase::CurrentHead
            };

            let mut precomputed_message: Option<Option<String>> = None;
            let subject = if pr_title.trim().is_empty() {
                let changed = run.flow_changed_paths(&top)?;
                let preview_paths = stageable_paths(&git, &top, branch_base.rev(), changed)?;
                let preview_stat = preview_staged_stat(&git, &top, branch_base.rev(), &preview_paths)?;
                let msg = if preview_stat.trim().is_empty() {
                    None
                } else {
                    let written = written_message(run, &preview_stat, changes, abort);
                    Some(if written.trim().is_empty() { format!("{}: changes", run.compiled.flow.name) } else { written })
                };
                let subj = match &msg {
                    Some(message) => first_line(message, "Changes"),
                    None => run.compiled.flow.name.clone(),
                };
                precomputed_message = Some(msg);
                subj
            } else {
                report::render(pr_title.trim(), &report::Vars::of_input(run, changes))
            };

            let branch = if make_branch {
                let new = free_pr_branch(&git, &top, &subject, &run.id);
                switch_to_new_branch(&git, &top, &new, &branch_base)?;
                run.set_pr_branch(new.clone());
                if let Some(base_sha) = head_commit(&git, &top) {
                    let common = origin.as_ref().map(|o| o.common_dir.as_path()).unwrap_or(top.as_path());
                    super::run::remember_flow_branch_base(common, &new, base_sha);
                }
                new
            } else {
                current
            };

            let (_, stage_paths) = stage_flow_changes(run, &git, &top)?;
            let staged = diff_staged_stat(&git, &top, &stage_paths)?;
            let message = if staged.trim().is_empty() {
                None
            } else if let Some(Some(msg)) = precomputed_message {
                Some(msg)
            } else {
                let written = written_message(run, &staged, changes, abort);
                Some(if written.trim().is_empty() { format!("{}: changes", run.compiled.flow.name) } else { written })
            };
            if let Some(message) = &message {
                item.progress(run, &format!("{}\n", first_line(message, "")));
                commit_staged_paths(&git, &top, message.trim(), &stage_paths)?;
            }
            item.progress(run, &run_process(&git, &top, &["push", "-u", "origin", &branch])?);
            (top, branch, subject)
        };
        let body = tail(changes.text.trim(), 6000).to_owned();
        let mut args = vec!["pr", "create", "--title", subject.as_str(), "--body", body.as_str(), "--head", branch.as_str()];
        if draft {
            args.push("--draft");
        }
        let created = gh.run(&top, &args)?;
        Ok(created.lines().rev().find(|line| line.trim().starts_with("http")).unwrap_or(created.trim()).trim().to_owned())
    })();
    match result {
        Ok(url) => {
            item.finish(run, true, &url, None);
            (true, url.clone(), Some(json!({ "url": url })))
        }
        Err(error) => {
            item.finish(run, false, &error, None);
            (false, error, None)
        }
    }
}

/// Whether the pull-request node makes its own branch: on the default branch,
/// on none (a detached `HEAD`), when the default isn't known (`origin/HEAD`
/// unset), on another flow's `flow/*` branch not created by this run, or when
/// this run started on the default branch / detached `HEAD` and another flow
/// moved `HEAD` underneath it.
fn needs_own_branch(branch: &str, default: Option<&str>, start_branch: Option<&str>, own_branch: Option<&str>) -> bool {
    if own_branch == Some(branch) {
        return false;
    }
    branch == "HEAD"
        || default.is_none_or(|default| default == branch)
        || branch.starts_with("flow/")
        || start_branch.is_some_and(|start| start == "HEAD" || default == Some(start))
}

/// A branch name from a PR's title: `flow/reverse-sub-140021a0`.
fn pr_branch(subject: &str) -> String {
    let mut slug = String::new();
    for c in subject.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    format!("flow/{}", if slug.is_empty() { "changes" } else { slug })
}

/// Whether `name` already exists as a local branch or `origin` remote-tracking ref.
fn branch_taken(git: &Path, top: &Path, name: &str) -> bool {
    let local = format!("refs/heads/{name}");
    let remote = format!("refs/remotes/origin/{name}");
    run_process(git, top, &["show-ref", "--verify", "--quiet", &local]).is_ok()
        || run_process(git, top, &["show-ref", "--verify", "--quiet", &remote]).is_ok()
}

/// Allocate a free PR branch name for `subject`: `flow/<slug>`, then
/// `flow/<slug>-2`, `flow/<slug>-3`, …, checking both local and `origin`
/// tracking refs so repeated or concurrent runs never collide.
fn free_pr_branch(git: &Path, top: &Path, subject: &str, fallback_suffix: &str) -> String {
    let base = pr_branch(subject);
    if !branch_taken(git, top, &base) {
        return base;
    }
    for n in 2..=1000 {
        let candidate = format!("{base}-{n}");
        if !branch_taken(git, top, &candidate) {
            return candidate;
        }
    }
    let suffix: String = fallback_suffix.chars().filter(char::is_ascii_alphanumeric).collect();
    let suffix = tail(&suffix, 8);
    let suffix = if suffix.is_empty() { "new" } else { suffix };
    format!("{base}-{suffix}")
}

/// Call the session's tool `name` with `args` as `title`: approved, shown,
/// run. `(passed, output text, structured output)`.
fn call(run: &FlowRun, title: &str, name: &str, args: Json, cwd: &Path, abort: &AbortSignal) -> (bool, String, Option<Json>) {
    let Some(tool) = run.cx.shared.local_tools().into_iter().find(|tool| tool.spec().name == name) else {
        return (false, format!("The `{name}` tool isn't available in this session."), None);
    };
    let item = Item::new(run, title, ToolKind::Execute);
    if let Err(error) = approve(run, name, &args, &tool.tier_in(&args, cwd), title, approval_detail(&args), &item.call.id, abort) {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let output = run_tool(run, &*tool, args, title, &item, cwd, abort);
    let text = crate::agent_loop::text_of(&output.content);
    item.finish(run, !output.is_error, &text, output.details.card.clone());
    (!output.is_error, text, None)
}

/// Run `tool` now (it was approved) with a context of the run's.
fn run_tool(run: &FlowRun, tool: &dyn Tool, args: Json, title: &str, item: &Item, cwd: &Path, abort: &AbortSignal) -> ToolOutput {
    let spawner = run.spawner.get();
    let fallback_store;
    let snapshots: &EditStore = match spawner {
        Some(spawner) => &spawner.snapshots,
        None => {
            fallback_store = EditStore::new();
            &fallback_store
        }
    };
    let artifacts = spawner.map_or_else(|| run.cx.shared.agent_dir.join("artifacts"), |spawner| spawner.artifacts_dir.clone());
    let progress = |text: &str| item.progress(run, text);
    let card = |card: ToolCard| item.card(run, card);
    let checks = crate::tools::bash::CheckRuns::default();
    let cx = ToolCx {
        cwd,
        call_id: &item.call.id,
        item_id: &item.call.id,
        agent: Some(title),
        abort,
        progress: &progress,
        card: &card,
        snapshots,
        ui: &NoUi,
        spawner: None,
        artifacts_dir: &artifacts,
        agent_dir: &run.cx.shared.agent_dir,
        env: &[],
        scratch: spawner.map(|spawner| &spawner.scratch),
        after: None,
        checks: &checks,
        commit_check: None,
        owns: &[],
    };
    tool.run(args, &cx)
}

/// Commit: stage only paths created, modified, or deleted by this flow run
/// (never sweeping pre-existing untracked files), then commit with the
/// templated message or one the light model writes from the staged diff and the
/// run's results; optionally push. Approved as a command (exec tier).
fn commit(
    run: &FlowRun,
    title: &str,
    message: &CommitMessage,
    push: bool,
    input: &Payload,
    cwd: &Path,
    abort: &AbortSignal,
) -> (bool, String, Option<Json>) {
    let item = Item::new(run, title, ToolKind::Execute);
    let command = if push { "git add -- <files> && git commit && git push" } else { "git add -- <files> && git commit" };
    let tier = ToolTier { tier: Tier::Exec, override_reason: None };
    if let Err(error) = approve(run, "bash", &json!({ "command": command }), &tier, title, Some(command.to_owned()), &item.call.id, abort) {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let git_bin = dove_os::paths::find_program("git").unwrap_or_else(|| PathBuf::from("git"));
    let result = (|| -> Result<String, String> {
        let top = PathBuf::from(run_process(&git_bin, cwd, &["rev-parse", "--show-toplevel"])?.trim());
        let repo_lock = repo_git_lock_for(run, &git_bin, &top);
        let _git_guard = repo_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let (top, stage_paths) = stage_flow_changes(run, &git_bin, &top)?;
        if stage_paths.is_empty() {
            return Err("Nothing to commit: the flow made no changes.".to_owned());
        }
        let staged = diff_staged_stat(&git_bin, &top, &stage_paths)?;
        if staged.trim().is_empty() {
            return Err("Nothing to commit: the working tree has no changes.".to_owned());
        }
        let message = match message {
            CommitMessage::Template { text } => report::render(text, &report::Vars::of_input(run, input)),
            CommitMessage::Written => written_message(run, &staged, input, abort),
        };
        let message = if message.trim().is_empty() { format!("{}: changes", run.compiled.flow.name) } else { message };
        item.progress(run, &format!("{}\n", first_line(&message, "")));
        commit_staged_paths(&git_bin, &top, message.trim(), &stage_paths)?;
        let head = run_process(&git_bin, &top, &["log", "-1", "--format=%h %s"])?;
        if push {
            let pushed = run_process(&git_bin, &top, &["push"])?;
            item.progress(run, &pushed);
        }
        Ok(head.trim().to_owned())
    })();
    match result {
        Ok(head) => {
            item.finish(run, true, &head, None);
            let (hash, subject) = head.split_once(' ').unwrap_or((&head, ""));
            (true, head.clone(), Some(json!({ "commit": hash, "subject": subject })))
        }
        Err(error) => {
            item.finish(run, false, &error, None);
            (false, error, None)
        }
    }
}

/// A commit message the light model writes; the flow's name when it can't.
fn written_message(run: &FlowRun, staged: &str, input: &Payload, abort: &AbortSignal) -> String {
    let system = "Write a git commit message for the staged change: a subject line of at most 72 characters in the \
                  imperative mood, then a blank line and at most five short lines of body when they help. Answer with \
                  the message only.";
    let user = format!("Staged:\n{}\n\nWhat the agents reported:\n{}", tail(staged, 6000), tail(input.text.trim(), 8000));
    report::light(run, system, &user, abort).unwrap_or_else(|error| {
        log::warn!("flow commit message: {error}");
        format!("{}: changes", run.compiled.flow.name)
    })
}

/// MCP tool: `server`'s `tool` with string arguments rendered as templates.
#[allow(clippy::too_many_arguments)]
fn mcp(
    run: &FlowRun,
    title: &str,
    server: &str,
    tool: &str,
    args: &Map<String, Json>,
    input: &Payload,
    cwd: &Path,
    abort: &AbortSignal,
) -> (bool, String, Option<Json>) {
    let Some(hub) = run.cx.shared.mcp.clone() else {
        return (false, format!("{server} isn't set up for this project (Settings › MCP)."), None);
    };
    let vars = report::Vars::of_input(run, input);
    let args = report::render_args(args, &vars);
    let name = mcp_tool_name(server, tool);
    let item = Item::new(run, title, ToolKind::Other);
    let tier = ToolTier { tier: Tier::Write, override_reason: None };
    if let Err(error) = approve(
        run,
        &name,
        &Json::Object(args.clone()),
        &tier,
        title,
        Some(serde_json::to_string_pretty(&args).unwrap_or_default()),
        &item.call.id,
        abort,
    ) {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let output = {
        let call = HubCall { hub: &hub, server, tool };
        run_tool(run, &call, Json::Object(args), title, &item, cwd, abort)
    };
    let text = crate::agent_loop::text_of(&output.content);
    item.finish(run, !output.is_error, &text, None);
    let data = serde_json::from_str::<Json>(text.trim()).ok();
    (!output.is_error, text, data)
}

/// One hub call as a [`Tool`], so it runs with the same context as the rest.
struct HubCall<'a> {
    hub: &'a crate::mcp::McpHub,
    server: &'a str,
    tool: &'a str,
}

impl Tool for HubCall<'_> {
    fn spec(&self) -> dove_llm::ToolSpec {
        dove_llm::ToolSpec { name: mcp_tool_name(self.server, self.tool), description: String::new(), parameters: json!({}), strict: false }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Write, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        self.hub.call_tool(self.server, self.tool, args, cx)
    }
}

/// The session's policy on `tool` called with `args`: allowed, denied, or
/// asked on the desk.
#[allow(clippy::too_many_arguments)] // the call, what it shows, its item and the run's abort, as `decide_call` and `approval_request` take them
pub(super) fn approve(
    run: &FlowRun,
    tool: &str,
    args: &Json,
    tier: &ToolTier,
    title: &str,
    detail: Option<String>,
    item: &Arc<str>,
    abort: &AbortSignal,
) -> Result<(), String> {
    let policy = run.spawner.get().map_or_else(|| run.cx.shared.settings.approval.clone(), |spawner| spawner.policy.clone());
    match policy.decide_call(tool, args, tier, Some(&run.cx.cwd)) {
        Decision::Allow => Ok(()),
        Decision::Deny(reason) => Err(reason),
        Decision::Prompt { reason } => {
            let id = format!("flow-tool-{}-{}", run.id, uuid::Uuid::now_v7());
            let approval = approval_request(
                &id,
                tool,
                &format!("{} wants to run {title}", run.compiled.flow.name),
                detail,
                reason.as_deref(),
                Some(item.clone()),
            );
            match control::ask(run, approval, abort).as_deref() {
                Some(ALLOW_ONCE) => Ok(()),
                Some(ALLOW_ALWAYS) => {
                    policy.grant(tool);
                    Ok(())
                }
                Some(_) => Err(format!("Denied: you declined {title}.")),
                None => Err("Stopped before it was approved.".to_owned()),
            }
        }
    }
}

/// What an approval shows of a call.
fn approval_detail(args: &Json) -> Option<String> {
    args.get("command").and_then(Json::as_str).map(str::to_owned).or_else(|| Some(args.to_string()))
}

/// A tool node's item in the chat.
struct Item {
    call: ToolCall,
    started: Instant,
    output: Mutex<String>,
}

impl Item {
    fn new(run: &FlowRun, title: &str, kind: ToolKind) -> Self {
        let call = ToolCall {
            id: run.item_id(),
            kind,
            title: title.to_owned(),
            status: ToolStatus::Running,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        };
        run.ui(Event::ItemAdded(dove_agent_model::Item::Tool(call.clone())));
        Self { call, started: Instant::now(), output: Mutex::default() }
    }

    fn progress(&self, run: &FlowRun, text: &str) {
        let output = {
            let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            output.push_str(text);
            tail(&output, OUTPUT_CHARS).to_owned()
        };
        run.ui(Event::ItemUpdated(dove_agent_model::Item::Tool(ToolCall { output, ..self.call.clone() })));
    }

    fn card(&self, run: &FlowRun, card: ToolCard) {
        let output = self.output.lock().unwrap_or_else(PoisonError::into_inner).clone();
        run.ui(Event::ItemUpdated(dove_agent_model::Item::Tool(ToolCall { output, card: Some(card), ..self.call.clone() })));
    }

    fn finish(&self, run: &FlowRun, ok: bool, text: &str, card: Option<ToolCard>) {
        let call = ToolCall {
            status: if ok { ToolStatus::Done } else { ToolStatus::Failed },
            output: tail(text, OUTPUT_CHARS).to_owned(),
            duration: Some(self.started.elapsed()),
            card,
            ..self.call.clone()
        };
        run.ui(Event::ItemUpdated(dove_agent_model::Item::Tool(call)));
    }
}

#[cfg(test)]
mod tests {
    use super::{PR_COMMAND, free_pr_branch, needs_own_branch, outcome_line, run_process};
    use crate::{
        ApprovalMode,
        approval::{ApprovalPolicy, Decision},
        tools::{Tier, ToolTier},
    };

    #[test]
    fn a_checks_outcome_counts_its_tests() {
        let cargo = "running 14 tests\ntest crc_matches_c_on_empty ... FAILED\ntest result: FAILED. 12 passed; 2 failed; 0 ignored\n";
        assert_eq!(outcome_line(cargo, false), "2 of 14 failed");
        assert_eq!(outcome_line("test result: ok. 14 passed; 0 failed; 0 ignored", true), "14 tests pass");
        assert_eq!(outcome_line("===== 1 failed, 9 passed in 0.31s =====", false), "1 of 10 failed");
        assert_eq!(outcome_line("Tests:       11 passed, 11 total", true), "11 tests pass");
        assert_eq!(outcome_line("Built in 3s\nwarning: unused", true), "Built in 3s");
    }

    #[test]
    fn a_pull_request_makes_its_own_branch_unless_on_a_known_other_one() {
        assert!(needs_own_branch("main", Some("main"), Some("main"), None));
        assert!(needs_own_branch("HEAD", Some("main"), Some("HEAD"), None), "a detached HEAD");
        assert!(needs_own_branch("master", None, Some("master"), None), "origin/HEAD unset: master may be the default");
        assert!(needs_own_branch("feat/x", None, Some("feat/x"), None));
        assert!(!needs_own_branch("feat/x", Some("main"), Some("feat/x"), None));
        assert!(!needs_own_branch("feat/x", Some("main"), None, None));
        assert!(needs_own_branch("flow/other-run", Some("main"), Some("main"), None), "must not hijack another flow's PR branch");
        assert!(
            needs_own_branch("flow/previous-run", Some("main"), Some("flow/previous-run"), None),
            "foreign flow/* branch gets a new branch"
        );
        assert!(needs_own_branch("feat/switched", Some("main"), Some("main"), None), "run started on default before HEAD moved");
        assert!(
            !needs_own_branch("flow/my-run", Some("main"), Some("main"), Some("flow/my-run")),
            "branch created by this run itself is reused"
        );
    }

    #[test]
    fn free_pr_branch_avoids_local_and_remote_collisions() {
        let git = dove_os::paths::find_program("git").expect("git available");
        let dir = std::env::temp_dir().join(format!("dove-free-pr-branch-{}", uuid::Uuid::now_v7()));
        let remote = dir.join("origin.git");
        let work = dir.join("work");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run_process(&git, &remote, &["init", "--bare", "-q"]).unwrap();
        run_process(&git, &work, &["init", "-q"]).unwrap();
        run_process(&git, &work, &["config", "user.name", "Test"]).unwrap();
        run_process(&git, &work, &["config", "user.email", "test@example.invalid"]).unwrap();
        std::fs::write(work.join("README.md"), "hi\n").unwrap();
        run_process(&git, &work, &["add", "README.md"]).unwrap();
        run_process(&git, &work, &["commit", "-q", "-m", "init"]).unwrap();
        run_process(&git, &work, &["remote", "add", "origin", &remote.to_string_lossy()]).unwrap();

        assert_eq!(free_pr_branch(&git, &work, "Update docs", "run-1"), "flow/update-docs");
        run_process(&git, &work, &["branch", "flow/update-docs"]).unwrap();
        assert_eq!(free_pr_branch(&git, &work, "Update docs", "run-2"), "flow/update-docs-2");

        // Push flow/update-docs-2 to origin and delete it locally: remote-tracking ref still blocks reuse.
        run_process(&git, &work, &["branch", "flow/update-docs-2"]).unwrap();
        run_process(&git, &work, &["push", "-q", "-u", "origin", "flow/update-docs-2"]).unwrap();
        run_process(&git, &work, &["branch", "-D", "flow/update-docs-2"]).unwrap();
        assert_eq!(free_pr_branch(&git, &work, "Update docs", "run-3"), "flow/update-docs-3");

        // Empty/punctuation titles fall back to flow/changes and still increment cleanly.
        assert_eq!(free_pr_branch(&git, &work, "!!!", "run-4"), "flow/changes");
        run_process(&git, &work, &["branch", "flow/changes"]).unwrap();
        assert_eq!(free_pr_branch(&git, &work, "!!!", "run-5"), "flow/changes-2");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pull_request_follows_the_push_policy_and_mode() {
        let mut policy = ApprovalPolicy::new(ApprovalMode::Write);
        policy.rules = crate::permissions::Rules::from_json(Some(&serde_json::json!({ "run": "allow" })));
        let tier = ToolTier { tier: Tier::Exec, override_reason: None };
        let args = serde_json::json!({ "command": PR_COMMAND });
        assert_eq!(
            policy.decide_call("bash", &args, &tier, None),
            Decision::Prompt { reason: None },
            "asks as a push even when Run is Allow"
        );
        policy.rules.publish = Some(crate::approval::Policy::Allow);
        assert_eq!(policy.decide_call("bash", &args, &tier, None), Decision::Allow, "runs when Push or publish is Allow");
        policy.rules.publish = None;
        policy.set_session_mode(Some(ApprovalMode::Yolo));
        assert_eq!(policy.decide_call("bash", &args, &tier, None), Decision::Allow, "runs under Always allow");
        policy.rules.publish = Some(crate::approval::Policy::Deny);
        assert!(matches!(policy.decide_call("bash", &args, &tier, None), Decision::Deny(_)), "refused when Push or publish is Never");
    }
}
