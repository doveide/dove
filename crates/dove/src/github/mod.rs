//! Pull requests on GitHub, through the `gh` CLI on the user's machine as
//! the user signed in there (dove holds no token): the inbox (PRs waiting
//! for your review, yours, recently merged), one PR in full (files, review
//! threads), replying to and resolving threads, and submitting a review
//! with its line comments.
//!
//! The calls are thin; what GitHub answers is turned into these types by
//! [`parse`], tested on recorded answers. What dove keeps of a PR between
//! runs (when it was last seen, unsent review comments) is in [`local`].

pub mod account;
pub mod board;
pub mod cli;
pub mod conversation;
pub mod local;
pub mod parse;

use std::{
    fmt,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use gpui_kit::{Action, App, Window};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Ask Flock to address the unresolved review threads of PR `number` (the
/// inbox's F, the PR header's "Ask Flock to address"):
/// `{"number":142}`. Handled by the workspace.
#[derive(Action, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[action(namespace = github)]
pub struct AskFlock {
    pub number: u64,
}

/// Open PR `number` of the project in the Changes view; `review`: with the
/// Submit review popover up (the inbox's R): `{"number":142,"review":true}`.
#[derive(Action, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[action(namespace = github)]
pub struct OpenPullRequest {
    pub number: u64,
    #[serde(default)]
    pub review: bool,
}

gpui_kit::actions!(
    github,
    [
        /// Open a pull request for a branch (the inbox's New). Handled by
        /// the workspace.
        NewPullRequest,
    ]
);

/// The schema of an action whose fields are `number` and, for
/// [`OpenPullRequest`], `review`.
fn pr_schema(review: bool) -> gpui_kit::private::schemars::Schema {
    let mut properties = serde_json::Map::new();
    properties.insert("number".into(), json!({ "type": "integer", "minimum": 1 }));
    if review {
        properties.insert("review".into(), json!({ "type": "boolean" }));
    }
    gpui_kit::private::schemars::json_schema!({ "type": "object", "required": ["number"], "properties": properties })
}

impl gpui_kit::private::schemars::JsonSchema for AskFlock {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "AskFlock".into()
    }

    fn json_schema(_: &mut gpui_kit::private::schemars::SchemaGenerator) -> gpui_kit::private::schemars::Schema {
        pr_schema(false)
    }
}

impl gpui_kit::private::schemars::JsonSchema for OpenPullRequest {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "OpenPullRequest".into()
    }

    fn json_schema(_: &mut gpui_kit::private::schemars::SchemaGenerator) -> gpui_kit::private::schemars::Schema {
        pr_schema(true)
    }
}

/// Why GitHub could not be asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GhError {
    /// `gh` is not installed.
    Missing,
    /// `gh` is not signed in to github.com (or its token was revoked).
    SignedOut,
    /// The project has no GitHub remote (or is no repository).
    NoRemote,
    /// The API's rate limit is used up.
    RateLimited,
    /// Anything else, in GitHub's or gh's words.
    Other(String),
}

impl GhError {
    /// What a failed `gh` printed, as one of the cases dove explains.
    pub fn classify(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("rate limit") {
            return Self::RateLimited;
        }
        if ["gh auth login", "not logged in", "bad credentials", "http 401", "to use github cli in automation", "authentication required"]
            .iter()
            .any(|needle| lower.contains(needle))
        {
            return Self::SignedOut;
        }
        if ["no git remotes", "none of the git remotes", "not a git repository", "could not determine base repository"]
            .iter()
            .any(|needle| lower.contains(needle))
        {
            return Self::NoRemote;
        }
        // The last line says what went wrong; earlier ones are progress.
        let line = message.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("gh failed");
        Self::Other(line.strip_prefix("gh: ").unwrap_or(line).to_owned())
    }
}

impl fmt::Display for GhError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("The GitHub CLI (gh) is not installed. Install it from cli.github.com, then refresh."),
            Self::SignedOut => f.write_str("gh is not signed in to GitHub. Run `gh auth login`, then refresh."),
            Self::NoRemote => f.write_str("This project has no GitHub remote."),
            Self::RateLimited => f.write_str("GitHub's API rate limit is used up. Try again in a few minutes."),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GhError {}

/// Where a PR's review stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewState {
    #[default]
    None,
    /// Waiting for a reviewer (someone else).
    Required,
    /// Waiting for your review.
    Requested,
    Approved,
    ChangesRequested,
}

impl ReviewState {
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Required => Some("Awaiting review"),
            Self::Requested => Some("Review requested"),
            Self::Approved => Some("Approved"),
            Self::ChangesRequested => Some("Changes requested"),
        }
    }
}

/// Where a PR's checks stand: counts of its last commit's checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
    pub total: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrSummary {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub head: String,
    pub base: String,
    pub updated: DateTime<Utc>,
    pub merged: Option<DateTime<Utc>>,
    pub draft: bool,
    pub review: ReviewState,
    pub checks: Checks,
    /// Conversation and review-thread comments by others (yours aren't
    /// counted).
    pub comments: u32,
    /// Comments by others since you last looked at the PR.
    pub unread: u32,
    pub url: String,
}

/// The pull requests worth your attention in one repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inbox {
    /// Who `gh` is signed in as.
    pub login: String,
    /// `owner/name`.
    pub repo: String,
    pub review_requested: Vec<PrSummary>,
    pub mine: Vec<PrSummary>,
    pub merged: Vec<PrSummary>,
}

/// Which side of the diff a line is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    /// The base.
    Left,
    /// The head.
    #[default]
    Right,
}

impl Side {
    pub fn api(self) -> &'static str {
        match self {
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created: DateTime<Utc>,
}

/// A review thread on a line of the PR's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    pub path: String,
    /// The line in the current diff; `None` once the code it was on changed.
    pub line: Option<u32>,
    /// The line it was written on.
    pub original_line: Option<u32>,
    pub side: Side,
    pub resolved: bool,
    pub outdated: bool,
    pub comments: Vec<Comment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrFile {
    pub path: String,
    pub additions: u32,
    pub deletions: u32,
    /// `ADDED`, `MODIFIED`, `DELETED`, `RENAMED`, `COPIED` or `CHANGED`.
    pub change: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrDetail {
    /// The PR's GraphQL node id.
    pub id: String,
    /// Who `gh` is signed in as.
    pub login: String,
    pub summary: PrSummary,
    /// The base branch's tip.
    pub base_sha: String,
    pub head_sha: String,
    pub files: Vec<PrFile>,
    pub threads: Vec<Thread>,
}

/// A review comment written in dove, sent with the review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub path: String,
    pub line: u32,
    pub side: Side,
    pub body: String,
}

/// The verdict a review is submitted with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReviewEvent {
    #[default]
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewEvent {
    pub fn api(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

/// Run `gh args…` in `cwd`, `input` on its stdin; its stdout.
fn gh(args: &[&str], cwd: &Path, input: Option<&str>) -> Result<String, GhError> {
    cli::with_input(args, cwd, input)
}

/// POST a GraphQL query with its variables; the answer.
fn graphql(root: &Path, query: &str, variables: serde_json::Value) -> Result<String, GhError> {
    let body = json!({ "query": query, "variables": variables }).to_string();
    gh(&["api", "graphql", "--input", "-"], root, Some(&body))
}

/// The GitHub repository of `root`: `(owner, name)`.
pub fn repo(root: &Path) -> Result<(String, String), GhError> {
    let json = gh(&["repo", "view", "--json", "nameWithOwner"], root, None)?;
    parse::repo(&json).ok_or(GhError::NoRemote)
}

/// The web address of the repository of `root`, on whichever GitHub host
/// it is (github.com, or a GitHub Enterprise server).
pub fn repo_url(root: &Path) -> Result<String, GhError> {
    let json = gh(&["repo", "view", "--json", "url"], root, None)?;
    parse::repo_url(&json).ok_or(GhError::NoRemote)
}

const PR_FIELDS: &str = "number title isDraft updatedAt mergedAt url author{login} headRefName baseRefName reviewDecision \
    commits(last:1){nodes{commit{statusCheckRollup{contexts(first:100){nodes{__typename \
    ...on CheckRun{status conclusion} ...on StatusContext{state}}}}}}} \
    comments(last:50){totalCount nodes{createdAt author{login}}}";

fn inbox_query() -> String {
    format!(
        "query($requested:String!,$mine:String!,$merged:String!){{viewer{{login}} \
         requested:search(query:$requested,type:ISSUE,first:30){{nodes{{...pr}}}} \
         mine:search(query:$mine,type:ISSUE,first:30){{nodes{{...pr}}}} \
         merged:search(query:$merged,type:ISSUE,first:10){{nodes{{...pr}}}}}} \
         fragment pr on PullRequest{{{PR_FIELDS} reviewThreads(first:50){{nodes{{comments(last:20){{totalCount nodes{{createdAt author{{login}}}}}}}}}}}}"
    )
}

/// The inbox of the repository in `root`.
pub fn inbox(root: &Path) -> Result<Inbox, GhError> {
    let (owner, name) = repo(root)?;
    let full = format!("{owner}/{name}");
    let variables = json!({
        "requested": format!("repo:{full} is:pr is:open review-requested:@me sort:updated-desc"),
        "mine": format!("repo:{full} is:pr is:open author:@me sort:updated-desc"),
        "merged": format!("repo:{full} is:pr is:merged sort:updated-desc"),
    });
    let json = graphql(root, &inbox_query(), variables)?;
    let seen = local::dir(root).map(|dir| local::seen(&dir)).unwrap_or_default();
    parse::inbox(&json, &full, &|number| seen.get(&number).copied())
}

/// Pull request `number`'s whole change as a unified diff.
pub fn pr_diff(root: &Path, number: u64) -> Result<String, GhError> {
    gh(&["pr", "diff", &number.to_string(), "--color", "never"], root, None)
}

/// What a terminal runs for "Sign in with GitHub": gh's browser sign-in.
pub fn login_command() -> Option<(std::path::PathBuf, Vec<String>)> {
    let program = cli::program()?;
    Some((program, ["auth", "login", "--web", "--git-protocol", "https"].map(str::to_owned).to_vec()))
}

/// Start installing gh, signing in, or publishing from a project terminal.
/// These operations can prompt and must not go through the quiet CLI runner.
pub(crate) fn connect_github(deps: &crate::panes::PaneDeps, status: &board::GhStatus, window: &mut Window, cx: &mut App) {
    const GH: dove_os::open::Package = dove_os::open::Package {
        name: "GitHub CLI",
        winget: "GitHub.cli",
        brew: "gh",
        apt: "gh",
        dnf: "gh",
        pacman: "github-cli",
        zypper: "gh",
    };
    let (program, args): (PathBuf, Vec<String>) = match status {
        board::GhStatus::Missing => match dove_os::open::install_command(&GH, false) {
            Some(install) => (install.program, install.args),
            None => {
                cx.open_url("https://github.com/cli/cli#installation");
                return;
            }
        },
        board::GhStatus::SignedOut => {
            let program = dove_os::paths::find_program("gh").map(|_| "gh".into()).or_else(cli::program);
            (program.unwrap_or_else(|| "gh".into()), vec!["auth".into(), "login".into()])
        }
        board::GhStatus::Ready { .. } => ("gh".into(), vec!["repo".into(), "create".into()]),
    };
    let workspace = deps.workspace.clone();
    let command = dove_build::RunCommand { program, args, cwd: deps.project.read(cx).root().to_path_buf() };
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| workspace.type_in_new_terminal(&command, window, cx));
    });
}

fn pr_query() -> String {
    format!(
        "query($owner:String!,$name:String!,$number:Int!){{viewer{{login}} repository(owner:$owner,name:$name){{pullRequest(number:$number){{\
         id {PR_FIELDS} baseRefOid headRefOid files(first:100){{nodes{{path additions deletions changeType}}}} \
         reviewThreads(first:100){{nodes{{id path line originalLine diffSide isResolved isOutdated \
         comments(first:100){{nodes{{id author{{login}} body createdAt state}}}}}}}}}}}}}}"
    )
}

/// Pull request `number` of the repository in `root`, with its files and
/// review threads.
pub fn pr(root: &Path, number: u64) -> Result<PrDetail, GhError> {
    let (owner, name) = repo(root)?;
    let json = graphql(root, &pr_query(), json!({ "owner": owner, "name": name, "number": number }))?;
    let seen = local::dir(root).and_then(|dir| local::seen(&dir).get(&number).copied());
    parse::pr(&json, seen)
}

/// Answer review thread `thread_id`; the comment posted.
pub fn reply(root: &Path, thread_id: &str, body: &str) -> Result<Comment, GhError> {
    const QUERY: &str = "mutation($thread:ID!,$body:String!){addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$thread,body:$body}){comment{id author{login} body createdAt}}}";
    let json = graphql(root, QUERY, json!({ "thread": thread_id, "body": body }))?;
    parse::reply(&json)
}

/// Resolve review thread `thread_id`, or unresolve it.
pub fn set_resolved(root: &Path, thread_id: &str, resolved: bool) -> Result<(), GhError> {
    let query = if resolved {
        "mutation($thread:ID!){resolveReviewThread(input:{threadId:$thread}){thread{isResolved}}}"
    } else {
        "mutation($thread:ID!){unresolveReviewThread(input:{threadId:$thread}){thread{isResolved}}}"
    };
    parse::mutation(&graphql(root, query, json!({ "thread": thread_id }))?)
}

/// The body of `POST repos/{owner}/{repo}/pulls/{number}/reviews`: the
/// verdict, the summary and every draft as a line comment, sent as one
/// review. A comment or a request for changes needs something to say.
pub fn review_payload(event: ReviewEvent, body: &str, drafts: &[Draft]) -> Result<serde_json::Value, GhError> {
    let body = body.trim();
    if body.is_empty() && drafts.is_empty() && event != ReviewEvent::Approve {
        return Err(GhError::Other(match event {
            ReviewEvent::RequestChanges => "Say what should change: write a summary or a comment.".into(),
            _ => "Nothing to send: write a summary or a comment.".into(),
        }));
    }
    let comments: Vec<serde_json::Value> = drafts
        .iter()
        .map(|draft| json!({ "path": draft.path, "line": draft.line, "side": draft.side.api(), "body": draft.body }))
        .collect();
    let mut payload = json!({ "event": event.api(), "comments": comments });
    if !body.is_empty() {
        payload["body"] = json!(body);
    }
    Ok(payload)
}

/// Submit a review of PR `number`: `event`, the summary `body` and the
/// `drafts` as its line comments.
pub fn submit_review(root: &Path, number: u64, event: ReviewEvent, body: &str, drafts: &[Draft]) -> Result<(), GhError> {
    let payload = review_payload(event, body, drafts)?.to_string();
    let endpoint = format!("repos/{{owner}}/{{repo}}/pulls/{number}/reviews");
    gh(&["api", "--method", "POST", &endpoint, "--input", "-"], root, Some(&payload)).map(drop).map_err(|err| match err {
        GhError::Other(message) if message.to_ascii_lowercase().contains("pending review") => {
            GhError::Other("You have a review of this PR pending on github.com. Submit or discard it there first.".into())
        }
        err => err,
    })
}

/// Remember that PR `number` was looked at just now (its comments are read).
pub fn mark_seen(root: &Path, number: u64) {
    if let Some(dir) = local::dir(root)
        && let Err(err) = local::mark_seen(&dir, number, Utc::now())
    {
        log::warn!("pull request {number}: last seen not kept: {err}");
    }
}

/// The review comments written on PR `number` and not yet submitted.
pub fn drafts(root: &Path, number: u64) -> Vec<Draft> {
    local::dir(root).map(|dir| local::drafts(&dir, number)).unwrap_or_default()
}

/// Keep the unsent review comments of PR `number`.
pub fn save_drafts(root: &Path, number: u64, drafts: &[Draft]) -> std::io::Result<()> {
    let dir = local::dir(root).ok_or_else(|| std::io::Error::other("not a git repository"))?;
    local::save_drafts(&dir, number, drafts)
}

/// The remote that is `owner/name` on GitHub, from `git remote -v`
/// (`origin` when none says so).
pub fn remote_for(remotes: &str, owner: &str, name: &str) -> String {
    let wanted = format!("{owner}/{name}").to_ascii_lowercase();
    remotes
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?, parts.next()?))
        })
        .find(|(_, url)| {
            let url = url.to_ascii_lowercase();
            let url = url.trim_end_matches('/').trim_end_matches(".git");
            url.contains("github.com") && (url.ends_with(&format!("/{wanted}")) || url.ends_with(&format!(":{wanted}")))
        })
        .map_or_else(|| "origin".to_owned(), |(remote, _)| remote.to_owned())
}

/// The refs dove fetches PR `number` into (never a branch of the user's).
pub fn pr_refs(number: u64) -> (String, String) {
    (format!("refs/dove/pr/{number}/base"), format!("refs/dove/pr/{number}/head"))
}

/// Fetch PR `number`'s head and its base branch into dove's own refs
/// ([`pr_refs`]), leaving the checkout alone; `(merge base, head)`: the
/// commits GitHub's diff of the PR compares.
pub fn fetch(root: &Path, detail: &PrDetail) -> anyhow::Result<(String, String)> {
    use dove_git::cli::{git_checked, git_read};
    let (owner, name) = repo(root)?;
    let remote = remote_for(&git_read(root, &["remote", "-v"]).unwrap_or_default(), &owner, &name);
    let number = detail.summary.number;
    let (base_ref, head_ref) = pr_refs(number);
    let head_spec = format!("+refs/pull/{number}/head:{head_ref}");
    let base_spec = format!("+refs/heads/{}:{base_ref}", detail.summary.base);
    git_checked(root, &["fetch", "--no-tags", "--quiet", &remote, &head_spec, &base_spec])?;
    let head = git_read(root, &["rev-parse", &head_ref])?.trim().to_owned();
    let base = git_read(root, &["merge-base", &base_ref, &head_ref])?.trim().to_owned();
    Ok((base, head))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn errors_are_explained() {
        assert_eq!(GhError::classify("no git remotes found"), GhError::NoRemote);
        assert_eq!(
            GhError::classify("none of the git remotes configured for this repository point to a known GitHub host"),
            GhError::NoRemote
        );
        assert_eq!(
            GhError::classify("failed to run git: fatal: not a git repository (or any of the parent directories): .git"),
            GhError::NoRemote
        );
        assert_eq!(GhError::classify("{\"message\":\"Bad credentials\"}\ngh: Bad credentials (HTTP 401)"), GhError::SignedOut);
        assert_eq!(GhError::classify("You are not logged into any GitHub hosts. To log in, run: gh auth login"), GhError::SignedOut);
        assert_eq!(GhError::classify("gh: To use GitHub CLI in automation, set the GH_TOKEN environment variable."), GhError::SignedOut);
        assert_eq!(GhError::classify("gh: API rate limit exceeded for user ID 1. (HTTP 403)"), GhError::RateLimited);
        assert_eq!(GhError::classify("gh: You have exceeded a secondary rate limit."), GhError::RateLimited);
        assert_eq!(GhError::classify("progress\ngh: Not Found (HTTP 404)\n"), GhError::Other("Not Found (HTTP 404)".into()));
        assert!(GhError::Missing.to_string().contains("not installed"));
        assert!(GhError::SignedOut.to_string().contains("gh auth login"));
    }

    #[test]
    fn review_payload_carries_the_verdict_summary_and_drafts() {
        let drafts = [
            Draft { path: "server/discount.js".into(), line: 6, side: Side::Right, body: "Round once, in cents.".into() },
            Draft { path: "app.js".into(), line: 2, side: Side::Left, body: "Still used?".into() },
        ];
        let payload = review_payload(ReviewEvent::Comment, "  Looks good once the cap is in.\n", &drafts).unwrap();
        assert_eq!(
            payload,
            json!({
                "event": "COMMENT",
                "body": "Looks good once the cap is in.",
                "comments": [
                    { "path": "server/discount.js", "line": 6, "side": "RIGHT", "body": "Round once, in cents." },
                    { "path": "app.js", "line": 2, "side": "LEFT", "body": "Still used?" },
                ],
            })
        );
        // An approval may say nothing; it then sends no body at all.
        assert_eq!(review_payload(ReviewEvent::Approve, " ", &[]).unwrap(), json!({ "event": "APPROVE", "comments": [] }));
        // Comments alone are enough for a comment review.
        assert!(review_payload(ReviewEvent::Comment, "", &drafts[..1]).unwrap().get("body").is_none());
        assert!(review_payload(ReviewEvent::Comment, "", &[]).is_err());
        assert!(review_payload(ReviewEvent::RequestChanges, "", &[]).is_err());
    }

    #[test]
    fn the_remote_is_the_one_on_github() {
        let remotes = "fork\thttps://github.com/me/dove.git (fetch)\nfork\thttps://github.com/me/dove.git (push)\n\
                       upstream\tgit@github.com:DoveIDE/Dove.git (fetch)\nupstream\tgit@github.com:DoveIDE/Dove.git (push)\n";
        assert_eq!(remote_for(remotes, "doveide", "dove"), "upstream");
        assert_eq!(remote_for(remotes, "me", "dove"), "fork");
        assert_eq!(remote_for("", "me", "dove"), "origin");
        assert_eq!(remote_for("x\thttps://github.com/me/dovex (fetch)", "me", "dove"), "origin");
    }
}
