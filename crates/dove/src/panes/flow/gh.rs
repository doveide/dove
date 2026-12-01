//! GitHub through the `gh` CLI: whether it is installed and signed in, the
//! repository, pull requests (reviews, checks, linked issues) and issues,
//! and the board's transitions (open a draft PR, mark it ready, request
//! review, merge, close an issue).
//!
//! The parsers take the JSON `gh … --json` prints, so they are tested on
//! captured output.

use std::path::Path;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::run::{output, run_checked};

/// Fields asked of `gh pr list`.
pub const PR_FIELDS: &str = "number,title,state,isDraft,headRefName,baseRefName,author,labels,updatedAt,mergedAt,url,reviewDecision,statusCheckRollup,closingIssuesReferences,body,milestone";
/// Fields asked of `gh issue list`.
pub const ISSUE_FIELDS: &str = "number,title,state,stateReason,labels,author,assignees,updatedAt,closedAt,url,body,milestone";

/// How far the board can use GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GhStatus {
    /// `gh` is not on PATH.
    Missing,
    /// Installed but not signed in to github.com.
    SignedOut,
    /// Signed in as `login`; `repo` is `None` when the folder has no GitHub
    /// remote.
    Ready { login: String, repo: Option<Repo> },
}

impl GhStatus {
    pub fn repo(&self) -> Option<&Repo> {
        match self {
            GhStatus::Ready { repo, .. } => repo.as_ref(),
            _ => None,
        }
    }

    pub fn login(&self) -> Option<&str> {
        match self {
            GhStatus::Ready { login, .. } => Some(login),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    /// `owner/name`.
    pub name_with_owner: String,
    pub url: String,
    pub default_branch: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDecision {
    None,
    Required,
    Approved,
    ChangesRequested,
}

/// Where one check stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckState {
    Fail,
    Pending,
    Pass,
    Neutral,
    Skipped,
}

/// A CI check (or a local build, check or test run).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    /// The workflow, or where a local failure points ("queue.cpp:13").
    pub detail: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pr {
    pub number: u64,
    pub title: String,
    pub state: PrState,
    pub draft: bool,
    pub head: String,
    pub base: String,
    pub author: Option<String>,
    pub labels: Vec<String>,
    pub updated: Option<DateTime<Utc>>,
    pub merged_at: Option<DateTime<Utc>>,
    pub url: String,
    pub review: ReviewDecision,
    pub checks: Vec<Check>,
    /// Issues the PR closes when merged.
    pub closes: Vec<u64>,
    pub body: String,
    pub milestone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub open: bool,
    /// Closed as completed (not "not planned").
    pub completed: bool,
    pub labels: Vec<String>,
    pub author: Option<String>,
    pub assignees: Vec<String>,
    pub updated: Option<DateTime<Utc>>,
    pub closed_at: Option<DateTime<Utc>>,
    pub url: String,
    pub body: String,
    pub milestone: Option<String>,
}

#[derive(Deserialize)]
struct RawLogin {
    login: String,
}

#[derive(Deserialize)]
struct RawName {
    name: String,
}

#[derive(Deserialize)]
struct RawTitle {
    title: String,
}

#[derive(Deserialize)]
struct RawNumber {
    number: u64,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum RawCheck {
    CheckRun {
        name: String,
        status: Option<String>,
        conclusion: Option<String>,
        #[serde(rename = "workflowName")]
        workflow: Option<String>,
        #[serde(rename = "detailsUrl")]
        url: Option<String>,
    },
    StatusContext {
        context: String,
        state: Option<String>,
        #[serde(rename = "targetUrl")]
        url: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    number: u64,
    title: String,
    state: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    head_ref_name: String,
    #[serde(default)]
    base_ref_name: String,
    author: Option<RawLogin>,
    #[serde(default)]
    labels: Vec<RawName>,
    updated_at: Option<String>,
    merged_at: Option<String>,
    #[serde(default)]
    url: String,
    review_decision: Option<String>,
    status_check_rollup: Option<Vec<RawCheck>>,
    closing_issues_references: Option<Vec<RawNumber>>,
    body: Option<String>,
    milestone: Option<RawTitle>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIssue {
    number: u64,
    title: String,
    state: String,
    state_reason: Option<String>,
    #[serde(default)]
    labels: Vec<RawName>,
    author: Option<RawLogin>,
    #[serde(default)]
    assignees: Vec<RawLogin>,
    updated_at: Option<String>,
    closed_at: Option<String>,
    #[serde(default)]
    url: String,
    body: Option<String>,
    milestone: Option<RawTitle>,
}

fn time(value: Option<String>) -> Option<DateTime<Utc>> {
    value
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|time| time.with_timezone(&Utc))
}

fn check_run_state(status: Option<&str>, conclusion: Option<&str>) -> CheckState {
    if status.is_some_and(|status| status != "COMPLETED") {
        return CheckState::Pending;
    }
    match conclusion.unwrap_or("") {
        "SUCCESS" => CheckState::Pass,
        "SKIPPED" => CheckState::Skipped,
        "NEUTRAL" => CheckState::Neutral,
        "" => CheckState::Pending,
        _ => CheckState::Fail,
    }
}

fn context_state(state: Option<&str>) -> CheckState {
    match state.unwrap_or("") {
        "SUCCESS" => CheckState::Pass,
        "FAILURE" | "ERROR" => CheckState::Fail,
        _ => CheckState::Pending,
    }
}

/// A PR's checks, one per name (the rollup repeats a check for every run).
fn checks(raw: Vec<RawCheck>) -> Vec<Check> {
    let mut out: Vec<Check> = Vec::with_capacity(raw.len());
    for check in raw {
        let check = match check {
            RawCheck::CheckRun {
                name,
                status,
                conclusion,
                workflow,
                url,
            } => Check {
                state: check_run_state(status.as_deref(), conclusion.as_deref()),
                name,
                detail: workflow.filter(|workflow| !workflow.is_empty()),
                url,
            },
            RawCheck::StatusContext { context, state, url } => Check {
                name: context,
                state: context_state(state.as_deref()),
                detail: None,
                url,
            },
            RawCheck::Other => continue,
        };
        if !out.iter().any(|seen| seen.name == check.name && seen.detail == check.detail) {
            out.push(check);
        }
    }
    out
}

/// `gh pr list --json PR_FIELDS` output.
pub fn parse_prs(json: &str) -> Result<Vec<Pr>> {
    let raw: Vec<RawPr> = serde_json::from_str(json)?;
    Ok(raw
        .into_iter()
        .map(|pr| Pr {
            number: pr.number,
            title: pr.title,
            state: match pr.state.as_str() {
                "MERGED" => PrState::Merged,
                "CLOSED" => PrState::Closed,
                _ => PrState::Open,
            },
            draft: pr.is_draft,
            head: pr.head_ref_name,
            base: pr.base_ref_name,
            author: pr.author.map(|author| author.login),
            labels: pr.labels.into_iter().map(|label| label.name).collect(),
            updated: time(pr.updated_at),
            merged_at: time(pr.merged_at),
            url: pr.url,
            review: match pr.review_decision.as_deref() {
                Some("APPROVED") => ReviewDecision::Approved,
                Some("CHANGES_REQUESTED") => ReviewDecision::ChangesRequested,
                Some("REVIEW_REQUIRED") => ReviewDecision::Required,
                _ => ReviewDecision::None,
            },
            checks: checks(pr.status_check_rollup.unwrap_or_default()),
            closes: pr
                .closing_issues_references
                .unwrap_or_default()
                .into_iter()
                .map(|issue| issue.number)
                .collect(),
            body: pr.body.unwrap_or_default(),
            milestone: pr.milestone.map(|milestone| milestone.title),
        })
        .collect())
}

/// `gh issue list --json ISSUE_FIELDS` output.
pub fn parse_issues(json: &str) -> Result<Vec<Issue>> {
    let raw: Vec<RawIssue> = serde_json::from_str(json)?;
    Ok(raw
        .into_iter()
        .map(|issue| {
            let open = issue.state == "OPEN";
            Issue {
                number: issue.number,
                title: issue.title,
                open,
                completed: !open && issue.state_reason.as_deref() != Some("NOT_PLANNED"),
                labels: issue.labels.into_iter().map(|label| label.name).collect(),
                author: issue.author.map(|author| author.login),
                assignees: issue.assignees.into_iter().map(|assignee| assignee.login).collect(),
                updated: time(issue.updated_at),
                closed_at: time(issue.closed_at),
                url: issue.url,
                body: issue.body.unwrap_or_default(),
                milestone: issue.milestone.map(|milestone| milestone.title),
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct RawAuth {
    hosts: std::collections::HashMap<String, Vec<RawHost>>,
}

#[derive(Deserialize)]
struct RawHost {
    #[serde(default)]
    state: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    login: String,
}

/// The signed-in github.com login from `gh auth status --json hosts`.
pub fn parse_auth(json: &str) -> Option<String> {
    let raw: RawAuth = serde_json::from_str(json).ok()?;
    raw.hosts
        .get("github.com")?
        .iter()
        .find(|host| host.active && host.state == "success" && !host.login.is_empty())
        .map(|host| host.login.clone())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepo {
    name_with_owner: String,
    #[serde(default)]
    url: String,
    default_branch_ref: Option<RawName>,
}

/// `gh repo view --json nameWithOwner,url,defaultBranchRef` output.
pub fn parse_repo(json: &str) -> Option<Repo> {
    let raw: RawRepo = serde_json::from_str(json).ok()?;
    Some(Repo {
        name_with_owner: raw.name_with_owner,
        url: raw.url,
        default_branch: raw
            .default_branch_ref
            .map(|branch| branch.name)
            .filter(|name| !name.is_empty()),
    })
}

/// The open milestone due first, from `gh api repos/{o}/{r}/milestones`
/// (sorted by due date): the board's sprint.
pub fn parse_milestone(json: &str) -> Option<String> {
    let raw: Vec<RawTitle> = serde_json::from_str(json).ok()?;
    raw.into_iter().next().map(|milestone| milestone.title)
}

/// GitHub task-list items in an issue or PR body: `(text, done)`.
pub fn task_list(body: &str) -> Vec<(String, bool)> {
    body.lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix("- ").or_else(|| line.trim_start().strip_prefix("* "))?;
            let (done, text) = if let Some(text) = rest.strip_prefix("[ ] ") {
                (false, text)
            } else if let Some(text) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
                (true, text)
            } else {
                return None;
            };
            Some((text.trim().to_string(), done))
        })
        .collect()
}

/// The prose of a body: its first paragraphs without task lists, headings,
/// HTML comments or images, at most `max` characters.
pub fn summary(body: &str, max: usize) -> String {
    let mut out = String::new();
    let mut in_comment = false;
    for line in body.lines() {
        let line = line.trim();
        if in_comment {
            in_comment = !line.contains("-->");
            continue;
        }
        if line.starts_with("<!--") {
            in_comment = !line.contains("-->");
            continue;
        }
        if line.is_empty() {
            if !out.is_empty() && out.len() > max / 2 {
                break;
            }
            continue;
        }
        if line.starts_with('#')
            || line.starts_with("- [")
            || line.starts_with("* [")
            || line.starts_with("![")
            || line.starts_with('<')
            || line.starts_with("```")
        {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line);
        if out.len() >= max {
            break;
        }
    }
    if out.len() > max {
        let mut cut = max;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        // At a word boundary, when there is one.
        if let Some(space) = out.rfind(' ') {
            out.truncate(space);
        }
        out.push('…');
    }
    out
}

/// `body` with its `index`th task-list item checked (`done`) or not.
pub fn toggle_task_line(body: &str, index: usize, done: bool) -> Option<String> {
    let mut seen = 0;
    let mut out = String::with_capacity(body.len());
    let mut changed = false;
    for line in body.split_inclusive('\n') {
        let indent = line.len() - line.trim_start().len();
        let rest = &line[indent..];
        let bullet = rest.starts_with("- ") || rest.starts_with("* ");
        let mark = rest.get(2..5);
        if bullet && matches!(mark, Some("[ ]" | "[x]" | "[X]")) && rest.get(5..6) == Some(" ") {
            if seen == index {
                out.push_str(&line[..indent + 2]);
                out.push_str(if done { "[x]" } else { "[ ]" });
                out.push_str(&rest[5..]);
                changed = true;
                seen += 1;
                continue;
            }
            seen += 1;
        }
        out.push_str(line);
    }
    changed.then_some(out)
}

#[derive(Deserialize)]
struct RawBody {
    #[serde(default)]
    body: String,
}

/// Check task `index` of issue (`kind` "issue") or PR (`kind` "pr")
/// `number` on GitHub, rewriting its body.
pub fn set_task(root: &Path, kind: &str, number: u64, index: usize, done: bool) -> Result<()> {
    let number = number.to_string();
    let json = gh_out(&[kind, "view", &number, "--json", "body"], Some(root))?;
    let body = serde_json::from_str::<RawBody>(&json)?.body;
    let updated = toggle_task_line(&body, index, done).ok_or_else(|| anyhow!("the task list changed on GitHub"))?;
    gh_run(&[kind, "edit", &number, "--body", &updated], Some(root)).map(drop)
}

/// Where `gh` is: on PATH, or where its installers put it (dove's own PATH
/// predates an install made from the board).
pub fn program() -> Option<std::path::PathBuf> {
    if let Some(found) = dove_build::which("gh") {
        return Some(found);
    }
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(var) {
                let base = std::path::PathBuf::from(base);
                candidates.push(base.join("GitHub CLI").join("gh.exe"));
                candidates.push(base.join("Programs").join("GitHub CLI").join("gh.exe"));
            }
        }
    } else {
        candidates.extend(["/opt/homebrew/bin/gh", "/usr/local/bin/gh", "/usr/bin/gh"].map(Into::into));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn gh_out(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let program = program().ok_or_else(|| anyhow!("the GitHub CLI (gh) is not installed"))?;
    output(&program.to_string_lossy(), args, cwd)
}

fn gh_run(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let program = program().ok_or_else(|| anyhow!("the GitHub CLI (gh) is not installed"))?;
    run_checked(&program.to_string_lossy(), args, cwd)
}

/// Installed? Signed in? Which repository is `root`?
pub fn status(root: &Path) -> GhStatus {
    if program().is_none() {
        return GhStatus::Missing;
    }
    let Some(login) = gh_out(&["auth", "status", "--json", "hosts"], None)
        .ok()
        .and_then(|json| parse_auth(&json))
    else {
        return GhStatus::SignedOut;
    };
    let repo = gh_out(&["repo", "view", "--json", "nameWithOwner,url,defaultBranchRef"], Some(root))
        .ok()
        .and_then(|json| parse_repo(&json));
    GhStatus::Ready { login, repo }
}

/// Pull requests and issues of the repository in `root`, newest first.
pub fn load(root: &Path) -> Result<(Vec<Pr>, Vec<Issue>)> {
    let prs = gh_out(
        &["pr", "list", "--state", "all", "--limit", "60", "--json", PR_FIELDS],
        Some(root),
    )?;
    let issues = gh_out(
        &["issue", "list", "--state", "all", "--limit", "100", "--json", ISSUE_FIELDS],
        Some(root),
    )?;
    Ok((parse_prs(&prs)?, parse_issues(&issues)?))
}

/// The sprint: the open milestone due first.
pub fn milestone(root: &Path, repo: &Repo) -> Option<String> {
    let path = format!(
        "repos/{}/milestones?state=open&sort=due_on&direction=asc&per_page=1",
        repo.name_with_owner
    );
    gh_out(&["api", &path], Some(root))
        .ok()
        .and_then(|json| parse_milestone(&json))
}

/// Open a pull request for `head` into `base`, asking `reviewers` (logins)
/// to review it; its URL.
pub fn create_pr(root: &Path, head: &str, base: &str, title: &str, body: &str, draft: bool, reviewers: &[String]) -> Result<String> {
    let mut args = vec!["pr", "create", "--head", head, "--base", base, "--title", title, "--body", body];
    if draft {
        args.push("--draft");
    }
    for reviewer in reviewers {
        args.extend(["--reviewer", reviewer.as_str()]);
    }
    let out = gh_run(&args, Some(root))?;
    out.lines()
        .rev()
        .find(|line| line.starts_with("https://"))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("gh pr create printed no URL"))
}

/// Mark draft PR `number` ready for review, or (`undo`) back to draft.
pub fn set_ready(root: &Path, number: u64, undo: bool) -> Result<()> {
    let number = number.to_string();
    let mut args = vec!["pr", "ready", number.as_str()];
    if undo {
        args.push("--undo");
    }
    gh_run(&args, Some(root)).map(drop)
}

/// Ask `reviewers` (logins, comma-separated) to review PR `number`.
pub fn request_review(root: &Path, number: u64, reviewers: &str) -> Result<()> {
    let number = number.to_string();
    gh_run(&["pr", "edit", &number, "--add-reviewer", reviewers], Some(root)).map(drop)
}

/// Who can be asked to review in `repo` (`owner/name`): its collaborators
/// but `me`, from `gh api repos/{owner}/{repo}/collaborators`. Empty when
/// GitHub won't list them (only collaborators may see the list).
pub fn collaborators(root: &Path, repo: &str, me: &str) -> Vec<String> {
    let path = format!("repos/{repo}/collaborators?per_page=50");
    gh_out(&["api", &path, "--jq", ".[].login"], Some(root))
        .map(|out| parse_logins(&out, me))
        .unwrap_or_default()
}

/// One login per line, without `me` and repeats.
pub fn parse_logins(out: &str, me: &str) -> Vec<String> {
    let mut logins: Vec<String> = Vec::new();
    for login in out.lines().map(str::trim).filter(|login| !login.is_empty() && !login.eq_ignore_ascii_case(me)) {
        if !logins.iter().any(|seen| seen.eq_ignore_ascii_case(login)) {
            logins.push(login.to_owned());
        }
    }
    logins
}

/// Merge PR `number` with `method` ("squash", "merge" or "rebase"),
/// deleting its branch.
pub fn merge_pr(root: &Path, number: u64, method: &str) -> Result<()> {
    let number = number.to_string();
    let flag = format!("--{method}");
    gh_run(&["pr", "merge", &number, &flag, "--delete-branch"], Some(root)).map(drop)
}

pub fn close_issue(root: &Path, number: u64) -> Result<()> {
    let number = number.to_string();
    gh_run(&["issue", "close", &number, "--reason", "completed"], Some(root)).map(drop)
}

pub fn reopen_issue(root: &Path, number: u64) -> Result<()> {
    let number = number.to_string();
    gh_run(&["issue", "reopen", &number], Some(root)).map(drop)
}

/// Open a new issue; its URL.
pub fn create_issue(root: &Path, title: &str) -> Result<String> {
    let out = gh_run(&["issue", "create", "--title", title, "--body", ""], Some(root))?;
    out.lines()
        .rev()
        .find(|line| line.starts_with("https://"))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("gh issue create printed no URL"))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    /// Trimmed from `gh pr list -R cli/cli --state all --json PR_FIELDS`.
    const PRS: &str = r##"[
      {"author":{"is_bot":true,"login":"app/dependabot"},"baseRefName":"trunk","body":"Bumps golang.org/x/sys.\n- [x] tests pass\n- [ ] docs","closingIssuesReferences":[],"headRefName":"dependabot/go_modules/golang.org/x/sys-0.50.0","isDraft":false,"labels":[{"id":"LA_kwDODKw3uc8AAAABYP6ixA","name":"dependencies","description":"Pull requests that update a dependency file","color":"0366d6"}],"mergedAt":null,"milestone":null,"number":15010,"reviewDecision":"REVIEW_REQUIRED","state":"OPEN","statusCheckRollup":[
        {"__typename":"CheckRun","completedAt":"2026-11-10T14:03:29Z","conclusion":"SKIPPED","detailsUrl":"https://github.com/cli/cli/actions/runs/42830264742/job/129878151757","name":"label-external","startedAt":"2026-11-10T14:03:29Z","status":"COMPLETED","workflowName":"PR Triaging"},
        {"__typename":"CheckRun","completedAt":"2026-11-10T14:03:29Z","conclusion":"SKIPPED","detailsUrl":"https://github.com/cli/cli/actions/runs/42830265344/job/129878150542","name":"label-external","startedAt":"2026-11-10T14:03:29Z","status":"COMPLETED","workflowName":"PR Triaging"},
        {"__typename":"CheckRun","completedAt":null,"conclusion":"","detailsUrl":"https://github.com/cli/cli/actions/runs/1/job/2","name":"build (windows-latest)","startedAt":"2026-11-10T14:03:29Z","status":"IN_PROGRESS","workflowName":"Tests"},
        {"__typename":"StatusContext","context":"license/cla","state":"FAILURE","targetUrl":"https://cla.example/cli"}
      ],"title":"chore(deps): bump golang.org/x/sys from 0.49.0 to 0.50.0","updatedAt":"2026-11-10T14:03:41Z","url":"https://github.com/cli/cli/pull/15010"},
      {"author":{"id":"U_1","is_bot":false,"login":"williammartin","name":"William"},"baseRefName":"trunk","body":"Fixes the thing.","closingIssuesReferences":[{"id":"I_kwDODKw3uc8AAAABLSPIOQ","number":14053,"repository":{"id":"MDEw","name":"cli","owner":{"id":"MDEy","login":"cli"}},"url":"https://github.com/cli/cli/issues/14053"}],"headRefName":"wm/fix-14053","isDraft":true,"labels":[],"mergedAt":"2026-11-10T15:45:36Z","milestone":{"number":3,"title":"v2.99","description":"","dueOn":null},"number":15009,"reviewDecision":"APPROVED","state":"MERGED","statusCheckRollup":[{"__typename":"CheckRun","completedAt":"2026-11-10T10:31:13Z","conclusion":"SUCCESS","detailsUrl":"https://github.com/cli/cli/actions/runs/42797268186/job/129772676726","name":"CodeQL-Build","startedAt":"2026-11-10T10:28:05Z","status":"COMPLETED","workflowName":"Code Scanning"},{"__typename":"CheckRun","conclusion":"FAILURE","name":"lint","status":"COMPLETED","workflowName":"Lint"}],"title":"Fix pager","updatedAt":"2026-11-10T15:45:37Z","url":"https://github.com/cli/cli/pull/15009"}
    ]"##;

    /// Trimmed from `gh issue list -R cli/cli --state all --json ISSUE_FIELDS`.
    const ISSUES: &str = r####"[
      {"assignees":[],"author":{"id":"U_kgDOEw2Vxw","is_bot":false,"login":"asgard118-asgard","name":""},"body":"I am going through the docs","closedAt":"2026-11-11T01:42:16Z","labels":[{"id":"LA_kwDODKw3uc8AAAACFc3YjA","name":"suspected-spam","description":"Issue is likely a spam","color":"c62946"}],"milestone":null,"number":15026,"state":"CLOSED","stateReason":"NOT_PLANNED","title":"Question about the documented behaviour","updatedAt":"2026-11-11T01:42:16Z","url":"https://github.com/cli/cli/issues/15026"},
      {"assignees":[{"id":"U_2","login":"babakks","name":"Babak"}],"author":{"id":"U_kgDOBazbJw","is_bot":false,"login":"thedavidweng","name":"Davy"},"body":"### Describe the feature\n\nAllow `gh pr view` to show checks.\n- [ ] design\n- [x] spike","closedAt":null,"labels":[{"name":"enhancement"}],"milestone":{"title":"Sprint 14"},"number":15025,"state":"OPEN","stateReason":null,"title":"Show checks in pr view","updatedAt":"2026-11-11T01:15:58Z","url":"https://github.com/cli/cli/issues/15025"},
      {"assignees":[],"author":null,"body":null,"closedAt":"2026-11-01T00:00:00Z","labels":[],"milestone":null,"number":14053,"state":"CLOSED","stateReason":"COMPLETED","title":"Pager breaks","updatedAt":"2026-11-01T00:00:00Z","url":"https://github.com/cli/cli/issues/14053"}
    ]"####;

    #[test]
    fn parses_prs_with_checks_and_closing_issues() {
        let prs = parse_prs(PRS).unwrap();
        assert_eq!(prs.len(), 2);
        let open = &prs[0];
        assert_eq!(open.number, 15010);
        assert_eq!(open.state, PrState::Open);
        assert!(!open.draft);
        assert_eq!(open.author.as_deref(), Some("app/dependabot"));
        assert_eq!(open.labels, ["dependencies"]);
        assert_eq!(open.review, ReviewDecision::Required);
        // The duplicate label-external run is folded into one check.
        assert_eq!(
            open.checks.iter().map(|check| (check.name.as_str(), check.state)).collect::<Vec<_>>(),
            [
                ("label-external", CheckState::Skipped),
                ("build (windows-latest)", CheckState::Pending),
                ("license/cla", CheckState::Fail),
            ]
        );
        assert_eq!(open.checks[0].detail.as_deref(), Some("PR Triaging"));
        assert!(open.closes.is_empty());
        assert!(open.updated.is_some());
        assert_eq!(open.merged_at, None);

        let merged = &prs[1];
        assert_eq!(merged.state, PrState::Merged);
        assert!(merged.draft);
        assert_eq!(merged.closes, [14053]);
        assert_eq!(merged.review, ReviewDecision::Approved);
        assert_eq!(merged.milestone.as_deref(), Some("v2.99"));
        assert_eq!(merged.checks[1].state, CheckState::Fail);
        assert_eq!(merged.head, "wm/fix-14053");
    }

    #[test]
    fn parses_issues() {
        let issues = parse_issues(ISSUES).unwrap();
        assert_eq!(issues.len(), 3);
        assert!(!issues[0].open && !issues[0].completed);
        assert!(issues[1].open);
        assert_eq!(issues[1].assignees, ["babakks"]);
        assert_eq!(issues[1].milestone.as_deref(), Some("Sprint 14"));
        assert!(!issues[2].open && issues[2].completed);
        assert_eq!(issues[2].author, None);
        assert_eq!(task_list(&issues[1].body), [("design".to_string(), false), ("spike".to_string(), true)]);
        assert_eq!(summary(&issues[1].body, 200), "Allow `gh pr view` to show checks.");
    }

    #[test]
    fn parses_auth_repo_and_milestone() {
        let auth = r#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"whosstyler","tokenSource":"keyring","scopes":"repo","gitProtocol":"https"}]}}"#;
        assert_eq!(parse_auth(auth).as_deref(), Some("whosstyler"));
        let failed = r#"{"hosts":{"github.com":[{"state":"error","active":true,"host":"github.com","login":"x"}]}}"#;
        assert_eq!(parse_auth(failed), None);
        assert_eq!(parse_auth(r#"{"hosts":{}}"#), None);

        let repo = parse_repo(r#"{"defaultBranchRef":{"name":"trunk"},"nameWithOwner":"cli/cli","url":"https://github.com/cli/cli"}"#).unwrap();
        assert_eq!(repo.name_with_owner, "cli/cli");
        assert_eq!(repo.default_branch.as_deref(), Some("trunk"));
        let empty = parse_repo(r#"{"defaultBranchRef":{"name":""},"nameWithOwner":"me/new","url":""}"#).unwrap();
        assert_eq!(empty.default_branch, None);

        assert_eq!(parse_milestone(r#"[{"title":"Sprint 14","number":1}]"#).as_deref(), Some("Sprint 14"));
        assert_eq!(parse_milestone("[]"), None);
    }

    #[test]
    fn summary_skips_markup_and_truncates() {
        let body = "<!-- template -->\n## Summary\n\nSubmit once per frame.\nFlush at kMaxBatch.\n\n- [ ] bench\n\nLater paragraph that is long enough to be cut off here.";
        assert_eq!(summary(body, 200), "Submit once per frame. Flush at kMaxBatch. Later paragraph that is long enough to be cut off here.");
        assert_eq!(summary(body, 30), "Submit once per frame. Flush…");
    }

    #[test]
    fn toggles_one_task_in_a_body() {
        let body = "Intro\r\n- [ ] design\r\n  * [x] spike\r\n- [ ]no space\r\n- [ ] ship\r\n";
        assert_eq!(task_list(body).len(), 3);
        assert_eq!(
            toggle_task_line(body, 0, true).unwrap(),
            "Intro\r\n- [x] design\r\n  * [x] spike\r\n- [ ]no space\r\n- [ ] ship\r\n"
        );
        assert_eq!(
            toggle_task_line(body, 1, false).unwrap(),
            "Intro\r\n- [ ] design\r\n  * [ ] spike\r\n- [ ]no space\r\n- [ ] ship\r\n"
        );
        assert_eq!(
            toggle_task_line(body, 2, true).unwrap(),
            "Intro\r\n- [ ] design\r\n  * [x] spike\r\n- [ ]no space\r\n- [x] ship\r\n"
        );
        assert_eq!(toggle_task_line(body, 3, true), None);
    }
}
