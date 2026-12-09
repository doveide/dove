//! What `gh api graphql` answers, turned into the module's types. Kept
//! apart from the calls so they are tested on recorded answers.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{Checks, Comment, GhError, Inbox, PrDetail, PrFile, PrSummary, ReviewState, Side, Thread};

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum RawCheck {
    CheckRun {
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        conclusion: Option<String>,
    },
    StatusContext {
        #[serde(default)]
        state: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Nodes<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Counted<T> {
    #[serde(default)]
    total_count: u32,
    #[serde(default = "Vec::new")]
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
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
struct Stamp {
    created_at: DateTime<Utc>,
    author: Option<Login>,
}

#[derive(Deserialize)]
struct StampThread {
    comments: Counted<Stamp>,
}

/// The fields every pull request is asked for (the `pr` fragment).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    number: u64,
    title: String,
    #[serde(default)]
    is_draft: bool,
    updated_at: DateTime<Utc>,
    #[serde(default)]
    merged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    url: String,
    author: Option<Login>,
    head_ref_name: String,
    base_ref_name: String,
    review_decision: Option<String>,
    commits: Nodes<CommitNode>,
    comments: Counted<Stamp>,
}

/// One search's nodes: pull requests, or `{}` for anything else it found.
#[derive(Deserialize)]
#[serde(untagged)]
enum SearchNode {
    Pr(Box<InboxPr>),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxPr {
    #[serde(flatten)]
    pr: RawPr,
    review_threads: Nodes<StampThread>,
}

#[derive(Deserialize)]
struct RawInbox {
    viewer: Login,
    requested: Nodes<SearchNode>,
    mine: Nodes<SearchNode>,
    merged: Nodes<SearchNode>,
}

#[derive(Deserialize)]
struct Response<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<RawError>,
}

#[derive(Deserialize)]
struct RawError {
    #[serde(default)]
    message: String,
}

/// The `data` of a GraphQL answer, or its first error.
pub(super) fn data<T: for<'de> Deserialize<'de>>(json: &str) -> Result<T, GhError> {
    let response: Response<T> =
        serde_json::from_str(json).map_err(|err| GhError::Other(format!("GitHub's answer was not understood: {err}")))?;
    match (response.data, response.errors.into_iter().next()) {
        (_, Some(error)) => Err(GhError::classify(&error.message)),
        (Some(data), None) => Ok(data),
        (None, None) => Err(GhError::Other("GitHub answered with nothing".into())),
    }
}

/// Where a PR's checks stand, from its last commit's rollup.
fn checks(commits: &Nodes<CommitNode>) -> Checks {
    let mut checks = Checks::default();
    let Some(rollup) = commits.nodes.last().and_then(|node| node.commit.status_check_rollup.as_ref()) else {
        return checks;
    };
    for check in &rollup.contexts.nodes {
        let (status, conclusion) = match check {
            RawCheck::CheckRun { status, conclusion } => (status.as_deref(), conclusion.as_deref()),
            RawCheck::StatusContext { state } => (None, state.as_deref()),
            RawCheck::Other => continue,
        };
        checks.total += 1;
        if status.is_some_and(|status| status != "COMPLETED") {
            checks.pending += 1;
            continue;
        }
        match conclusion.unwrap_or("") {
            "SUCCESS" | "SKIPPED" | "NEUTRAL" => checks.passed += 1,
            "" | "PENDING" | "EXPECTED" | "QUEUED" | "IN_PROGRESS" | "WAITING" => checks.pending += 1,
            _ => checks.failed += 1,
        }
    }
    checks
}

fn review_state(decision: Option<&str>) -> ReviewState {
    match decision.unwrap_or("") {
        "APPROVED" => ReviewState::Approved,
        "CHANGES_REQUESTED" => ReviewState::ChangesRequested,
        "REVIEW_REQUIRED" => ReviewState::Required,
        _ => ReviewState::None,
    }
}

/// Comments by someone other than `login` written after `seen` (all of
/// theirs when the PR was never seen).
pub fn unread<'a>(stamps: impl IntoIterator<Item = (DateTime<Utc>, Option<&'a str>)>, login: &str, seen: Option<DateTime<Utc>>) -> u32 {
    stamps
        .into_iter()
        .filter(|(created, author)| {
            !author.is_some_and(|author| author.eq_ignore_ascii_case(login)) && seen.is_none_or(|seen| *created > seen)
        })
        .count() as u32
}

/// How many of `total` comments are by someone other than `login`: the
/// row's "3 comments" are the reviewers' to answer, not yours. Only the
/// newest are fetched with their authors, so yours further back count.
fn by_others(total: u32, stamps: &[Stamp], login: &str) -> u32 {
    let mine =
        stamps.iter().filter(|stamp| stamp.author.as_ref().is_some_and(|author| author.login.eq_ignore_ascii_case(login))).count() as u32;
    total.saturating_sub(mine)
}

fn summary(pr: RawPr, threads: &[StampThread], login: &str, seen: &dyn Fn(u64) -> Option<DateTime<Utc>>) -> PrSummary {
    let stamps = pr
        .comments
        .nodes
        .iter()
        .chain(threads.iter().flat_map(|thread| &thread.comments.nodes))
        .map(|stamp| (stamp.created_at, stamp.author.as_ref().map(|author| author.login.as_str())));
    let unread = unread(stamps, login, seen(pr.number));
    let comments = by_others(pr.comments.total_count, &pr.comments.nodes, login)
        + threads.iter().map(|thread| by_others(thread.comments.total_count, &thread.comments.nodes, login)).sum::<u32>();
    PrSummary {
        number: pr.number,
        title: pr.title,
        author: pr.author.map(|author| author.login).unwrap_or_else(|| "ghost".into()),
        head: pr.head_ref_name,
        base: pr.base_ref_name,
        updated: pr.updated_at,
        merged: pr.merged_at,
        draft: pr.is_draft,
        review: review_state(pr.review_decision.as_deref()),
        checks: checks(&pr.commits),
        comments,
        unread,
        url: pr.url,
    }
}

/// The inbox query's answer; `seen` is when each PR was last looked at.
pub fn inbox(json: &str, repo: &str, seen: &dyn Fn(u64) -> Option<DateTime<Utc>>) -> Result<Inbox, GhError> {
    let raw: RawInbox = data(json)?;
    let login = raw.viewer.login;
    let section = |nodes: Vec<SearchNode>| -> Vec<PrSummary> {
        nodes
            .into_iter()
            .filter_map(|node| match node {
                SearchNode::Pr(pr) => {
                    let InboxPr { pr, review_threads } = *pr;
                    Some(summary(pr, &review_threads.nodes, &login, seen))
                }
                SearchNode::Other(_) => None,
            })
            .collect()
    };
    let mut review_requested = section(raw.requested.nodes);
    // Asked of you: that is the state worth showing, whatever others said.
    for pr in &mut review_requested {
        if matches!(pr.review, ReviewState::None | ReviewState::Required) {
            pr.review = ReviewState::Requested;
        }
    }
    let mine = section(raw.mine.nodes);
    let merged = section(raw.merged.nodes);
    Ok(Inbox { login, repo: repo.to_owned(), review_requested, mine, merged })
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
    state: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    id: String,
    path: String,
    line: Option<u32>,
    original_line: Option<u32>,
    #[serde(default)]
    diff_side: Option<String>,
    #[serde(default)]
    is_resolved: bool,
    #[serde(default)]
    is_outdated: bool,
    comments: Nodes<RawComment>,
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
#[serde(rename_all = "camelCase")]
struct DetailPr {
    id: String,
    #[serde(flatten)]
    pr: RawPr,
    base_ref_oid: String,
    head_ref_oid: String,
    files: Option<Nodes<RawFile>>,
    review_threads: Nodes<RawThread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetailRepo {
    pull_request: Option<DetailPr>,
}

#[derive(Deserialize)]
struct RawDetail {
    viewer: Login,
    repository: Option<DetailRepo>,
}

/// The pull request query's answer.
pub fn pr(json: &str, seen: Option<DateTime<Utc>>) -> Result<PrDetail, GhError> {
    let raw: RawDetail = data(json)?;
    let login = raw.viewer.login;
    let detail =
        raw.repository.and_then(|repo| repo.pull_request).ok_or_else(|| GhError::Other("GitHub has no such pull request".into()))?;
    let threads: Vec<Thread> = detail
        .review_threads
        .nodes
        .into_iter()
        .filter_map(|thread| {
            // Comments of a review not yet submitted (made on github.com)
            // are no one else's business, and not ours to show as posted.
            let comments: Vec<Comment> = thread
                .comments
                .nodes
                .into_iter()
                .filter(|comment| comment.state.as_deref() != Some("PENDING"))
                .map(|comment| Comment {
                    id: comment.id,
                    author: comment.author.map(|author| author.login).unwrap_or_else(|| "ghost".into()),
                    body: comment.body,
                    created: comment.created_at,
                })
                .collect();
            (!comments.is_empty()).then(|| Thread {
                id: thread.id,
                path: thread.path,
                line: thread.line,
                original_line: thread.original_line,
                side: if thread.diff_side.as_deref() == Some("LEFT") { Side::Left } else { Side::Right },
                resolved: thread.is_resolved,
                outdated: thread.is_outdated,
                comments,
            })
        })
        .collect();
    let stamps = detail
        .pr
        .comments
        .nodes
        .iter()
        .map(|stamp| (stamp.created_at, stamp.author.as_ref().map(|author| author.login.as_str())))
        .collect::<Vec<_>>();
    let thread_stamps = threads.iter().flat_map(|thread| &thread.comments).map(|comment| (comment.created, Some(comment.author.as_str())));
    let unread = unread(stamps.into_iter().chain(thread_stamps), &login, seen);
    let comments = by_others(detail.pr.comments.total_count, &detail.pr.comments.nodes, &login)
        + threads.iter().flat_map(|thread| &thread.comments).filter(|comment| !comment.author.eq_ignore_ascii_case(&login)).count() as u32;
    let mut summary = summary(detail.pr, &[], &login, &|_| None);
    summary.unread = unread;
    summary.comments = comments;
    let files = detail
        .files
        .map(|files| files.nodes)
        .unwrap_or_default()
        .into_iter()
        .map(|file| PrFile { path: file.path, additions: file.additions, deletions: file.deletions, change: file.change_type })
        .collect();
    Ok(PrDetail { id: detail.id, login, summary, base_sha: detail.base_ref_oid, head_sha: detail.head_ref_oid, files, threads })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepoView {
    name_with_owner: String,
}

/// `gh repo view --json nameWithOwner`: `(owner, name)`.
pub fn repo(json: &str) -> Option<(String, String)> {
    let raw: RawRepoView = serde_json::from_str(json).ok()?;
    let (owner, name) = raw.name_with_owner.split_once('/')?;
    Some((owner.to_owned(), name.to_owned()))
}

#[derive(Deserialize)]
struct RawRepoUrl {
    url: String,
}

/// `gh repo view --json url`: the repository's web address.
pub fn repo_url(json: &str) -> Option<String> {
    let raw: RawRepoUrl = serde_json::from_str(json).ok()?;
    (!raw.url.is_empty()).then_some(raw.url)
}

/// A mutation's answer: its data, or the error it carries.
pub fn mutation(json: &str) -> Result<(), GhError> {
    data::<serde_json::Value>(json).map(drop)
}

/// Why a `gh` call failed, from its stdout (GitHub's answer: GraphQL's
/// `errors`, or REST's `errors` and `message`) or else its stderr.
pub fn failure(stdout: &str, stderr: &str) -> GhError {
    if let Ok(answer) = serde_json::from_str::<serde_json::Value>(stdout.trim()) {
        let mut said: Vec<&str> = answer
            .get("errors")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|error| error.as_str().or_else(|| error.get("message").and_then(serde_json::Value::as_str)))
            .filter(|message| !message.is_empty())
            .collect();
        if said.is_empty()
            && let Some(message) = answer.get("message").and_then(serde_json::Value::as_str)
        {
            said.push(message);
        }
        if !said.is_empty() {
            return GhError::classify(&said.join("; "));
        }
    }
    GhError::classify(&format!("{stdout}\n{stderr}"))
}

#[derive(Deserialize)]
struct ReplyComment {
    comment: RawComment,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReply {
    add_pull_request_review_thread_reply: ReplyComment,
}

/// The answer to `addPullRequestReviewThreadReply`: the comment posted.
pub fn reply(json: &str) -> Result<Comment, GhError> {
    let raw: RawReply = data(json)?;
    let comment = raw.add_pull_request_review_thread_reply.comment;
    Ok(Comment {
        id: comment.id,
        author: comment.author.map(|author| author.login).unwrap_or_else(|| "ghost".into()),
        body: comment.body,
        created: comment.created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// Trimmed from the inbox query on cli/cli (searches of 2).
    const INBOX: &str = r#"{"data":{"viewer":{"login":"whosstyler"},
      "requested":{"nodes":[
        {"number":15003,"title":"Report the active account","isDraft":false,"updatedAt":"2026-11-09T23:24:32Z","mergedAt":null,"url":"https://github.com/cli/cli/pull/15003","author":{"login":"williammartin"},"headRefName":"wm/report","baseRefName":"trunk","reviewDecision":"REVIEW_REQUIRED",
         "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
           {"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"SUCCESS"},
           {"__typename":"CheckRun","name":"label-external","status":"COMPLETED","conclusion":"SKIPPED"},
           {"__typename":"CheckRun","name":"build (windows-latest)","status":"IN_PROGRESS","conclusion":null},
           {"__typename":"StatusContext","context":"license/cla","state":"PENDING"}]}}}}]},
         "comments":{"totalCount":1,"nodes":[{"createdAt":"2026-11-09T23:21:56Z","author":{"login":"github-actions"}}]},
         "reviewThreads":{"nodes":[{"comments":{"totalCount":2,"nodes":[{"createdAt":"2026-11-09T23:24:32Z","author":{"login":"copilot-pull-request-reviewer"}},{"createdAt":"2026-11-09T23:30:00Z","author":{"login":"WhossTyler"}}]}}]}},
        {}
      ]},
      "mine":{"nodes":[
        {"number":13781,"title":"Gutter debounce per project","isDraft":true,"updatedAt":"2026-11-07T07:35:07Z","mergedAt":null,"url":"https://github.com/cli/cli/pull/13781","author":{"login":"whosstyler"},"headRefName":"feat/gutter","baseRefName":"trunk","reviewDecision":"CHANGES_REQUESTED",
         "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
           {"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"FAILURE"},
           {"__typename":"StatusContext","context":"ci","state":"SUCCESS"}]}}}}]},
         "comments":{"totalCount":3,"nodes":[{"createdAt":"2026-11-07T07:35:07Z","author":{"login":"jonas"}},{"createdAt":"2026-11-08T07:35:07Z","author":null},{"createdAt":"2026-11-06T07:35:07Z","author":{"login":"mira"}}]},
         "reviewThreads":{"nodes":[]}}
      ]},
      "merged":{"nodes":[
        {"number":15039,"title":"Bump x/sys","isDraft":false,"updatedAt":"2026-11-12T18:24:59Z","mergedAt":"2026-11-12T18:24:59Z","url":"https://github.com/cli/cli/pull/15039","author":{"login":"app/dependabot"},"headRefName":"deps","baseRefName":"trunk","reviewDecision":"APPROVED",
         "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]},
         "comments":{"totalCount":0,"nodes":[]},"reviewThreads":{"nodes":[]}}
      ]}}}"#;

    /// Trimmed from the pull request query on cli/cli#14926, with one
    /// outdated, resolved thread and one pending comment added.
    const DETAIL: &str = r#"{"data":{"viewer":{"login":"whosstyler"},"repository":{"pullRequest":{
      "id":"PR_kwDODKw3uc8AAAABMqVTew","number":14926,"title":"Explain account and Git identity selection","isDraft":true,"updatedAt":"2026-11-03T21:28:58Z","mergedAt":null,"url":"https://github.com/cli/cli/pull/14926","author":{"login":"williammartin"},
      "headRefName":"williammartin-multiaccount-draft-07-explain","baseRefName":"williammartin-multiaccount-draft-06-ssh","baseRefOid":"2203164ed0fd16789e7d9e22679cd708a70c13c2","headRefOid":"c70a8cddf12c7352e64e4a93e8155c96bee7e38e","reviewDecision":"REVIEW_REQUIRED",
      "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
        {"__typename":"CheckRun","name":"label-external","status":"COMPLETED","conclusion":"SKIPPED"},
        {"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"SUCCESS"},
        {"__typename":"CheckRun","name":"build (windows-latest)","status":"COMPLETED","conclusion":"FAILURE"}]}}}}]},
      "comments":{"totalCount":0,"nodes":[]},
      "files":{"nodes":[
        {"path":"internal/identity/account_status.go","additions":11,"deletions":0,"changeType":"MODIFIED"},
        {"path":"internal/identity/explanation.go","additions":57,"deletions":0,"changeType":"ADDED"}]},
      "reviewThreads":{"nodes":[
        {"id":"PRRT_kwDODKw3uc6zVovV","path":"pkg/cmd/auth/use/use.go","line":235,"originalLine":235,"diffSide":"RIGHT","isResolved":false,"isOutdated":false,"comments":{"nodes":[
          {"id":"PRRC_kwDODKw3uc8AAAABCd-YTA","author":{"login":"copilot-pull-request-reviewer"},"body":"Avoid inspecting the current checkout.","createdAt":"2026-11-03T21:24:55Z","state":"SUBMITTED"},
          {"id":"PRRC_2","author":{"login":"whosstyler"},"body":"Not sent yet","createdAt":"2026-11-03T22:00:00Z","state":"PENDING"}]}},
        {"id":"PRRT_old","path":"internal/identity/report.go","line":null,"originalLine":40,"diffSide":"LEFT","isResolved":true,"isOutdated":true,"comments":{"nodes":[
          {"id":"PRRC_3","author":null,"body":"Gone now.","createdAt":"2026-11-02T10:00:00Z","state":"SUBMITTED"}]}},
        {"id":"PRRT_mine","path":"a.go","line":3,"originalLine":3,"diffSide":"RIGHT","isResolved":false,"isOutdated":false,"comments":{"nodes":[
          {"id":"PRRC_4","author":{"login":"whosstyler"},"body":"Draft only","createdAt":"2026-11-03T22:00:00Z","state":"PENDING"}]}}
      ]}}}}}"#;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn inbox_sections_states_checks_and_counts() {
        let seen = |number: u64| (number == 13781).then(|| at("2026-11-07T00:00:00Z"));
        let inbox = inbox(INBOX, "cli/cli", &seen).unwrap();
        assert_eq!(inbox.login, "whosstyler");
        assert_eq!(inbox.repo, "cli/cli");
        // The search's non-PR node (`{}`) is skipped.
        assert_eq!(inbox.review_requested.len(), 1);
        let asked = &inbox.review_requested[0];
        assert_eq!(
            (asked.number, asked.author.as_str(), asked.head.as_str(), asked.base.as_str()),
            (15003, "williammartin", "wm/report", "trunk")
        );
        assert_eq!(asked.review, ReviewState::Requested);
        assert_eq!(asked.checks, Checks { passed: 2, failed: 0, pending: 2, total: 4 });
        // Comments by others only: the viewer's own reply doesn't count.
        assert_eq!(asked.comments, 2);
        // Never seen: everyone else's comments are unread; the viewer's own
        // (whatever the login's case) never are.
        assert_eq!(asked.unread, 2);

        let mine = &inbox.mine[0];
        assert!(mine.draft);
        assert_eq!(mine.review, ReviewState::ChangesRequested);
        assert_eq!(mine.checks, Checks { passed: 1, failed: 1, pending: 0, total: 2 });
        // Seen on the 7th at midnight: the comment of the 6th is read.
        assert_eq!(mine.unread, 2);
        assert_eq!(mine.comments, 3);

        let merged = &inbox.merged[0];
        assert_eq!(merged.merged, Some(at("2026-11-12T18:24:59Z")));
        assert_eq!(merged.checks, Checks::default());
        assert_eq!(merged.review, ReviewState::Approved);
    }

    #[test]
    fn unread_counts_others_after_the_last_look() {
        let stamps = [
            (at("2026-11-01T10:00:00Z"), Some("mira")),
            (at("2026-11-02T10:00:00Z"), Some("me")),
            (at("2026-11-03T10:00:00Z"), None),
            (at("2026-11-04T10:00:00Z"), Some("jonas")),
        ];
        assert_eq!(unread(stamps, "me", None), 3);
        assert_eq!(unread(stamps, "ME", Some(at("2026-11-02T12:00:00Z"))), 2);
        assert_eq!(unread(stamps, "me", Some(at("2026-11-04T10:00:00Z"))), 0);
    }

    #[test]
    fn a_reply_is_the_comment_posted() {
        let json = r#"{"data":{"addPullRequestReviewThreadReply":{"comment":{"id":"PRRC_9","author":{"login":"whosstyler"},"body":"Fixed in a91c2f4.","createdAt":"2026-11-12T10:00:00Z"}}}}"#;
        let comment = reply(json).unwrap();
        assert_eq!((comment.id.as_str(), comment.author.as_str(), comment.body.as_str()), ("PRRC_9", "whosstyler", "Fixed in a91c2f4."));
        assert_eq!(comment.created, at("2026-11-12T10:00:00Z"));
    }

    #[test]
    fn failures_say_what_github_said() {
        // REST: the errors, else the message.
        let rest = r#"{"message":"Unprocessable Entity","errors":["Line could not be resolved"],"documentation_url":"https://docs.github.com/rest","status":"422"}"#;
        assert_eq!(failure(rest, "gh: Unprocessable Entity (HTTP 422)"), GhError::Other("Line could not be resolved".into()));
        let auth = r#"{"message":"Bad credentials","documentation_url":"https://docs.github.com/rest","status":"401"}"#;
        assert_eq!(failure(auth, "gh: Bad credentials (HTTP 401)"), GhError::SignedOut);
        // GraphQL: its errors' messages.
        let graphql = r#"{"data":null,"errors":[{"type":"FORBIDDEN","message":"Resource not accessible by integration"}]}"#;
        assert_eq!(failure(graphql, "gh: Resource not accessible"), GhError::Other("Resource not accessible by integration".into()));
        // Not JSON: what gh printed.
        assert_eq!(failure("", "no git remotes found\n"), GhError::NoRemote);
    }

    #[test]
    fn detail_threads_files_and_shas() {
        let detail = pr(DETAIL, Some(at("2026-11-03T00:00:00Z"))).unwrap();
        assert_eq!(detail.id, "PR_kwDODKw3uc8AAAABMqVTew");
        assert_eq!(detail.base_sha, "2203164ed0fd16789e7d9e22679cd708a70c13c2");
        assert_eq!(detail.head_sha, "c70a8cddf12c7352e64e4a93e8155c96bee7e38e");
        assert_eq!(detail.summary.number, 14926);
        assert_eq!(detail.summary.checks, Checks { passed: 2, failed: 1, pending: 0, total: 3 });
        assert_eq!(detail.files.len(), 2);
        assert_eq!(
            (detail.files[1].path.as_str(), detail.files[1].additions, detail.files[1].change.as_str()),
            ("internal/identity/explanation.go", 57, "ADDED")
        );
        // The thread made only of a pending comment is not shown.
        assert_eq!(detail.threads.len(), 2);
        let open = &detail.threads[0];
        assert_eq!(
            (open.path.as_str(), open.line, open.side, open.resolved, open.outdated),
            ("pkg/cmd/auth/use/use.go", Some(235), Side::Right, false, false)
        );
        assert_eq!(open.comments.len(), 1, "the pending comment is dropped");
        assert_eq!(open.comments[0].author, "copilot-pull-request-reviewer");
        let old = &detail.threads[1];
        assert_eq!((old.line, old.original_line, old.side, old.resolved, old.outdated), (None, Some(40), Side::Left, true, true));
        assert_eq!(old.comments[0].author, "ghost");
        // Two posted comments, both by others; only the one after the last
        // look is unread.
        assert_eq!(detail.summary.comments, 2);
        assert_eq!(detail.summary.unread, 1);
    }

    #[test]
    fn graphql_errors_become_messages() {
        let missing = r#"{"data":{"viewer":{"login":"whosstyler"},"repository":{"pullRequest":null}},"errors":[{"type":"NOT_FOUND","path":["repository","pullRequest"],"message":"Could not resolve to a PullRequest with the number of 14900."}]}"#;
        let err = pr(missing, None).unwrap_err();
        assert_eq!(err.to_string(), "Could not resolve to a PullRequest with the number of 14900.");
        let limited = r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit already exceeded for user ID 1."}]}"#;
        assert!(matches!(mutation(limited), Err(GhError::RateLimited)));
        assert!(mutation(r#"{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}"#).is_ok());
    }

    #[test]
    fn repo_name_splits() {
        assert_eq!(repo(r#"{"nameWithOwner":"doveide/dove"}"#), Some(("doveide".into(), "dove".into())));
        assert_eq!(repo("{}"), None);
    }

    #[test]
    fn a_repository_address_is_its_hosts() {
        assert_eq!(repo_url(r#"{"url":"https://ghe.example.com/team/app"}"#).as_deref(), Some("https://ghe.example.com/team/app"));
        assert_eq!(repo_url(r#"{"url":""}"#), None);
    }
}
