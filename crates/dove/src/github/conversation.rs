//! One pull request as its Conversation shows it (frame "Dove IDE ·
//! Changes tab · a pull request with review comments"): where its review
//! stands and who asked for what, its review threads with the code each is
//! on, its checks by name, whether it can merge, and merging it.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;

use super::{Comment, GhError, PrFile, ReviewState, gh, graphql, parse, repo};

/// Whether the pull request is open, merged or closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrState {
    #[default]
    Open,
    Merged,
    Closed,
}

/// What one reviewer last said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub author: String,
    pub verdict: Verdict,
    pub body: String,
    pub submitted: Option<DateTime<Utc>>,
}

/// A review thread with the code it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    pub path: String,
    /// The line in the current diff; `None` once the code it was on changed.
    pub line: Option<u32>,
    pub original_line: Option<u32>,
    pub resolved: bool,
    pub outdated: bool,
    /// The diff hunk GitHub shows above the first comment, ending at the
    /// commented line.
    pub hunk: String,
    pub comments: Vec<Comment>,
}

/// How a check ended (or that it hasn't).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    Passed,
    Failed,
    Pending,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    /// What it says about itself ("2 warnings").
    pub title: Option<String>,
    pub url: Option<String>,
}

/// Whether GitHub can merge it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mergeable {
    Yes,
    Conflicts,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conversation {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    /// Who `gh` is signed in as.
    pub login: String,
    pub head: String,
    /// The commit the head branch was at, as GitHub has it.
    pub head_oid: String,
    /// The head branch is a fork's, not a branch of this repository.
    pub fork: bool,
    pub base: String,
    pub draft: bool,
    pub state: PrState,
    pub review: ReviewState,
    pub merged_at: Option<DateTime<Utc>>,
    pub merge_commit: Option<String>,
    pub mergeable: Mergeable,
    pub reviews: Vec<Review>,
    /// Who was asked to review and hasn't yet.
    pub requested: Vec<String>,
    pub threads: Vec<Thread>,
    pub checks: Vec<Check>,
    /// The first 100 changed files (GitHub lists no more in one answer).
    pub files: Vec<PrFile>,
    /// How many files it changes, and lines added and removed, in all.
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
}

impl Conversation {
    /// The threads nobody resolved: the review comments to answer.
    pub fn open_threads(&self) -> impl Iterator<Item = &Thread> {
        self.threads.iter().filter(|thread| !thread.resolved)
    }

    /// The comments on threads nobody resolved.
    pub fn open_comments(&self) -> usize {
        self.open_threads().map(|thread| thread.comments.len().min(1)).sum()
    }

    /// The checks that passed, of those that ran.
    pub fn checks_passed(&self) -> (usize, usize) {
        let ran = self.checks.iter().filter(|check| check.state != CheckState::Skipped);
        let (passed, total) =
            ran.fold((0, 0), |(passed, total), check| (passed + usize::from(check.state == CheckState::Passed), total + 1));
        (passed, total)
    }

    /// The reviewer who last asked for changes, and when.
    pub fn changes_asked(&self) -> Option<&Review> {
        self.reviews.iter().filter(|review| review.verdict == Verdict::ChangesRequested).max_by_key(|review| review.submitted)
    }

    /// What stands between it and a merge, as the footer says it ("Needs
    /// lena-k's approval and a passing clippy"); `None` when it can merge.
    pub fn blockers(&self) -> Option<String> {
        if self.state != PrState::Open {
            return None;
        }
        let mut needs: Vec<String> = Vec::new();
        if self.draft {
            needs.push("to be marked ready for review".into());
        }
        let approvers: Vec<&str> = match self.review {
            ReviewState::Approved => Vec::new(),
            _ => self
                .reviews
                .iter()
                .filter(|review| review.verdict == Verdict::ChangesRequested)
                .map(|review| review.author.as_str())
                .chain(self.requested.iter().map(String::as_str))
                .collect(),
        };
        match (approvers.as_slice(), self.review) {
            ([], ReviewState::Required | ReviewState::ChangesRequested) => needs.push("an approval".into()),
            ([], _) => {}
            ([one], _) => needs.push(format!("{one}'s approval")),
            (many, _) => needs.push(format!("approvals from {}", and_list(many))),
        }
        let failed: Vec<&str> =
            self.checks.iter().filter(|check| check.state == CheckState::Failed).map(|check| check.name.as_str()).collect();
        match failed.as_slice() {
            [] => {}
            [one] => needs.push(format!("a passing {one}")),
            many => needs.push(format!("passing {}", and_list(many))),
        }
        if self.checks.iter().any(|check| check.state == CheckState::Pending) && failed.is_empty() {
            needs.push("its checks to finish".into());
        }
        if self.mergeable == Mergeable::Conflicts {
            needs.push(format!("its conflicts with {} resolved", self.base));
        }
        (!needs.is_empty()).then(|| format!("Needs {}", and_list(&needs.iter().map(String::as_str).collect::<Vec<_>>())))
    }
}

/// "a", "a and b", "a, b and c".
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The code a thread is on: the hunk's last lines, up to `lines` of them,
/// with their numbers on the new side (`None` for a removed line). The last
/// is the commented line.
pub fn snippet(hunk: &str, lines: usize) -> Vec<(Option<u32>, String)> {
    let mut rows: Vec<(Option<u32>, String)> = Vec::new();
    let mut next: Option<u32> = None;
    for line in hunk.lines() {
        if let Some(header) = line.strip_prefix("@@") {
            // "@@ -41,6 +41,8 @@ fn spawn": the new side starts at 41.
            next =
                header.split_whitespace().find_map(|part| part.strip_prefix('+')).and_then(|start| start.split(',').next()?.parse().ok());
            continue;
        }
        let Some(number) = next else { continue };
        match line.chars().next() {
            Some('-') => rows.push((None, line[1..].to_owned())),
            Some('+') | Some(' ') => {
                rows.push((Some(number), line[1..].to_owned()));
                next = Some(number + 1);
            }
            _ => {
                rows.push((Some(number), line.to_owned()));
                next = Some(number + 1);
            }
        }
    }
    let skip = rows.len().saturating_sub(lines);
    rows.split_off(skip)
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReview {
    author: Option<Login>,
    state: String,
    #[serde(default)]
    body: String,
    submitted_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawComment {
    id: String,
    author: Option<Login>,
    #[serde(default)]
    body: String,
    created_at: DateTime<Utc>,
    #[serde(default)]
    diff_hunk: String,
}

#[derive(Deserialize)]
struct Nodes<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    id: String,
    path: String,
    line: Option<u32>,
    original_line: Option<u32>,
    #[serde(default)]
    is_resolved: bool,
    #[serde(default)]
    is_outdated: bool,
    comments: Nodes<RawComment>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum RawCheck {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        name: String,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        conclusion: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        details_url: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StatusContext {
        context: String,
        #[serde(default)]
        state: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        target_url: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Rollup {
    contexts: Nodes<RawCheck>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommit {
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: RawCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    path: String,
    #[serde(default)]
    additions: u32,
    #[serde(default)]
    deletions: u32,
    #[serde(default)]
    change_type: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reviewer {
    /// A person, a bot (Copilot) or a mannequin.
    User {
        login: String,
    },
    Team {
        name: String,
    },
    /// A kind of reviewer the query reads nothing of.
    Other {},
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequest {
    requested_reviewer: Option<Reviewer>,
}

#[derive(Deserialize)]
struct Oid {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    number: u64,
    title: String,
    url: String,
    #[serde(default)]
    is_draft: bool,
    state: String,
    merged_at: Option<DateTime<Utc>>,
    merge_commit: Option<Oid>,
    author: Option<Login>,
    head_ref_name: String,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    is_cross_repository: bool,
    base_ref_name: String,
    review_decision: Option<String>,
    #[serde(default)]
    mergeable: Option<String>,
    review_requests: Nodes<ReviewRequest>,
    latest_reviews: Nodes<RawReview>,
    files: Nodes<RawFile>,
    changed_files: u32,
    additions: u32,
    deletions: u32,
    commits: Nodes<CommitNode>,
    review_threads: Nodes<RawThread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepo {
    pull_request: RawPr,
}

#[derive(Deserialize)]
struct RawData {
    viewer: Login,
    repository: RawRepo,
}

fn check(raw: RawCheck) -> Option<Check> {
    Some(match raw {
        RawCheck::CheckRun { name, status, conclusion, title, details_url } => {
            let state = match (status.as_deref(), conclusion.as_deref()) {
                (Some("COMPLETED"), Some("SUCCESS" | "NEUTRAL")) => CheckState::Passed,
                (Some("COMPLETED"), Some("SKIPPED" | "STALE")) => CheckState::Skipped,
                (Some("COMPLETED"), _) => CheckState::Failed,
                _ => CheckState::Pending,
            };
            Check { name, state, title: title.filter(|title| !title.is_empty()), url: details_url }
        }
        RawCheck::StatusContext { context, state, description, target_url } => {
            let state = match state.as_deref() {
                Some("SUCCESS") => CheckState::Passed,
                Some("FAILURE" | "ERROR") => CheckState::Failed,
                _ => CheckState::Pending,
            };
            Check { name: context, state, title: description.filter(|text| !text.is_empty()), url: target_url }
        }
        RawCheck::Other => return None,
    })
}

/// Read the answer to [`query`].
pub fn parse(json: &str) -> Result<Conversation, GhError> {
    let raw: RawData = parse::data(json)?;
    let pr = raw.repository.pull_request;
    let login = |author: Option<Login>| author.map_or_else(|| "ghost".to_owned(), |author| author.login);
    let review = match pr.review_decision.as_deref() {
        Some("APPROVED") => ReviewState::Approved,
        Some("CHANGES_REQUESTED") => ReviewState::ChangesRequested,
        Some("REVIEW_REQUIRED") => ReviewState::Required,
        _ => ReviewState::None,
    };
    let reviews = pr
        .latest_reviews
        .nodes
        .into_iter()
        .filter_map(|review| {
            let verdict = match review.state.as_str() {
                "APPROVED" => Verdict::Approved,
                "CHANGES_REQUESTED" => Verdict::ChangesRequested,
                "COMMENTED" => Verdict::Commented,
                _ => return None,
            };
            Some(Review { author: login(review.author), verdict, body: review.body.trim().to_owned(), submitted: review.submitted_at })
        })
        .collect();
    let threads = pr
        .review_threads
        .nodes
        .into_iter()
        .map(|thread| {
            let hunk = thread.comments.nodes.first().map(|comment| comment.diff_hunk.clone()).unwrap_or_default();
            Thread {
                id: thread.id,
                path: thread.path,
                line: thread.line,
                original_line: thread.original_line,
                resolved: thread.is_resolved,
                outdated: thread.is_outdated,
                hunk,
                comments: thread
                    .comments
                    .nodes
                    .into_iter()
                    .map(|comment| Comment {
                        id: comment.id,
                        author: login(comment.author),
                        body: comment.body,
                        created: comment.created_at,
                    })
                    .collect(),
            }
        })
        .collect();
    let checks = pr
        .commits
        .nodes
        .into_iter()
        .last()
        .and_then(|node| node.commit.status_check_rollup)
        .map(|rollup| rollup.contexts.nodes.into_iter().filter_map(check).collect())
        .unwrap_or_default();
    Ok(Conversation {
        number: pr.number,
        title: pr.title,
        url: pr.url,
        author: login(pr.author),
        login: raw.viewer.login,
        head: pr.head_ref_name,
        head_oid: pr.head_ref_oid,
        fork: pr.is_cross_repository,
        base: pr.base_ref_name,
        draft: pr.is_draft,
        state: match pr.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ => PrState::Open,
        },
        review,
        merged_at: pr.merged_at,
        merge_commit: pr.merge_commit.map(|oid| oid.oid),
        mergeable: match pr.mergeable.as_deref() {
            Some("MERGEABLE") => Mergeable::Yes,
            Some("CONFLICTING") => Mergeable::Conflicts,
            _ => Mergeable::Unknown,
        },
        reviews,
        requested: pr
            .review_requests
            .nodes
            .into_iter()
            .filter_map(|request| match request.requested_reviewer? {
                Reviewer::User { login } => Some(login),
                Reviewer::Team { name } => Some(name),
                Reviewer::Other {} => None,
            })
            .collect(),
        threads,
        checks,
        files: pr
            .files
            .nodes
            .into_iter()
            .map(|file| PrFile { path: file.path, additions: file.additions, deletions: file.deletions, change: file.change_type })
            .collect(),
        changed_files: pr.changed_files,
        additions: pr.additions,
        deletions: pr.deletions,
    })
}

const QUERY: &str = "query($owner:String!,$name:String!,$number:Int!){viewer{login} repository(owner:$owner,name:$name){pullRequest(number:$number){\
    number title url isDraft state mergedAt mergeCommit{oid} author{login} headRefName headRefOid isCrossRepository baseRefName reviewDecision mergeable \
    reviewRequests(first:20){nodes{requestedReviewer{...on User{login} ...on Bot{login} ...on Mannequin{login} ...on Team{name}}}} \
    latestReviews(first:20){nodes{author{login} state body submittedAt}} \
    files(first:100){nodes{path additions deletions changeType}} changedFiles additions deletions \
    commits(last:1){nodes{commit{statusCheckRollup{contexts(first:100){nodes{__typename \
    ...on CheckRun{name status conclusion title detailsUrl} ...on StatusContext{context state description targetUrl}}}}}}} \
    reviewThreads(first:100){nodes{id path line originalLine isResolved isOutdated \
    comments(first:100){nodes{id author{login} body createdAt diffHunk}}}}}}}";

/// Pull request `number` of the repository in `root`, as its Conversation
/// shows it.
pub fn read(root: &Path, number: u64) -> Result<Conversation, GhError> {
    let (owner, name) = repo(root)?;
    parse(&graphql(root, QUERY, json!({ "owner": owner, "name": name, "number": number }))?)
}

/// How to merge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeHow {
    #[default]
    Squash,
    Merge,
    Rebase,
}

impl MergeHow {
    fn flag(self) -> &'static str {
        match self {
            Self::Squash => "--squash",
            Self::Merge => "--merge",
            Self::Rebase => "--rebase",
        }
    }
}

/// Merge pull request `number` on GitHub.
pub fn merge(root: &Path, number: u64, how: MergeHow) -> Result<(), GhError> {
    gh(&["pr", "merge", &number.to_string(), how.flag()], root, None).map(drop)
}

/// Open a pull request for `head` into `base`; its number.
pub fn create(root: &Path, head: &str, base: &str, title: &str, body: &str, draft: bool, reviewers: &[String]) -> Result<u64, GhError> {
    let mut args = vec!["pr", "create", "--head", head, "--base", base, "--title", title, "--body", body];
    if draft {
        args.push("--draft");
    }
    for reviewer in reviewers {
        args.extend(["--reviewer", reviewer.as_str()]);
    }
    let out = gh(&args, root, None)?;
    out.lines()
        .rev()
        .find_map(|line| line.trim().rsplit('/').next()?.parse().ok())
        .ok_or_else(|| GhError::Other("gh pr create printed no pull request".into()))
}

/// Who can be asked to review in the repository of `root` (logins).
pub fn collaborators(root: &Path) -> Result<Vec<String>, GhError> {
    let json = gh(&["api", "repos/{owner}/{repo}/collaborators", "--jq", ".[].login"], root, None)?;
    Ok(json.lines().map(str::trim).filter(|login| !login.is_empty()).map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer() -> String {
        json!({"data": {"viewer": {"login": "sam"}, "repository": {"pullRequest": {
            "number": 44, "title": "Make the gutter debounce configurable", "url": "https://github.com/doveide/dove/pull/44",
            "isDraft": false, "state": "OPEN", "mergedAt": null, "mergeCommit": null, "author": {"login": "sam"},
            "headRefName": "feat/gutter-debounce", "baseRefName": "main", "reviewDecision": "CHANGES_REQUESTED", "mergeable": "MERGEABLE",
            "reviewRequests": {"nodes": []},
            "latestReviews": {"nodes": [{"author": {"login": "lena-k"}, "state": "CHANGES_REQUESTED", "body": "Nice. A few things before merge.", "submittedAt": "2026-12-07T10:00:00Z"}]},
            "files": {"nodes": [{"path": "crates/dove-git/src/gutter.rs", "additions": 26, "deletions": 7, "changeType": "MODIFIED"}]},
            "changedFiles": 140, "additions": 900, "deletions": 70,
            "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": [
                {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS", "title": null, "detailsUrl": "https://x/1"},
                {"__typename": "CheckRun", "name": "clippy", "status": "COMPLETED", "conclusion": "FAILURE", "title": "2 warnings", "detailsUrl": "https://x/2"},
                {"__typename": "StatusContext", "context": "fmt", "state": "SUCCESS", "description": "", "targetUrl": null}
            ]}}}}]},
            "reviewThreads": {"nodes": [
                {"id": "T1", "path": "crates/dove-git/src/gutter.rs", "line": 48, "originalLine": 48, "isResolved": false, "isOutdated": false,
                 "comments": {"nodes": [{"id": "C1", "author": {"login": "lena-k"}, "body": "4× feels arbitrary.", "createdAt": "2026-12-07T10:00:00Z",
                   "diffHunk": "@@ -45,3 +45,4 @@ impl GutterWatcher {\n         let task = cx.spawn(async move |cx| {\n             loop {\n+                if cx.is_hidden() {\n+                    edits.settled(debounce * 4).await;"}]}},
                {"id": "T2", "path": "CHANGELOG.md", "line": 3, "originalLine": 3, "isResolved": true, "isOutdated": false,
                 "comments": {"nodes": [{"id": "C2", "author": {"login": "lena-k"}, "body": "Mention it.", "createdAt": "2026-12-07T10:00:00Z", "diffHunk": "@@ -1,2 +1,3 @@\n # Changes\n+x"}]}}
            ]}
        }}}})
        .to_string()
    }

    #[test]
    fn a_conversation_reads_reviews_threads_and_checks() {
        let conversation = parse(&answer()).unwrap();
        assert_eq!((conversation.number, conversation.login.as_str(), conversation.review), (44, "sam", ReviewState::ChangesRequested));
        assert_eq!(conversation.changes_asked().map(|review| review.author.as_str()), Some("lena-k"));
        assert_eq!(conversation.open_threads().count(), 1);
        assert_eq!(conversation.threads[0].comments[0].body, "4× feels arbitrary.");
        assert_eq!(conversation.checks_passed(), (2, 3));
        assert_eq!(conversation.checks[1].title.as_deref(), Some("2 warnings"));
        assert_eq!(conversation.blockers().as_deref(), Some("Needs lena-k's approval and a passing clippy"));
        // GitHub lists 100 files at most; the count is the pull request's.
        assert_eq!((conversation.files.len(), conversation.changed_files), (1, 140));
    }

    #[test]
    fn a_snippet_ends_at_the_commented_line_with_new_side_numbers() {
        let conversation = parse(&answer()).unwrap();
        let rows = snippet(&conversation.threads[0].hunk, 2);
        assert_eq!(rows.iter().map(|(number, _)| *number).collect::<Vec<_>>(), [Some(47), Some(48)]);
        assert_eq!(rows[1].1.trim(), "edits.settled(debounce * 4).await;");
        let removed = snippet("@@ -10,2 +10,1 @@\n-old\n+new", 2);
        assert_eq!(removed, [(None, "old".to_owned()), (Some(10), "new".to_owned())]);
    }

    #[test]
    fn an_approved_pr_with_green_checks_can_merge() {
        let mut conversation = parse(&answer()).unwrap();
        conversation.review = ReviewState::Approved;
        conversation.checks.retain(|check| check.state == CheckState::Passed);
        assert_eq!(conversation.blockers(), None);
        conversation.mergeable = Mergeable::Conflicts;
        assert_eq!(conversation.blockers().as_deref(), Some("Needs its conflicts with main resolved"));
    }

    #[test]
    fn a_bot_or_an_unknown_kind_of_reviewer_still_reads() {
        let json = answer().replace(
            r#""reviewRequests":{"nodes":[]}"#,
            r#""reviewRequests":{"nodes":[{"requestedReviewer":{"login":"Copilot"}},{"requestedReviewer":{"name":"core"}},{"requestedReviewer":{}},{"requestedReviewer":null}]}"#,
        );
        assert_ne!(json, answer(), "the requests were put in");
        assert_eq!(parse(&json).unwrap().requested, ["Copilot", "core"]);
    }
}
