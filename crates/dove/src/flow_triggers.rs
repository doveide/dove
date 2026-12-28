//! Flock flows on the app's side (flow-design.md §3.10).
//!
//! [`FlowLibrary`] is the user's saved flows and `flows/index.json`, read off
//! the UI thread and kept for the "+" menu's Flow row and the triggers. It
//! is read again at launch, after Settings › Models & roles changes a flow
//! or a mapping, after the flow editor saves ([`FlowLibrary::refresh`]), and
//! every minute.
//!
//! [`Triggers`] fires a flow's trigger nodes (On PR comment, On file save,
//! On schedule, On merge, On issue, On PR) **only while dove runs with the
//! project open** (no catch-up for what happened while it was closed). The
//! flows armed for an open project are the one it resolves to
//! (`FlowStore::resolve`) and, once the user said yes for the project
//! (`crate::pages::flows::project_trust`), every flow of its own
//! (`.dove/flows`, each firing runs the project's file):
//!
//! - **file save**: a saved file of the project whose path (relative, `/`)
//!   matches the node's glob, after its debounce (saves in between join);
//! - **schedule**: a background timer to the next time ([`next_fire`]);
//! - **PR comment**: every two minutes, the project's open pull requests
//!   (yours and those waiting on your review) that changed are read with
//!   `gh`; review comments written since the trigger was armed that pass its
//!   filter fire it, one firing per comment;
//! - **merge, issue, PR**: every two minutes, `gh` lists the pull requests
//!   merged, the issues opened or the pull requests opened since the
//!   trigger was armed ([`fresh`]); each one that passes the node's branch
//!   or label fires it once.
//!
//! A firing starts a headless Flock session on that flow (listed in the
//! agents popover and manager), or reuses the one this trigger started, and
//! sends `Command::Fire` (the runtime queues it behind a running run). A
//! toast says so and offers Open. A flow someone else made (it has an
//! `origin`) asks once before its first run (`crate::pages::flows::first_run`).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Datelike as _, Local, NaiveDateTime, NaiveTime, Timelike as _, Utc, Weekday};
use dove_agents::{FlowChoice, TriggerPayload};
use dove_flow::{
    BUILTIN_ID, OFF_ID,
    model::{Flow, FlowId, NodeId, NodeKind, PrCommentFilter, Schedule},
    store::{FlowStore, Index},
};
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentStore, FlowView},
    github,
};

/// How often the library and the armed triggers are read again (new
/// projects opened, a flow edited outside dove).
const REARM_EVERY: Duration = Duration::from_secs(60);
/// How often a PR comment trigger asks GitHub.
const PR_POLL: Duration = Duration::from_secs(120);

/// [`PR_POLL`], or under automation (`DOVE_AUTOMATION=1`) what
/// `DOVE_FLOW_PR_POLL_MS` says, so a test needn't wait two minutes.
fn pr_poll() -> Duration {
    let automation = std::env::var_os("DOVE_AUTOMATION").is_some_and(|value| value == "1");
    std::env::var("DOVE_FLOW_PR_POLL_MS").ok().filter(|_| automation).and_then(|ms| ms.parse().ok()).map_or(PR_POLL, Duration::from_millis)
}

/// One saved flow, as the Flow row's menu and the triggers need it.
#[derive(Clone, Debug)]
pub struct LibraryFlow {
    pub id: FlowId,
    pub name: String,
    /// Structural errors: it can't run.
    pub errors: usize,
    /// `None` when its file doesn't open.
    pub flow: Option<Arc<Flow>>,
    /// A chat can run it (it has an On prompt; `validate::chat_problem`).
    pub chat: bool,
}

struct GlobalLibrary(Entity<FlowLibrary>);

impl Global for GlobalLibrary {}

/// The user's saved flows and their mapping (`flows/`, `flows/index.json`),
/// and each open project's own flows (`.dove/flows`, named by their
/// `project:<slug>` reference).
pub struct FlowLibrary {
    flows: Vec<LibraryFlow>,
    own: HashMap<PathBuf, Vec<LibraryFlow>>,
    index: Index,
    /// Bumped whenever [`Self::set_index_global`] writes a new index so an
    /// in-flight background `refresh` cannot revert `index` to stale disk data.
    index_gen: u64,
    loaded: bool,
    task: Option<Task<()>>,
    /// A refresh was asked for while one ran.
    again: bool,
}

/// One flow of the library as the picker needs it, from what the store says.
fn library_flow(id: FlowId, name: String, errors: usize, flow: Option<Arc<Flow>>) -> LibraryFlow {
    LibraryFlow {
        name: if name.is_empty() { id.to_string() } else { name },
        errors,
        chat: flow.as_ref().is_some_and(|flow| dove_flow::validate::chat_problem(flow).is_none()),
        flow,
        id,
    }
}

/// Whether two reads of the library differ in what the menus, triggers and
/// Versions show (a pull can change a flow without bumping its `rev`).
fn differ(old: &[LibraryFlow], new: &[LibraryFlow]) -> bool {
    old.len() != new.len()
        || old
            .iter()
            .zip(new)
            .any(|(old, new)| old.id != new.id || old.name != new.name || old.errors != new.errors || old.flow != new.flow)
}

impl FlowLibrary {
    pub fn global(cx: &App) -> Option<Entity<FlowLibrary>> {
        cx.try_global::<GlobalLibrary>().map(|global| global.0.clone())
    }

    /// Read the library again (after a flow or a mapping changed).
    pub fn refresh_global(cx: &mut App) {
        if let Some(library) = Self::global(cx) {
            library.update(cx, |library, cx| library.refresh(cx));
        }
    }

    /// Replace the cached index immediately after writing `flows/index.json`
    /// so every view observing [`FlowLibrary`] reflects the change on the
    /// next frame, then trigger a background refresh.
    pub fn set_index_global(index: Index, cx: &mut App) {
        if let Some(library) = Self::global(cx) {
            library.update(cx, |library, cx| {
                library.index_gen = library.index_gen.wrapping_add(1);
                if library.index != index {
                    library.index = index;
                    library.loaded = true;
                    cx.notify();
                }
                library.refresh(cx);
            });
        }
    }

    fn new() -> Self {
        Self { flows: Vec::new(), own: HashMap::new(), index: Index::default(), index_gen: 0, loaded: false, task: None, again: false }
    }

    pub fn flows(&self) -> &[LibraryFlow] {
        &self.flows
    }

    /// The project at `root`'s own flows (open projects only).
    pub fn project_flows(&self, root: &Path) -> &[LibraryFlow] {
        self.own.get(root).map_or(&[], Vec::as_slice)
    }

    pub fn flow(&self, id: &str) -> Option<&LibraryFlow> {
        self.flows.iter().find(|flow| flow.id.as_str() == id)
    }

    pub fn index(&self) -> &Index {
        &self.index
    }

    /// The saved flow a task in `cwd` runs when none is picked: its
    /// project's mapping, else the default (`FlowStore::resolve` on the
    /// loaded index); `None` (or `BUILTIN_ID`): the built-in; `OFF_ID`: No flow.
    pub fn resolved(&self, cwd: &std::path::Path) -> Option<&FlowId> {
        self.index.projects.get(&dove_flow::project_key(cwd)).or(self.index.default.as_ref())
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.task.is_some() {
            self.again = true;
            return;
        }
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let roots = crate::projects::open_roots(cx);
        let start_gen = self.index_gen;
        let work = cx.background_executor().spawn(async move {
            let store = FlowStore::open(&agent_dir);
            let flows: Vec<LibraryFlow> = store
                .list()
                .into_iter()
                .map(|summary| {
                    let flow = store.load(&summary.id).ok().map(Arc::new);
                    library_flow(summary.id, summary.name, summary.errors, flow)
                })
                .collect();
            let own: HashMap<PathBuf, Vec<LibraryFlow>> = roots
                .into_iter()
                .map(|root| {
                    let flows = dove_flow::project::list(&root)
                        .into_iter()
                        .map(|(file, flow)| {
                            let id = dove_flow::project::reference(&file);
                            match flow {
                                Ok(flow) => {
                                    let errors = dove_flow::validate(&flow)
                                        .iter()
                                        .filter(|problem| problem.severity == dove_flow::Severity::Error)
                                        .count();
                                    library_flow(id, flow.name.clone(), errors, Some(Arc::new(flow)))
                                }
                                Err(_) => library_flow(id, String::new(), 0, None),
                            }
                        })
                        .collect();
                    (root, flows)
                })
                .collect();
            (flows, own, store.index())
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (flows, own, index) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                let fresh_index = this.index_gen == start_gen;
                let changed = !this.loaded
                    || (fresh_index && this.index != index)
                    || differ(&this.flows, &flows)
                    || this.own.len() != own.len()
                    || own.iter().any(|(root, new)| this.own.get(root).is_none_or(|old| differ(old, new)));
                this.flows = flows;
                this.own = own;
                if fresh_index {
                    this.index = index;
                }
                this.loaded = true;
                if changed {
                    cx.notify();
                }
                if std::mem::take(&mut this.again) {
                    this.refresh(cx);
                }
            });
        }));
    }
}

/// Start the library and the triggers. Call once at startup, after the
/// agent store.
pub fn init(cx: &mut App) {
    let library = cx.new(|_| FlowLibrary::new());
    cx.set_global(GlobalLibrary(library.clone()));
    let triggers = cx.new(|cx| Triggers::new(library.clone(), cx));
    cx.set_global(GlobalTriggers(triggers));
    library.update(cx, |library, cx| library.refresh(cx));
    // A teammate's flow change that came in with a pull says so.
    crate::pages::flows::pulled::init(cx);
}

/// A file of an open project was saved (the editor's save).
pub fn file_saved(path: &Path, cx: &mut App) {
    if let Some(triggers) = cx.try_global::<GlobalTriggers>().map(|global| global.0.clone()) {
        triggers.update(cx, |triggers, cx| triggers.file_saved(path, cx));
    }
}

/// Arm the open projects' triggers again now (the user changed whether a
/// project's own flows may start).
pub fn rearm(cx: &mut App) {
    if let Some(triggers) = cx.try_global::<GlobalTriggers>().map(|global| global.0.clone()) {
        triggers.update(cx, |triggers, cx| triggers.rearm(cx));
    }
}

/// Whether `flow` starts on its own: it has a trigger node that isn't off.
pub fn starts_on_its_own(flow: &Flow) -> bool {
    trigger_nodes(flow).next().is_some()
}

// Schedules.

/// "09:30" → 9:30.
fn parse_at(at: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(at.trim(), "%H:%M").ok()
}

/// When `schedule` fires next after `now` (local time): every N minutes
/// from `now`; daily at its time; weekdays (Monday to Friday) at its time.
/// `None` for a time that doesn't parse.
pub fn next_fire(schedule: &Schedule, now: NaiveDateTime) -> Option<NaiveDateTime> {
    match schedule {
        Schedule::EveryMinutes { minutes } => Some(now + chrono::Duration::minutes(i64::from((*minutes).max(1)))),
        Schedule::Daily { at } | Schedule::Weekdays { at } => {
            let at = parse_at(at)?;
            let weekdays = matches!(schedule, Schedule::Weekdays { .. });
            let mut day = now.date();
            loop {
                let candidate = day.and_time(at);
                let workday = !matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
                if candidate > now && (!weekdays || workday) {
                    return Some(candidate);
                }
                day = day.succ_opt()?;
            }
        }
    }
}

/// "every 15 min", "daily 09:00", "weekdays 09:00".
fn schedule_words(schedule: &Schedule) -> String {
    match schedule {
        Schedule::EveryMinutes { minutes } => format!("every {minutes} min"),
        Schedule::Daily { at } => format!("daily {at}"),
        Schedule::Weekdays { at } => format!("weekdays {at}"),
    }
}

// PR comments.

/// A review comment that fires a PR comment trigger.
#[derive(Clone, Debug, PartialEq)]
pub struct PrComment {
    pub pr: u64,
    pub title: String,
    pub url: String,
    pub path: String,
    pub line: Option<u32>,
    pub author: String,
    pub body: String,
    pub created: DateTime<Utc>,
    /// The thread's earlier comments, oldest first ("@ana: …").
    pub thread: Vec<String>,
}

/// `detail`'s review comments written after `since` that pass `filter`
/// (`labelled`: whether the PR carries the filter's label), oldest first.
pub fn new_comments(detail: &github::PrDetail, since: DateTime<Utc>, filter: &PrCommentFilter, labelled: bool) -> Vec<PrComment> {
    let passes = |body: &str| match filter {
        PrCommentFilter::Any => true,
        PrCommentFilter::Mentions => body.to_lowercase().contains("@flock"),
        PrCommentFilter::Label { .. } => labelled,
    };
    let mut found: Vec<PrComment> = Vec::new();
    for thread in &detail.threads {
        for (ix, comment) in thread.comments.iter().enumerate() {
            if comment.created <= since || !passes(&comment.body) {
                continue;
            }
            found.push(PrComment {
                pr: detail.summary.number,
                title: detail.summary.title.clone(),
                url: detail.summary.url.clone(),
                path: thread.path.clone(),
                line: thread.line.or(thread.original_line),
                author: comment.author.clone(),
                body: comment.body.clone(),
                created: comment.created,
                thread: thread.comments[..ix].iter().map(|earlier| format!("@{}: {}", earlier.author, earlier.body)).collect(),
            });
        }
    }
    found.sort_by_key(|comment| comment.created);
    found
}

impl PrComment {
    /// The run's work: the comment, where it is, and its thread.
    pub fn payload(&self) -> TriggerPayload {
        let place = match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        };
        let mut text = format!("PR #{} ({}) — @{} commented on {place}:\n\n{}", self.pr, self.title, self.author, self.body);
        if !self.thread.is_empty() {
            text.push_str("\n\nEarlier in the thread:\n");
            for line in &self.thread {
                text.push_str("- ");
                text.push_str(line);
                text.push('\n');
            }
        }
        text.push_str(&format!("\n{}", self.url));
        TriggerPayload {
            text,
            files: vec![PathBuf::from(&self.path)],
            data: Some(serde_json::json!({
                "pr": self.pr,
                "url": self.url,
                "comment": { "author": self.author, "path": self.path, "line": self.line, "body": self.body },
            })),
        }
    }
}

/// The open pull requests of `root` carrying `label` (`gh pr list`).
fn labelled(root: &Path, label: &str) -> Vec<u64> {
    let Ok(list) = gh_json(root, &["pr", "list", "--state", "open", "--label", label, "--json", "number"]) else { return Vec::new() };
    list.as_array().into_iter().flatten().filter_map(|pr| pr["number"].as_u64()).collect()
}

/// One poll of a PR comment trigger: the comments since `since`.
fn poll_comments(root: &Path, since: DateTime<Utc>, filter: &PrCommentFilter) -> Result<Vec<PrComment>, String> {
    let inbox = github::inbox(root).map_err(|err| err.to_string())?;
    let with_label = match filter {
        PrCommentFilter::Label { label } => Some(labelled(root, label)),
        _ => None,
    };
    let mut found = Vec::new();
    let mut seen = Vec::new();
    for summary in inbox.mine.iter().chain(&inbox.review_requested) {
        if summary.updated <= since || seen.contains(&summary.number) {
            continue;
        }
        seen.push(summary.number);
        let labelled = with_label.as_ref().is_none_or(|numbers| numbers.contains(&summary.number));
        if !labelled {
            continue;
        }
        let detail = github::pr(root, summary.number).map_err(|err| err.to_string())?;
        found.extend(new_comments(&detail, since, filter, labelled));
    }
    found.sort_by_key(|comment| comment.created);
    Ok(found)
}

// Merges, issues and pull requests.

/// What an On merge, On issue or On PR node watches on GitHub.
#[derive(Clone, Debug, PartialEq)]
pub enum Watch {
    /// Pull requests merged into `branch` (`None`: the default branch).
    Merge { branch: Option<String> },
    /// Issues opened (carrying `label`, when set).
    Issue { label: Option<String> },
    /// Pull requests opened against `branch` (`None`: any).
    PullRequest { branch: Option<String> },
}

impl Watch {
    fn of(kind: &NodeKind) -> Option<Self> {
        let named = |text: &Option<String>| text.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        match kind {
            NodeKind::OnMerge { branch } => Some(Self::Merge { branch: named(branch) }),
            NodeKind::OnIssue { label } => Some(Self::Issue { label: named(label) }),
            NodeKind::OnPullRequest { branch } => Some(Self::PullRequest { branch: named(branch) }),
            _ => None,
        }
    }
}

/// A merged or opened pull request, or an opened issue.
#[derive(Clone, Debug, PartialEq)]
pub struct GhEvent {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub body: String,
    /// When it merged (On merge) or opened.
    pub at: DateTime<Utc>,
    /// A pull request's base branch.
    pub base: String,
    pub labels: Vec<String>,
}

/// `gh`'s JSON list (`--json number,title,…`) as events, `at` read from `at_key`.
pub fn events(items: &[serde_json::Value], at_key: &str) -> Vec<GhEvent> {
    let text = |item: &serde_json::Value, key: &str| item[key].as_str().unwrap_or_default().to_owned();
    items
        .iter()
        .filter_map(|item| {
            let at = DateTime::parse_from_rfc3339(item[at_key].as_str()?).ok()?.with_timezone(&Utc);
            Some(GhEvent {
                number: item["number"].as_u64()?,
                title: text(item, "title"),
                url: text(item, "url"),
                author: item["author"]["login"].as_str().unwrap_or_default().to_owned(),
                body: text(item, "body"),
                at,
                base: text(item, "baseRefName"),
                labels: item["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|label| label["name"].as_str().map(str::to_owned))
                    .collect(),
            })
        })
        .collect()
}

/// The events after `since` that `watch` fires on, oldest first.
/// `default_branch`: the repository's, for On merge with no branch.
pub fn fresh(mut events: Vec<GhEvent>, since: DateTime<Utc>, watch: &Watch, default_branch: Option<&str>) -> Vec<GhEvent> {
    events.retain(|event| {
        event.at > since
            && match watch {
                Watch::Merge { branch } => branch.as_deref().or(default_branch).is_none_or(|branch| event.base == branch),
                Watch::PullRequest { branch } => branch.as_deref().is_none_or(|branch| event.base == branch),
                Watch::Issue { label } => {
                    label.as_deref().is_none_or(|label| event.labels.iter().any(|has| has.eq_ignore_ascii_case(label)))
                }
            }
    });
    events.sort_by_key(|event| event.at);
    events
}

impl GhEvent {
    /// What the run gets ({pr} or {issue} for its templates), and the toast's words.
    pub fn payload(&self, watch: &Watch) -> (TriggerPayload, String) {
        let (head, data, what) = match watch {
            Watch::Merge { .. } => (
                format!("Pull request #{} merged into {}: {}", self.number, self.base, self.title),
                serde_json::json!({ "pr": self.number, "url": self.url, "branch": self.base }),
                format!("PR #{} merged", self.number),
            ),
            Watch::PullRequest { .. } => (
                format!("Pull request #{} opened against {} by @{}: {}", self.number, self.base, self.author, self.title),
                serde_json::json!({ "pr": self.number, "url": self.url, "branch": self.base }),
                format!("PR #{} opened", self.number),
            ),
            Watch::Issue { .. } => (
                format!("Issue #{} opened by @{}: {}", self.number, self.author, self.title),
                serde_json::json!({ "issue": self.number, "url": self.url, "labels": self.labels }),
                format!("issue #{} opened", self.number),
            ),
        };
        let mut text = format!("{head}\n{}", self.url);
        if !self.body.trim().is_empty() {
            text.push_str("\n\n");
            text.push_str(self.body.trim());
        }
        (TriggerPayload { text, files: Vec::new(), data: Some(data) }, what)
    }
}

/// `gh <args>` in `root`, its JSON.
fn gh_json(root: &Path, args: &[&str]) -> Result<serde_json::Value, String> {
    let out = crate::github::cli::output(args, Some(root)).map_err(|error| error.to_string())?;
    serde_json::from_str(&out).map_err(|error| error.to_string())
}

/// One poll of an On merge, On issue or On PR trigger: what's new since `since`.
fn poll_watch(root: &Path, since: DateTime<Utc>, watch: &Watch) -> Result<Vec<GhEvent>, String> {
    const FIELDS: &str = "number,title,url,author,body,baseRefName,labels,createdAt";
    let list = |args: &[&str], at_key: &str| -> Result<Vec<GhEvent>, String> {
        let value = gh_json(root, args)?;
        Ok(events(value.as_array().map_or(&[][..], Vec::as_slice), at_key))
    };
    match watch {
        Watch::Merge { branch } => {
            let fields = format!("{FIELDS},mergedAt");
            let found = list(&["pr", "list", "--state", "merged", "--limit", "30", "--json", &fields], "mergedAt")?;
            let default = match branch {
                Some(_) => None,
                None => {
                    gh_json(root, &["repo", "view", "--json", "defaultBranchRef"])?["defaultBranchRef"]["name"].as_str().map(str::to_owned)
                }
            };
            Ok(fresh(found, since, watch, default.as_deref()))
        }
        Watch::PullRequest { .. } => {
            Ok(fresh(list(&["pr", "list", "--state", "open", "--limit", "30", "--json", FIELDS], "createdAt")?, since, watch, None))
        }
        Watch::Issue { .. } => {
            let found = list(
                &["issue", "list", "--state", "open", "--limit", "30", "--json", "number,title,url,author,body,labels,createdAt"],
                "createdAt",
            )?;
            Ok(fresh(found, since, watch, None))
        }
    }
}

// The armed triggers.

struct GlobalTriggers(Entity<Triggers>);

impl Global for GlobalTriggers {}

/// Who a trigger is: its project, flow and node.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TriggerKey {
    root: PathBuf,
    flow: FlowId,
    node: NodeId,
}

enum Armed {
    FileSave {
        glob: globset::GlobMatcher,
        debounce: Duration,
        pending: Vec<PathBuf>,
        timer: Option<Task<()>>,
    },
    Schedule {
        schedule: Schedule,
        timer: Option<Task<()>>,
    },
    PrComment {
        filter: PrCommentFilter,
        since: DateTime<Utc>,
        poll: Option<Task<()>>,
    },
    /// On merge, On issue, On PR.
    Gh {
        watch: Watch,
        since: DateTime<Utc>,
        poll: Option<Task<()>>,
    },
}

struct Trigger {
    key: TriggerKey,
    /// The flow as armed (its name, its origin for the first-run question).
    flow: Arc<Flow>,
    /// The node as armed (its JSON), so an edit re-arms it.
    config: String,
    /// A project flow's file, which a firing runs (`None`: a saved flow).
    file: Option<PathBuf>,
    armed: Armed,
}

/// A cached trigger session and the flow snapshot last started or synced onto it.
struct CachedSession {
    session: WeakEntity<AgentSession>,
    synced: Arc<Flow>,
}

/// What [`Triggers::fire_session`] should do with a cached trigger session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachedSessionAction {
    /// Keep the session as-is: it already runs (or is loading) this snapshot.
    Reuse,
    /// Keep the session, calling `set_flow` first so the backend reloads the
    /// edited flow snapshot before the new run starts.
    SyncAndReuse,
    /// Detach the session (closed, exited, or switched to another flow) and
    /// start a fresh trigger session.
    Replace,
}

struct SessionFlowState<'a> {
    in_store: bool,
    is_live: bool,
    choice: Option<&'a FlowChoice>,
    pending: Option<&'a FlowChoice>,
    loaded: Option<&'a FlowView>,
}

/// Whether `a` and `b` target the same flow source (comparing file paths with
/// the platform's path rules).
fn same_choice(a: &FlowChoice, b: &FlowChoice) -> bool {
    match (a, b) {
        (FlowChoice::File(a), FlowChoice::File(b)) => dove_os::paths::same_path(a, b),
        _ => a == b,
    }
}

/// Decide whether a trigger's cached session can be reused directly, needs its
/// flow reloaded via `set_flow`, or must be detached and replaced.
fn cached_session_action(choice: &FlowChoice, target: &Flow, synced: &Flow, session: SessionFlowState<'_>) -> CachedSessionAction {
    if !session.in_store || !session.is_live {
        return CachedSessionAction::Replace;
    }
    if session.pending.is_some_and(|pending| !same_choice(pending, choice))
        || session.choice.is_some_and(|current| !same_choice(current, choice))
        || session.loaded.is_some_and(|loaded| &*loaded.id != target.id.as_str())
    {
        return CachedSessionAction::Replace;
    }
    if synced != target {
        return CachedSessionAction::SyncAndReuse;
    }
    if session.pending.is_some() {
        return CachedSessionAction::Reuse;
    }
    if session.loaded.is_some_and(|loaded| loaded.rev != target.rev || loaded.flow.as_deref() != Some(target)) {
        return CachedSessionAction::SyncAndReuse;
    }
    CachedSessionAction::Reuse
}

pub struct Triggers {
    library: Entity<FlowLibrary>,
    triggers: Vec<Trigger>,
    /// The session each trigger started, reused for its next firings while it
    /// stays live and on this trigger's flow.
    sessions: HashMap<TriggerKey, CachedSession>,
    /// Re-reads the library and re-arms every [`REARM_EVERY`].
    _tick: Task<()>,
    rearm: Option<Task<()>>,
    _subscription: Subscription,
}

/// An open project's flows that may carry triggers: the saved flow it
/// resolves to, and its own (`.dove/flows`, those that open with no errors)
/// once the user said yes for it.
struct Armable {
    root: PathBuf,
    resolved: Option<FlowId>,
    own: Vec<(PathBuf, Arc<Flow>)>,
    /// What its own files would do, when the user hasn't answered for it.
    asks: Option<crate::pages::flows::project_trust::Brings>,
}

/// The trigger nodes of a flow's top level (not turned off).
fn trigger_nodes(flow: &Flow) -> impl Iterator<Item = (&NodeId, &NodeKind)> {
    flow.graph
        .nodes
        .iter()
        .filter(|node| {
            !node.off
                && matches!(
                    node.kind,
                    NodeKind::OnPrComment { .. }
                        | NodeKind::OnFileSave { .. }
                        | NodeKind::OnSchedule { .. }
                        | NodeKind::OnMerge { .. }
                        | NodeKind::OnIssue { .. }
                        | NodeKind::OnPullRequest { .. }
                )
        })
        .map(|node| (&node.id, &node.kind))
}

/// `path` relative to `root` with `/` separators, when it is inside.
fn relative(root: &Path, path: &Path) -> Option<String> {
    if !dove_os::paths::within(root, path) {
        return None;
    }
    let root = root.to_string_lossy().replace('\\', "/");
    let path = path.to_string_lossy().replace('\\', "/");
    let rest = path.get(root.trim_end_matches('/').len()..)?.trim_start_matches('/');
    Some(rest.to_owned())
}

/// A file-save trigger's glob: `*` crosses folders, so `*.rs` matches any
/// Rust file and `src/**/*.ts` what it says.
fn compile_glob(pattern: &str) -> Option<globset::GlobMatcher> {
    globset::GlobBuilder::new(pattern.trim())
        .literal_separator(false)
        .case_insensitive(dove_os::paths::CASE_INSENSITIVE)
        .build()
        .ok()
        .map(|glob| glob.compile_matcher())
}

impl Triggers {
    fn new(library: Entity<FlowLibrary>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&library, |this, _, cx| this.rearm(cx));
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REARM_EVERY).await;
                let Ok(library) = this.read_with(cx, |this, _| this.library.clone()) else { return };
                // A refresh that changes nothing doesn't notify: re-arm for
                // projects opened or closed meanwhile.
                library.update(cx, |library, cx| library.refresh(cx));
                if this.update(cx, |this, cx| this.rearm(cx)).is_err() {
                    return;
                }
            }
        });
        Self { library, triggers: Vec::new(), sessions: HashMap::new(), _tick: tick, rearm: None, _subscription: subscription }
    }

    /// Resolve each open project's flow and read its own flows (off the UI
    /// thread: git, files), then arm their trigger nodes; keep the ones
    /// already armed as they are.
    fn rearm(&mut self, cx: &mut Context<Self>) {
        let roots = crate::projects::open_roots(cx);
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let work = cx.background_executor().spawn(async move {
            let store = FlowStore::open(&agent_dir);
            roots
                .into_iter()
                .map(|root| {
                    let own: Vec<(PathBuf, Arc<Flow>)> = dove_flow::project::list(&root)
                        .into_iter()
                        .filter_map(|(file, flow)| flow.ok().map(|flow| (file, flow)))
                        .filter(|(_, flow)| !dove_flow::validate(flow).iter().any(|problem| problem.severity == dove_flow::Severity::Error))
                        .map(|(file, flow)| (file, Arc::new(flow)))
                        .collect();
                    // Its own flows start on their own only once the user said yes.
                    let answer = dove_agent::permissions::trust::answer(&agent_dir, &root);
                    let asks = answer.is_none().then(|| {
                        let starting = own.iter().filter(|(_, flow)| starts_on_its_own(flow)).map(|(_, flow)| flow.name.clone()).collect();
                        crate::pages::flows::project_trust::brings(&root, starting)
                    });
                    let own = if answer == Some(true) { own } else { Vec::new() };
                    Armable { resolved: store.resolve(&root).0, own, root, asks }
                })
                .collect::<Vec<_>>()
        });
        self.rearm = Some(cx.spawn(async move |this, cx| {
            let armable = work.await;
            let _ = this.update(cx, |this, cx| {
                this.rearm = None;
                this.arm(armable, cx);
            });
        }));
    }

    fn arm(&mut self, armable: Vec<Armable>, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        let mut wanted: Vec<(TriggerKey, Arc<Flow>, String, NodeKind, Option<PathBuf>)> = Vec::new();
        let mut want = |root: &Path, id: FlowId, flow: &Arc<Flow>, file: Option<&Path>| {
            for (node, kind) in trigger_nodes(flow) {
                let config = serde_json::to_string(kind).unwrap_or_default();
                let key = TriggerKey { root: root.to_path_buf(), flow: id.clone(), node: node.clone() };
                wanted.push((key, flow.clone(), config, kind.clone(), file.map(Path::to_path_buf)));
            }
        };
        let mut asks = Vec::new();
        for Armable { root, resolved, own, asks: brings } in armable {
            if let Some(brings) = brings {
                asks.push((root.clone(), brings));
            }
            // The project's own flows, each run from its file.
            for (file, flow) in &own {
                want(&root, dove_flow::project::reference(file), flow, Some(file.as_path()));
            }
            // The saved flow it resolves to (a project reference is armed above).
            let Some(id) =
                resolved.filter(|id| id.as_str() != BUILTIN_ID && id.as_str() != OFF_ID && dove_flow::project::referenced(id).is_none())
            else {
                continue;
            };
            let Some(entry) = library.flow(id.as_str()) else { continue };
            let Some(flow) = entry.flow.as_ref().filter(|_| entry.errors == 0) else { continue };
            want(&root, id, flow, None);
        }
        // Keep what is armed as wanted; drop the rest (their tasks stop).
        self.triggers.retain(|trigger| {
            wanted.iter().any(|(key, _, config, _, file)| *key == trigger.key && *config == trigger.config && *file == trigger.file)
        });
        for (key, flow, config, kind, file) in wanted {
            if let Some(armed) = self.triggers.iter_mut().find(|trigger| trigger.key == key) {
                // Armed as it was; its name or the rest of the flow may have changed.
                armed.flow = flow;
                continue;
            }
            let armed = match kind {
                NodeKind::OnFileSave { pattern, debounce_ms } => {
                    let Some(glob) = compile_glob(&pattern) else { continue };
                    Armed::FileSave { glob, debounce: Duration::from_millis(u64::from(debounce_ms)), pending: Vec::new(), timer: None }
                }
                NodeKind::OnSchedule { schedule } => Armed::Schedule { schedule, timer: None },
                NodeKind::OnPrComment { filter } => Armed::PrComment { filter, since: Utc::now(), poll: None },
                kind => {
                    let Some(watch) = Watch::of(&kind) else { continue };
                    Armed::Gh { watch, since: Utc::now(), poll: None }
                }
            };
            log::info!("flow trigger armed: {} {} in {}", flow.name, key.node, key.root.display());
            self.triggers.push(Trigger { key: key.clone(), flow, config, file, armed });
            self.start(&key, cx);
        }
        self.sessions.retain(|key, _| self.triggers.iter().any(|trigger| trigger.key == *key));
        for (root, brings) in asks {
            crate::pages::flows::project_trust::offer(root, brings, cx);
        }
    }

    /// Start a schedule's timer or a PR trigger's polling.
    fn start(&mut self, key: &TriggerKey, cx: &mut Context<Self>) {
        let Some(trigger) = self.triggers.iter_mut().find(|trigger| trigger.key == *key) else { return };
        match &mut trigger.armed {
            Armed::FileSave { .. } => {}
            Armed::Schedule { schedule, timer } => {
                let now = Local::now().naive_local();
                let Some(next) = next_fire(schedule, now) else { return };
                let wait = (next - now).to_std().unwrap_or_default();
                let words = schedule_words(schedule);
                let key = key.clone();
                *timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| {
                        let text = format!("The schedule ({words}) fired at {:02}:{:02}.", next.hour(), next.minute());
                        this.fire(&key, TriggerPayload { text, files: Vec::new(), data: None }, format!("schedule, {words}"), cx);
                        this.start(&key, cx);
                    });
                }));
            }
            Armed::PrComment { filter, since, poll } => {
                let (filter, since) = (filter.clone(), *since);
                let key = key.clone();
                *poll = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(pr_poll()).await;
                    let root = key.root.clone();
                    let found = cx.background_executor().spawn(async move { poll_comments(&root, since, &filter) }).await;
                    let _ = this.update(cx, |this, cx| {
                        match found {
                            Ok(comments) => {
                                if let Some(newest) = comments.last().map(|comment| comment.created)
                                    && let Some(Trigger { armed: Armed::PrComment { since, .. }, .. }) =
                                        this.triggers.iter_mut().find(|trigger| trigger.key == key)
                                {
                                    *since = newest;
                                }
                                for comment in comments {
                                    let what = format!("PR #{} comment by @{}", comment.pr, comment.author);
                                    this.fire(&key, comment.payload(), what, cx);
                                }
                            }
                            Err(err) => log::warn!("flow trigger {}: PR comments not read: {err}", key.node),
                        }
                        this.start(&key, cx);
                    });
                }));
            }
            Armed::Gh { watch, since, poll } => {
                let (watch, since) = (watch.clone(), *since);
                let key = key.clone();
                *poll = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(pr_poll()).await;
                    let (root, polled) = (key.root.clone(), watch.clone());
                    let found = cx.background_executor().spawn(async move { poll_watch(&root, since, &polled) }).await;
                    let _ = this.update(cx, |this, cx| {
                        match found {
                            Ok(events) => {
                                if let Some(newest) = events.last().map(|event| event.at)
                                    && let Some(Trigger { armed: Armed::Gh { since, .. }, .. }) =
                                        this.triggers.iter_mut().find(|trigger| trigger.key == key)
                                {
                                    *since = newest;
                                }
                                for event in events {
                                    let (payload, what) = event.payload(&watch);
                                    this.fire(&key, payload, what, cx);
                                }
                            }
                            Err(err) => log::warn!("flow trigger {}: GitHub not read: {err}", key.node),
                        }
                        this.start(&key, cx);
                    });
                }));
            }
        }
    }

    fn file_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        if dove_flow::project::is_flow_file(path) {
            self.library.update(cx, |library, cx| library.refresh(cx));
        }
        let mut due: Vec<TriggerKey> = Vec::new();
        for trigger in &mut self.triggers {
            let Armed::FileSave { glob, pending, .. } = &mut trigger.armed else { continue };
            let Some(rel) = relative(&trigger.key.root, path) else { continue };
            if glob.is_match(&rel) {
                if !pending.iter().any(|known| known == path) {
                    pending.push(path.to_path_buf());
                }
                due.push(trigger.key.clone());
            }
        }
        for key in due {
            let Some(Trigger { armed: Armed::FileSave { debounce, timer, .. }, .. }) =
                self.triggers.iter_mut().find(|trigger| trigger.key == key)
            else {
                continue;
            };
            let debounce = *debounce;
            // Every save restarts the wait: a burst fires once.
            *timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(debounce).await;
                let _ = this.update(cx, |this, cx| {
                    let Some(Trigger { armed: Armed::FileSave { pending, timer, .. }, .. }) =
                        this.triggers.iter_mut().find(|trigger| trigger.key == key)
                    else {
                        return;
                    };
                    *timer = None;
                    let files = std::mem::take(pending);
                    if files.is_empty() {
                        return;
                    }
                    let names: Vec<String> = files.iter().filter_map(|file| relative(&key.root, file)).collect();
                    let text = format!("Saved: {}", names.join(", "));
                    let what = match names.as_slice() {
                        [one] => format!("{one} saved"),
                        many => format!("{} files saved", many.len()),
                    };
                    this.fire(&key, TriggerPayload { text, files, data: None }, what, cx);
                });
            }));
        }
    }

    /// Fire trigger `key` with `payload`; a flow someone else made asks
    /// first, the first time ([`crate::pages::flows::first_run`]).
    fn fire(&mut self, key: &TriggerKey, payload: TriggerPayload, what: String, cx: &mut Context<Self>) {
        let Some(trigger) = self.triggers.iter().find(|trigger| trigger.key == *key) else { return };
        if crate::pages::flows::first_run::asks(&trigger.flow) {
            let at = match &trigger.file {
                Some(file) => crate::pages::flows::data::FlowRef::Project(file.clone()),
                None => crate::pages::flows::data::FlowRef::User(key.flow.clone()),
            };
            let (flow, key) = (trigger.flow.clone(), key.clone());
            let triggers = cx.entity().downgrade();
            let run = Box::new(move |cx: &mut App| {
                let _ = triggers.update(cx, |triggers, cx| triggers.fire_now(&key, payload, what, cx));
            });
            crate::pages::flows::first_run::ask(flow, at, run, None, cx);
            return;
        }
        self.fire_now(key, payload, what, cx);
    }

    /// Fire trigger `key` with `payload`: the session it started before
    /// (syncing the flow when edited, or starting a fresh one if it exited or
    /// was switched to another flow), and a toast.
    fn fire_now(&mut self, key: &TriggerKey, payload: TriggerPayload, what: String, cx: &mut Context<Self>) {
        let store = AgentStore::global(cx);
        let Some((session, name)) = self.fire_session(
            key,
            payload,
            &what,
            |session, cx| store.read(cx).sessions().iter().any(|open| open == session),
            |root, choice, cx| {
                let Some(flock) = store.read(cx).startable().cloned() else {
                    log::warn!("flow trigger {}: Flock can't start", key.node);
                    return None;
                };
                Some(store.update(cx, |store, cx| store.start_with_flow(&flock, root, choice, cx)))
            },
            cx,
        ) else {
            return;
        };
        toast(format!("Flock flow ‘{name}’ started: {what}"), key.root.clone(), session, cx);
    }

    fn fire_session(
        &mut self,
        key: &TriggerKey,
        payload: TriggerPayload,
        what: &str,
        is_open: impl Fn(&Entity<AgentSession>, &App) -> bool,
        start: impl FnOnce(PathBuf, FlowChoice, &mut App) -> Option<Entity<AgentSession>>,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<AgentSession>, String)> {
        let trigger = self.triggers.iter().find(|trigger| trigger.key == *key)?;
        let flow = trigger.flow.clone();
        let choice = match &trigger.file {
            Some(file) => FlowChoice::File(file.clone()),
            None => FlowChoice::Saved(key.flow.as_str().into()),
        };
        let existing = self.sessions.get(key).and_then(|cached| {
            let session = cached.session.upgrade()?;
            let action = {
                let in_store = is_open(&session, cx);
                let read = session.read(cx);
                cached_session_action(
                    &choice,
                    &flow,
                    &cached.synced,
                    SessionFlowState {
                        in_store,
                        is_live: read.is_live(),
                        choice: read.flow_choice(),
                        pending: read.pending_flow(),
                        loaded: read.flow(),
                    },
                )
            };
            Some((session, action))
        });
        let session = match existing {
            Some((session, CachedSessionAction::Reuse)) => session,
            Some((session, CachedSessionAction::SyncAndReuse)) => {
                session.update(cx, |session, cx| session.set_flow(choice, cx));
                if let Some(cached) = self.sessions.get_mut(key) {
                    cached.synced = flow.clone();
                }
                session
            }
            Some((_, CachedSessionAction::Replace)) | None => {
                self.sessions.remove(key);
                let session = start(key.root.clone(), choice, cx)?;
                self.sessions.insert(key.clone(), CachedSession { session: session.downgrade(), synced: flow.clone() });
                session
            }
        };
        log::info!("flow trigger fired: {} {} ({what})", flow.name, key.node);
        session.update(cx, |session, cx| session.fire(key.node.as_str().into(), payload, cx));
        Some((session, flow.name.clone()))
    }
}

/// "Flock flow ‘Reviewer’ started: PR #12 comment by @ana" with Open, in
/// every window.
fn toast(text: String, root: PathBuf, session: Entity<AgentSession>, cx: &mut App) {
    for handle in cx.windows() {
        let (text, root, session) = (text.clone(), root.clone(), session.downgrade());
        let _ = handle.update(cx, |_, window, cx| {
            let note = Notification::info(text.clone())
                .content(move |_, _, cx| {
                    let (root, session) = (root.clone(), session.clone());
                    div()
                        .mt(px(6.))
                        .child(crate::kit::Btn::new("flow-trigger-open", "Open").ghost().small().on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                open(root.clone(), session.clone(), window, cx);
                                this.dismiss(window, cx);
                            },
                        )))
                        .into_any_element()
                })
                .autohide(true);
            window.push_notification(note, cx);
            if let Some(deps) = cx.try_global::<crate::panes::PaneDeps>() {
                let project = deps.project.clone();
                project.update(cx, |project, cx| project.push_notice(crate::project::NoticeLevel::Info, SharedString::from(text), cx));
            }
        });
    }
}

/// Show `root`'s project and the session's block.
fn open(root: PathBuf, session: WeakEntity<AgentSession>, window: &mut Window, cx: &mut App) {
    let Some(session) = session.upgrade() else { return };
    crate::projects::open_project(root, window, cx);
    window.defer(cx, move |window, cx| {
        if let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) {
            workspace.update(cx, |workspace, cx| workspace.open_session(session, window, cx));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use core::prelude::v1::test;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        // 2026-11-13 is a Friday.
        NaiveDate::from_ymd_opt(2026, 11, day).unwrap().and_hms_opt(hour, minute, 0).unwrap()
    }

    #[test]
    fn schedules_fire_at_their_next_time() {
        let every = Schedule::EveryMinutes { minutes: 15 };
        assert_eq!(next_fire(&every, at(13, 10, 0)), Some(at(13, 10, 15)));
        assert_eq!(next_fire(&Schedule::EveryMinutes { minutes: 0 }, at(13, 10, 0)), Some(at(13, 10, 1)), "at least a minute");
        let daily = Schedule::Daily { at: "09:30".into() };
        assert_eq!(next_fire(&daily, at(13, 9, 0)), Some(at(13, 9, 30)));
        assert_eq!(next_fire(&daily, at(13, 9, 30)), Some(at(14, 9, 30)), "not again at the same minute");
        let weekdays = Schedule::Weekdays { at: "09:00".into() };
        assert_eq!(next_fire(&weekdays, at(13, 8, 0)), Some(at(13, 9, 0)), "Friday");
        assert_eq!(next_fire(&weekdays, at(13, 10, 0)), Some(at(16, 9, 0)), "Friday after nine: Monday");
        assert_eq!(next_fire(&Schedule::Daily { at: "nine".into() }, at(13, 8, 0)), None);
        assert_eq!(schedule_words(&weekdays), "weekdays 09:00");
    }

    fn time(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    fn detail() -> github::PrDetail {
        let comment = |id: &str, author: &str, body: &str, created: &str| github::Comment {
            id: id.into(),
            author: author.into(),
            body: body.into(),
            created: time(created),
        };
        github::PrDetail {
            id: "PR_1".into(),
            login: "me".into(),
            summary: github::PrSummary {
                number: 12,
                title: "v2 auth".into(),
                author: "me".into(),
                head: "auth".into(),
                base: "main".into(),
                updated: time("2026-11-13T10:00:00Z"),
                merged: None,
                draft: false,
                review: github::ReviewState::None,
                checks: github::Checks::default(),
                comments: 3,
                unread: 1,
                url: "https://github.com/o/r/pull/12".into(),
            },
            base_sha: "a".into(),
            head_sha: "b".into(),
            files: Vec::new(),
            threads: vec![github::Thread {
                id: "T1".into(),
                path: "src/auth.rs".into(),
                line: Some(42),
                original_line: Some(40),
                side: github::Side::Right,
                resolved: false,
                outdated: false,
                comments: vec![
                    comment("c1", "ana", "Tokens expire in 15 min here?", "2026-11-13T08:00:00Z"),
                    comment("c2", "me", "Yes, v2 tokens do.", "2026-11-13T09:00:00Z"),
                    comment("c3", "ana", "@Flock please add a refresh before expiry", "2026-11-13T09:30:00Z"),
                ],
            }],
        }
    }

    #[test]
    fn new_comments_since_the_trigger_was_armed_pass_its_filter() {
        let since = time("2026-11-13T08:30:00Z");
        let any = new_comments(&detail(), since, &PrCommentFilter::Any, true);
        assert_eq!(any.iter().map(|comment| comment.author.as_str()).collect::<Vec<_>>(), ["me", "ana"]);
        let mentions = new_comments(&detail(), since, &PrCommentFilter::Mentions, true);
        assert_eq!(mentions.len(), 1);
        let comment = &mentions[0];
        assert_eq!((comment.pr, comment.line, comment.path.as_str()), (12, Some(42), "src/auth.rs"));
        assert_eq!(comment.thread, ["@ana: Tokens expire in 15 min here?", "@me: Yes, v2 tokens do."]);
        let payload = comment.payload();
        assert!(payload.text.starts_with("PR #12 (v2 auth) — @ana commented on src/auth.rs:42:\n\n@Flock please add a refresh"));
        assert!(payload.text.contains("- @me: Yes, v2 tokens do.\n"));
        assert_eq!(payload.files, [PathBuf::from("src/auth.rs")]);
        assert_eq!(payload.data.as_ref().unwrap()["pr"], 12);
        let label = PrCommentFilter::Label { label: "flock".into() };
        assert!(new_comments(&detail(), since, &label, false).is_empty());
        assert_eq!(new_comments(&detail(), since, &label, true).len(), 2);
        assert!(new_comments(&detail(), time("2026-11-13T09:30:00Z"), &PrCommentFilter::Any, true).is_empty(), "nothing new");
    }

    #[test]
    fn saved_files_match_the_glob_relative_to_the_project() {
        let root = Path::new(if dove_os::paths::DRIVES { r"C:\work\kestrel" } else { "/work/kestrel" });
        let file = root.join("src").join("net").join("auth.rs");
        assert_eq!(relative(root, &file).as_deref(), Some("src/net/auth.rs"));
        assert_eq!(relative(root, Path::new(if dove_os::paths::DRIVES { r"C:\elsewhere\a.rs" } else { "/elsewhere/a.rs" })), None);
        assert!(compile_glob("*.rs").unwrap().is_match("src/net/auth.rs"));
        assert!(compile_glob("src/**/*.rs").unwrap().is_match("src/net/auth.rs"));
        assert!(!compile_glob("docs/*.md").unwrap().is_match("src/net/auth.rs"));
    }

    fn trigger_flow(id: &str, name: &str, rev: u32, instructions: &str) -> Arc<Flow> {
        let mut flow = dove_flow::default_flow(&[], false);
        flow.id = FlowId::new(id);
        flow.name = name.into();
        flow.rev = rev;
        let trig = dove_flow::model::Node {
            id: NodeId::new("trig"),
            at: [0.0, 0.0],
            kind: NodeKind::OnFileSave { pattern: "*.rs".into(), debounce_ms: 500 },
            name: String::new(),
            color: None,
            off: false,
        };
        flow.graph.nodes.push(trig);
        if let Some(node) = flow.graph.nodes.iter_mut().find(|node| matches!(node.kind, NodeKind::TeamLead(_) | NodeKind::Agent(_))) {
            match &mut node.kind {
                NodeKind::TeamLead(agent) | NodeKind::Agent(agent) => agent.instructions = instructions.into(),
                _ => {}
            }
        }
        Arc::new(flow)
    }

    fn loaded_view(flow: &Flow) -> FlowView {
        FlowView::loaded(flow.id.as_str().into(), flow.name.clone(), flow.rev, dove_agents::ChosenBy::Chat, &dove_flow::to_json(flow))
    }

    #[test]
    fn cached_session_action_covers_sync_switch_and_liveness() {
        let v1 = trigger_flow("flow-a", "Reviewer", 1, "Check v1.");
        let v2 = trigger_flow("flow-a", "Reviewer", 2, "Check v2.");
        let v1_pulled = trigger_flow("flow-a", "Reviewer", 1, "Check pulled edit.");
        let other = trigger_flow("flow-b", "Other", 1, "Other flow.");
        let choice = FlowChoice::Saved("flow-a".into());
        let other_choice = FlowChoice::Saved("flow-b".into());
        let view_v1 = loaded_view(&v1);
        let view_other = loaded_view(&other);

        // Unchanged loaded flow: reuse directly.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState { in_store: true, is_live: true, choice: Some(&choice), pending: None, loaded: Some(&view_v1) },
            ),
            CachedSessionAction::Reuse,
        );

        // Edited downstream prompt with bumped rev: sync before firing.
        assert_eq!(
            cached_session_action(
                &choice,
                &v2,
                &v1,
                SessionFlowState { in_store: true, is_live: true, choice: Some(&choice), pending: None, loaded: Some(&view_v1) },
            ),
            CachedSessionAction::SyncAndReuse,
        );

        // Edited content at the same rev (e.g. git pull): still syncs before firing.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1_pulled,
                &v1,
                SessionFlowState { in_store: true, is_live: true, choice: Some(&choice), pending: None, loaded: Some(&view_v1) },
            ),
            CachedSessionAction::SyncAndReuse,
        );

        // Already syncing v2 while v1 is mid-run: reuse without a duplicate SetFlow.
        assert_eq!(
            cached_session_action(
                &choice,
                &v2,
                &v2,
                SessionFlowState { in_store: true, is_live: true, choice: Some(&choice), pending: Some(&choice), loaded: Some(&view_v1) },
            ),
            CachedSessionAction::Reuse,
        );

        // Startup race: synced recorded v2, pending cleared, but loaded is still v1.
        assert_eq!(
            cached_session_action(
                &choice,
                &v2,
                &v2,
                SessionFlowState { in_store: true, is_live: true, choice: Some(&choice), pending: None, loaded: Some(&view_v1) },
            ),
            CachedSessionAction::SyncAndReuse,
        );

        // User switched session to another flow (idle): detach and replace.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState { in_store: true, is_live: true, choice: Some(&other_choice), pending: None, loaded: Some(&view_other) },
            ),
            CachedSessionAction::Replace,
        );

        // User switched session to another flow mid-run (pending_flow differs): detach and replace.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState {
                    in_store: true,
                    is_live: true,
                    choice: Some(&other_choice),
                    pending: Some(&other_choice),
                    loaded: Some(&view_v1),
                },
            ),
            CachedSessionAction::Replace,
        );

        // User switched session to Default team: detach and replace.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState {
                    in_store: true,
                    is_live: true,
                    choice: Some(&FlowChoice::Builtin),
                    pending: None,
                    loaded: Some(&view_v1),
                },
            ),
            CachedSessionAction::Replace,
        );

        // Session currently loaded on another flow even with pending switch back: detach and replace.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState {
                    in_store: true,
                    is_live: true,
                    choice: Some(&choice),
                    pending: Some(&choice),
                    loaded: Some(&view_other),
                },
            ),
            CachedSessionAction::Replace,
        );

        // Exited or closed session: detach and replace.
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState { in_store: true, is_live: false, choice: Some(&choice), pending: None, loaded: Some(&view_v1) },
            ),
            CachedSessionAction::Replace,
        );
        assert_eq!(
            cached_session_action(
                &choice,
                &v1,
                &v1,
                SessionFlowState { in_store: false, is_live: true, choice: Some(&choice), pending: None, loaded: Some(&view_v1) },
            ),
            CachedSessionAction::Replace,
        );
    }

    fn drain_commands(rx: &smol::channel::Receiver<dove_agents::Command>) -> Vec<dove_agents::Command> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn feed_loaded(session: &Entity<AgentSession>, flow: &Flow, cx: &mut App) {
        crate::agents::tests::feed(
            session,
            vec![dove_agents::Event::Flow(dove_agents::FlowEvent::Loaded {
                flow: flow.id.as_str().into(),
                name: flow.name.clone(),
                rev: flow.rev,
                chosen_by: dove_agents::ChosenBy::Chat,
                file: dove_flow::to_json(flow).into(),
            })],
            cx,
        );
    }

    #[test]
    fn reused_trigger_session_syncs_edited_flows_and_detaches_when_switched() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let root = PathBuf::from("/work/kestrel");
            let v1 = trigger_flow("flow-a", "Reviewer", 1, "Review v1.");
            let v2 = trigger_flow("flow-a", "Reviewer", 2, "Review v2.");
            let choice = FlowChoice::Saved("flow-a".into());
            let key = TriggerKey { root: root.clone(), flow: FlowId::new("flow-a"), node: NodeId::new("trig") };

            let library = cx.new(|_| FlowLibrary::new());
            library.update(cx, |lib, _| {
                lib.flows = vec![library_flow(FlowId::new("flow-a"), "Reviewer".into(), 0, Some(v1.clone()))];
            });
            let triggers = cx.new(|cx| Triggers::new(library.clone(), cx));
            triggers.update(cx, |triggers, cx| {
                triggers.arm(vec![Armable { root: root.clone(), resolved: Some(FlowId::new("flow-a")), own: Vec::new(), asks: None }], cx);
            });

            let mut open: Vec<Entity<AgentSession>> = Vec::new();
            let mut started: Vec<(Entity<AgentSession>, smol::channel::Receiver<dove_agents::Command>, FlowChoice)> = Vec::new();
            let fire = |triggers: &Entity<Triggers>,
                        open: &mut Vec<Entity<AgentSession>>,
                        started: &mut Vec<(Entity<AgentSession>, smol::channel::Receiver<dove_agents::Command>, FlowChoice)>,
                        label: &str,
                        cx: &mut App| {
                let open_snapshot = open.clone();
                let mut newly_started = None;
                let fired = triggers.update(cx, |triggers, cx| {
                    triggers.fire_session(
                        &key,
                        TriggerPayload { text: label.into(), files: Vec::new(), data: None },
                        label,
                        |session, _| open_snapshot.iter().any(|known| known == session),
                        |_root, choice, cx| {
                            let (session, rx) = crate::agents::tests::live_session_with_flow(choice.clone());
                            let entity = cx.new(|_| session);
                            newly_started = Some((entity.clone(), rx, choice));
                            Some(entity)
                        },
                        cx,
                    )
                });
                if let Some((entity, rx, choice)) = newly_started {
                    open.push(entity.clone());
                    started.push((entity, rx, choice));
                }
                fired.expect("trigger fired").0
            };

            // Firing 1: starts S1 on flow-a and sends only Fire.
            let s1 = fire(&triggers, &mut open, &mut started, "save 1", cx);
            assert_eq!(started.len(), 1);
            assert_eq!(started[0].2, choice);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));
            feed_loaded(&s1, &v1, cx);

            // Firing 2 (unchanged): reuses S1 with only Fire.
            let s1_again = fire(&triggers, &mut open, &mut started, "save 2", cx);
            assert_eq!(s1_again, s1);
            assert_eq!(started.len(), 1);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));

            // Edit downstream instructions & bump rev (trigger node config unchanged), then re-arm.
            library.update(cx, |lib, _| {
                lib.flows = vec![library_flow(FlowId::new("flow-a"), "Reviewer".into(), 0, Some(v2.clone()))];
            });
            triggers.update(cx, |triggers, cx| {
                triggers.arm(vec![Armable { root: root.clone(), resolved: Some(FlowId::new("flow-a")), own: Vec::new(), asks: None }], cx);
            });

            // Firing 3: reuses S1 and sends SetFlow(flow-a) BEFORE Fire so the updated revision runs.
            let s1_sync = fire(&triggers, &mut open, &mut started, "save 3", cx);
            assert_eq!(s1_sync, s1);
            assert_eq!(started.len(), 1);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 2, "expected SetFlow followed by Fire: {cmds:?}");
            assert!(matches!(&cmds[0], dove_agents::Command::SetFlow { flow } if *flow == choice));
            assert!(matches!(&cmds[1], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));
            assert_eq!(s1.read(cx).pending_flow(), Some(&choice));

            // Firing 4 while v2 SetFlow is still pending: reuses S1 without duplicating SetFlow.
            let s1_pending = fire(&triggers, &mut open, &mut started, "save 4", cx);
            assert_eq!(s1_pending, s1);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 1, "pending sync must not emit a duplicate SetFlow: {cmds:?}");
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));

            // Once v2 loads, Firing 5 reuses S1 with only Fire.
            feed_loaded(&s1, &v2, cx);
            let s1_v2 = fire(&triggers, &mut open, &mut started, "save 5", cx);
            assert_eq!(s1_v2, s1);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));

            // User switches S1 to a different flow mid-run (pending_flow set, Loaded not yet arrived).
            let other_choice = FlowChoice::Saved("other".into());
            s1.update(cx, |session, cx| session.set_flow(other_choice.clone(), cx));
            drain_commands(&started[0].1);

            // Firing 6: must NOT touch S1; detaches S1 and spawns fresh S2 on flow-a.
            let s2 = fire(&triggers, &mut open, &mut started, "save 6", cx);
            assert_ne!(s2, s1);
            assert_eq!(started.len(), 2);
            assert!(drain_commands(&started[0].1).is_empty(), "user-switched session must not receive trigger commands");
            assert_eq!(s1.read(cx).flow_choice(), Some(&other_choice));
            let cmds = drain_commands(&started[1].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));

            // User switches S2 to Builtin while idle (Loaded arrives for Builtin).
            feed_loaded(&s2, &v2, cx);
            s2.update(cx, |session, cx| session.set_flow(FlowChoice::Builtin, cx));
            drain_commands(&started[1].1);
            let builtin = dove_flow::default_flow(&[], false);
            feed_loaded(&s2, &builtin, cx);

            // Firing 7: detaches S2 and spawns fresh S3.
            let s3 = fire(&triggers, &mut open, &mut started, "save 7", cx);
            assert_ne!(s3, s2);
            assert_eq!(started.len(), 3);
            assert!(drain_commands(&started[1].1).is_empty(), "builtin-switched session must not receive trigger commands");
            assert_eq!(s2.read(cx).flow_choice(), Some(&FlowChoice::Builtin));
            let cmds = drain_commands(&started[2].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));

            // S3 exits while still listed in open sessions: Firing 8 replaces it with fresh S4.
            crate::agents::tests::feed(&s3, vec![dove_agents::Event::Exited { code: Some(0), error: None }], cx);
            assert!(!s3.read(cx).is_live());
            let s4 = fire(&triggers, &mut open, &mut started, "save 8", cx);
            assert_ne!(s4, s3);
            assert_eq!(started.len(), 4);
            let cmds = drain_commands(&started[3].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));
        });
    }

    #[test]
    fn project_flow_trigger_reuses_and_syncs_same_rev_edits() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let root = PathBuf::from("/work/kestrel");
            let file = root.join(".dove").join("flows").join("triage.json");
            let v1 = trigger_flow("0193c2e4-0000-7000-8000-000000001234", "Triage", 1, "Triage v1.");
            let v1_pulled = trigger_flow("0193c2e4-0000-7000-8000-000000001234", "Triage", 1, "Triage pulled.");
            let choice = FlowChoice::File(file.clone());
            let key = TriggerKey { root: root.clone(), flow: dove_flow::project::reference(&file), node: NodeId::new("trig") };

            let library = cx.new(|_| FlowLibrary::new());
            let triggers = cx.new(|cx| Triggers::new(library, cx));
            triggers.update(cx, |triggers, cx| {
                triggers.arm(vec![Armable { root: root.clone(), resolved: None, own: vec![(file.clone(), v1.clone())], asks: None }], cx);
            });

            let mut open: Vec<Entity<AgentSession>> = Vec::new();
            let mut started: Vec<(Entity<AgentSession>, smol::channel::Receiver<dove_agents::Command>, FlowChoice)> = Vec::new();
            let fire = |triggers: &Entity<Triggers>,
                        open: &mut Vec<Entity<AgentSession>>,
                        started: &mut Vec<(Entity<AgentSession>, smol::channel::Receiver<dove_agents::Command>, FlowChoice)>,
                        label: &str,
                        cx: &mut App| {
                let open_snapshot = open.clone();
                let mut newly_started = None;
                let fired = triggers.update(cx, |triggers, cx| {
                    triggers.fire_session(
                        &key,
                        TriggerPayload { text: label.into(), files: Vec::new(), data: None },
                        label,
                        |session, _| open_snapshot.iter().any(|known| known == session),
                        |_root, choice, cx| {
                            let (session, rx) = crate::agents::tests::live_session_with_flow(choice.clone());
                            let entity = cx.new(|_| session);
                            newly_started = Some((entity.clone(), rx, choice));
                            Some(entity)
                        },
                        cx,
                    )
                });
                if let Some((entity, rx, choice)) = newly_started {
                    open.push(entity.clone());
                    started.push((entity, rx, choice));
                }
                fired.expect("project flow trigger fired").0
            };

            // Firing 1 starts S1 on the project file; Loaded reports the file's UUID, not `project:triage`.
            let s1 = fire(&triggers, &mut open, &mut started, "save 1", cx);
            assert_eq!(started.len(), 1);
            assert_eq!(started[0].2, choice);
            drain_commands(&started[0].1);
            feed_loaded(&s1, &v1, cx);

            // Firing 2 (unchanged) must still reuse S1 despite `key.flow` being `project:triage`.
            let s1_again = fire(&triggers, &mut open, &mut started, "save 2", cx);
            assert_eq!(s1_again, s1);
            assert_eq!(started.len(), 1);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(&cmds[0], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));

            // Re-arm with updated instructions at the same rev (git pull / external edit).
            triggers.update(cx, |triggers, cx| {
                triggers.arm(
                    vec![Armable { root: root.clone(), resolved: None, own: vec![(file.clone(), v1_pulled.clone())], asks: None }],
                    cx,
                );
            });

            // Firing 3 syncs the updated project file before firing.
            let s1_sync = fire(&triggers, &mut open, &mut started, "save 3", cx);
            assert_eq!(s1_sync, s1);
            assert_eq!(started.len(), 1);
            let cmds = drain_commands(&started[0].1);
            assert_eq!(cmds.len(), 2, "expected SetFlow followed by Fire: {cmds:?}");
            assert!(matches!(&cmds[0], dove_agents::Command::SetFlow { flow } if *flow == choice));
            assert!(matches!(&cmds[1], dove_agents::Command::Fire { trigger, .. } if &**trigger == "trig"));
        });
    }
}
