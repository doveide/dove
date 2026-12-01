//! The git graph view: the commit history as a lane graph ([`history`]),
//! what is selected in it on the diff surface ([`changes`]: the working
//! tree's changes to stage, unstage and discard by change or by line, or a
//! commit's), and the checked-out branch's stack of branches ([`stack`]).
//!
//! The three panes share one [`GitGraph`] per project: what is loaded (the
//! log and its layout, the stack and its pull requests, the selected
//! commit's details), what is selected, and the git operations that change
//! the repository. Everything git does runs on the background executor;
//! the panes only read the store and draw.

pub mod changes;
pub mod history;
pub mod stack;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use dove_git::{
    graph::{self, GraphCommit, GraphRow, Pin},
    log::{self as git_log, CommitDetail, Log, LogScope},
    stack::{self as git_stack, PullRequest, Stack},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{panel_handle, register_panel},
};
use gpui_kit::*;

use crate::{
    chrome::confirm::Confirm,
    panes::PaneDeps,
    project::{NoticeLevel, Project, ProjectEvent},
    theme::Tokens,
    workspace::notify,
};

pub use changes::ChangesPanel;
pub use history::HistoryPanel;
pub use stack::StackPanel;

/// Commits read at first, and how many more each "Load more" reads.
const LOG_PAGE: usize = 2000;

actions!(
    dove_git,
    [
        /// Select the row above in the history.
        SelectPrevious,
        /// Select the row below in the history.
        SelectNext,
        /// Jump to the next commit matching the history search.
        NextMatch,
    ]
);

/// Register the panes' builders (so saved layouts restore them) and their keys.
pub fn register(cx: &mut App) {
    register_panel(cx, history::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| HistoryPanel::new(deps, window, cx)))
    });
    register_panel(cx, changes::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| ChangesPanel::new(deps, window, cx)))
    });
    register_panel(cx, stack::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| StackPanel::new(deps, window, cx)))
    });
    cx.bind_keys([
        KeyBinding::new("up", SelectPrevious, Some(history::CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(history::CONTEXT)),
        KeyBinding::new("enter", NextMatch, Some("DoveGitHistory > Input")),
    ]);
}

/// Which history the graph shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every branch, remote branch and tag.
    All,
    /// HEAD, the stack's branches and the trunk.
    Stack,
    /// The trunk alone.
    Trunk,
}

/// What the changes pane shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// The uncommitted changes.
    Worktree,
    /// A commit, by full id.
    Commit(SharedString),
}

/// Which part of the working tree the changes pane shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// Index → working tree.
    Unstaged,
    /// HEAD → index.
    Staged,
}

/// A pin's role, for its lane colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinKind {
    /// The checked-out branch's own line.
    Head,
    /// The trunk's first-parent line.
    Trunk,
}

/// The laid-out history.
pub struct History {
    pub log: Log,
    pub rows: Vec<GraphRow>,
    /// The first row is the working tree's uncommitted changes.
    pub worktree: bool,
    /// The role of each pinned lane.
    pub pins: Vec<PinKind>,
    /// The widest row's lane count.
    pub lanes: usize,
    /// Branches of the checked-out branch's stack (their pills get the
    /// stack's look).
    pub stack_branches: HashSet<String>,
    pub trunk: Option<String>,
}

impl History {
    /// The commit at `row`, None for the working-tree row.
    pub fn commit(&self, row: usize) -> Option<&git_log::CommitInfo> {
        let ix = row.checked_sub(usize::from(self.worktree))?;
        self.log.commits.get(ix)
    }

    /// The row of the commit `id`.
    pub fn row_of(&self, id: &str) -> Option<usize> {
        self.log
            .commits
            .iter()
            .position(|commit| commit.id == id)
            .map(|ix| ix + usize::from(self.worktree))
    }
}

/// Everything loaded at once in the background: the stack, the log and its
/// layout.
struct Loaded {
    history: History,
    stack: Option<Stack>,
    rebasing: bool,
}

/// The git graph's state for one project.
pub struct GitGraph {
    project: Entity<Project>,
    pub scope: Scope,
    limit: usize,
    history: Option<Arc<History>>,
    history_error: Option<SharedString>,
    loading: bool,
    load_task: Option<Task<()>>,
    /// The refs as last loaded, to notice the history moved.
    fingerprint: Option<String>,
    fingerprint_task: Option<Task<()>>,
    /// Whether the history was laid out with the working-tree row.
    laid_out_worktree: bool,
    stack: Option<Arc<Stack>>,
    pub rebasing: bool,
    prs: Arc<HashMap<String, PullRequest>>,
    /// Whether `gh` is installed and signed in (None until checked).
    pub gh: Option<bool>,
    pr_task: Option<Task<()>>,
    /// The branches whose pull requests were last asked for.
    pr_branches: Vec<String>,
    pub selection: Selection,
    /// The user picked the selection (else it follows the working tree).
    chosen: bool,
    /// The selected commit's message, author and parents.
    commit: Option<Arc<CommitDetail>>,
    commit_error: Option<SharedString>,
    commit_task: Option<Task<()>>,
    /// The label of the operation running, if one is.
    busy: Option<SharedString>,
    op_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The stores, one per project.
#[derive(Default)]
struct Graphs(HashMap<EntityId, WeakEntity<GitGraph>>);

impl Global for Graphs {}

impl GitGraph {
    /// The store for `project`, made on first use.
    pub fn for_project(project: &Entity<Project>, cx: &mut App) -> Entity<GitGraph> {
        let key = project.entity_id();
        if let Some(existing) = cx
            .try_global::<Graphs>()
            .and_then(|graphs| graphs.0.get(&key))
            .and_then(WeakEntity::upgrade)
        {
            return existing;
        }
        let project = project.clone();
        let graph = cx.new(|cx| GitGraph::new(project, cx));
        let graphs = cx.default_global::<Graphs>();
        graphs.0.retain(|_, weak| weak.upgrade().is_some());
        graphs.0.insert(key, graph.downgrade());
        graph
    }

    /// The store for `project` if one is open.
    pub fn existing(project: &Entity<Project>, cx: &App) -> Option<Entity<GitGraph>> {
        cx.try_global::<Graphs>()?
            .0
            .get(&project.entity_id())
            .and_then(WeakEntity::upgrade)
    }

    fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| match event {
            ProjectEvent::RootChanged => {
                this.history = None;
                this.stack = None;
                this.fingerprint = None;
                this.commit = None;
                this.selection = Selection::Worktree;
                this.chosen = false;
                this.reload(cx);
                cx.notify();
            }
            ProjectEvent::GitChanged => {
                this.settle_selection(cx);
                this.check_refs(cx);
            }
            ProjectEvent::Tick => this.check_refs(cx),
            ProjectEvent::FilesChanged => {}
        })];
        let mut this = Self {
            project,
            scope: Scope::All,
            limit: LOG_PAGE,
            history: None,
            history_error: None,
            loading: false,
            load_task: None,
            fingerprint: None,
            fingerprint_task: None,
            laid_out_worktree: false,
            stack: None,
            rebasing: false,
            prs: Arc::default(),
            gh: None,
            pr_task: None,
            pr_branches: Vec::new(),
            selection: Selection::Worktree,
            chosen: false,
            commit: None,
            commit_error: None,
            commit_task: None,
            busy: None,
            op_task: None,
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    // Reading.

    pub fn project(&self) -> &Entity<Project> {
        &self.project
    }

    fn root(&self, cx: &App) -> Option<PathBuf> {
        self.project.read(cx).git_root().map(PathBuf::from)
    }

    pub fn history(&self) -> Option<&Arc<History>> {
        self.history.as_ref()
    }

    pub fn history_error(&self) -> Option<&SharedString> {
        self.history_error.as_ref()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn stack(&self) -> Option<&Arc<Stack>> {
        self.stack.as_ref()
    }

    pub fn pull_requests(&self) -> &HashMap<String, PullRequest> {
        &self.prs
    }

    /// The selected commit's details, once read.
    pub fn commit(&self) -> Option<&Arc<CommitDetail>> {
        self.commit.as_ref()
    }

    /// Why the selected commit could not be read.
    pub fn commit_error(&self) -> Option<&SharedString> {
        self.commit_error.as_ref()
    }

    pub fn busy(&self) -> Option<&SharedString> {
        self.busy.as_ref()
    }

    /// The trunk's name, for labels ("main").
    pub fn trunk_name(&self) -> SharedString {
        self.stack
            .as_ref()
            .map(|stack| SharedString::from(stack.trunk.clone()))
            .or_else(|| {
                self.history
                    .as_ref()
                    .and_then(|history| history.trunk.clone())
                    .map(SharedString::from)
            })
            .unwrap_or_else(|| SharedString::new_static("main"))
    }

    /// Whether the working tree has uncommitted changes.
    fn has_changes(&self, cx: &App) -> bool {
        self.project.read(cx).git().is_some_and(|git| !git.files.is_empty())
    }

    /// Read the log and the stack again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_history(cx);
    }

    /// Show `scope` instead.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.limit = LOG_PAGE;
            self.reload_history(cx);
        }
    }

    /// Read `LOG_PAGE` more commits.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.loading && self.history.as_ref().is_some_and(|history| history.log.truncated) {
            self.limit += LOG_PAGE;
            self.reload_history(cx);
        }
    }

    fn reload_history(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root(cx) else {
            self.history = None;
            self.stack = None;
            self.loading = false;
            cx.notify();
            return;
        };
        let scope = self.scope;
        let limit = self.limit;
        let worktree = self.has_changes(cx);
        self.laid_out_worktree = worktree;
        self.loading = true;
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let fingerprint = git_log::refs_fingerprint(&root).ok();
            (load(&root, scope, limit, worktree), fingerprint)
        });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let (result, fingerprint) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                this.load_task = None;
                this.fingerprint = fingerprint;
                match result {
                    Ok(loaded) => {
                        this.history_error = None;
                        let branches: Vec<String> = loaded
                            .stack
                            .as_ref()
                            .map(|stack| stack.branches.iter().map(|branch| branch.name.clone()).collect())
                            .unwrap_or_default();
                        this.history = Some(Arc::new(loaded.history));
                        this.stack = loaded.stack.map(Arc::new);
                        this.rebasing = loaded.rebasing;
                        if branches != this.pr_branches {
                            this.pr_branches = branches;
                            this.refresh_pull_requests(cx);
                        }
                        this.settle_selection(cx);
                    }
                    Err(err) => {
                        this.history_error = Some(format!("{err:#}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Reload the history if the refs moved or the working-tree row came or
    /// went.
    fn check_refs(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.fingerprint_task.is_some() {
            return;
        }
        if self.history.is_some() && self.has_changes(cx) != self.laid_out_worktree {
            self.reload_history(cx);
            return;
        }
        let Some(root) = self.root(cx) else {
            return;
        };
        let work = cx
            .background_executor()
            .spawn(async move { (git_log::refs_fingerprint(&root).ok(), git_stack::rebase_in_progress(&root)) });
        self.fingerprint_task = Some(cx.spawn(async move |this, cx| {
            let (fingerprint, rebasing) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.fingerprint_task = None;
                if rebasing != this.rebasing {
                    this.rebasing = rebasing;
                    cx.notify();
                }
                if fingerprint.is_some() && fingerprint != this.fingerprint {
                    this.reload_history(cx);
                }
            });
        }));
    }

    /// Keep the selection valid: the working tree while it has changes
    /// (unless a commit was chosen), else HEAD's commit.
    fn settle_selection(&mut self, cx: &mut Context<Self>) {
        let has_changes = self.has_changes(cx);
        let head = self.history.as_ref().and_then(|history| history.log.refs.head.clone());
        let next = match &self.selection {
            Selection::Worktree if !has_changes => head.map(|id| Selection::Commit(id.into())),
            Selection::Commit(_) if !self.chosen && has_changes => Some(Selection::Worktree),
            _ => None,
        };
        if let Some(next) = next {
            self.apply_selection(next, cx);
        }
    }

    /// Show `selection` in the changes pane.
    pub fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.chosen = selection != Selection::Worktree;
        self.apply_selection(selection, cx);
    }

    fn apply_selection(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if self.selection == selection {
            return;
        }
        self.selection = selection.clone();
        self.commit = None;
        self.commit_error = None;
        self.commit_task = None;
        if let Selection::Commit(id) = selection {
            self.load_commit(id.to_string(), cx);
        }
        cx.notify();
    }

    fn load_commit(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(root) = self.root(cx) else {
            return;
        };
        let work = cx.background_executor().spawn(async move { git_log::commit_detail(&root, &id) });
        self.commit_task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.commit_task = None;
                match result {
                    Ok(detail) => {
                        if matches!(&this.selection, Selection::Commit(id) if *id == detail.id) {
                            this.commit = Some(Arc::new(detail));
                        }
                    }
                    Err(err) => this.commit_error = Some(format!("{err:#}").into()),
                }
                cx.notify();
            });
        }));
    }

    fn refresh_pull_requests(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root(cx) else {
            return;
        };
        let branches = self.pr_branches.clone();
        if branches.is_empty() {
            self.prs = Arc::default();
            return;
        }
        let checked = self.gh;
        let work = cx.background_executor().spawn(async move {
            let available = checked.unwrap_or_else(|| git_stack::gh_available(&root));
            let prs = if available {
                git_stack::pull_requests(&root, &branches).ok()
            } else {
                None
            };
            (available, prs)
        });
        self.pr_task = Some(cx.spawn(async move |this, cx| {
            let (available, prs) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.pr_task = None;
                this.gh = Some(available);
                if let Some(prs) = prs {
                    this.prs = Arc::new(prs);
                }
                cx.notify();
            });
        }));
    }

    // Operations.

    /// Run `op` on the repository in the background, then report and reload.
    fn run_op(
        &mut self,
        label: impl Into<SharedString>,
        op: impl FnOnce(PathBuf) -> anyhow::Result<Option<String>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(root) = self.root(cx) else {
            return;
        };
        let label = label.into();
        self.busy = Some(label.clone());
        cx.notify();
        let work = cx.background_executor().spawn(async move { op(root) });
        self.op_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                this.op_task = None;
                match result {
                    Ok(Some(message)) => notify(window, cx, NoticeLevel::Success, message),
                    Ok(None) => {}
                    Err(err) => notify(window, cx, NoticeLevel::Error, format!("{label} failed: {err:#}")),
                }
                this.project.update(cx, |project, cx| project.refresh_git(cx));
                this.check_refs(cx);
                cx.notify();
            });
        }));
    }

    /// Rebase the stack onto the trunk, after asking.
    pub fn restack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stack) = self.stack.clone() else {
            return;
        };
        let count = stack.branches.len();
        let names = stack
            .branches
            .iter()
            .map(|branch| branch.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let title = format!("Restack {count} branch{} on {}?", if count == 1 { "" } else { "es" }, stack.onto);
        let detail = format!(
            "{names} are rebased onto {} and their commits rewritten. Uncommitted changes are stashed and put back. \
             Branches already pushed will need a force push (Submit stack does it safely).",
            stack.onto
        );
        let answer = Confirm::new(title).detail(detail).choice("Restack").cancel("Cancel").ask(window, cx);
        let this = cx.entity();
        window
            .spawn(cx, async move |cx| {
                if let Some(0) = answer.await {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.run_op("Restack", move |root| git_stack::restack(&root, &stack).map(Some), window, cx)
                    });
                }
            })
            .detach();
    }

    /// Push the stack and open its pull requests, after asking.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stack) = self.stack.clone() else {
            return;
        };
        let prs = self.prs.clone();
        let plan = git_stack::submit_plan(&stack, &prs);
        let pushes = plan.iter().filter(|step| step.push).count();
        let creates = plan.iter().filter(|step| step.create).count();
        let retargets = plan.iter().filter(|step| step.retarget.is_some()).count();
        let forced: Vec<&str> = plan.iter().filter(|step| step.force).map(|step| step.branch.as_str()).collect();
        let remote = stack.remote.clone().unwrap_or_else(|| "origin".into());
        let plural = |count: usize, one: &str, many: &str| if count == 1 { one.to_string() } else { format!("{count} {many}") };
        // What it does first: open pull requests, push, or only move the
        // bases of open ones (a submit needs one of the three).
        let title = match (creates, pushes) {
            (0, 0) => format!("Retarget {}?", plural(retargets, "1 pull request", "pull requests")),
            (0, n) => format!("Push {} to {remote}?", plural(n, "1 branch", "branches")),
            (n, 0) => format!("Open {}?", plural(n, "1 pull request", "pull requests")),
            (n, _) => format!("Push the stack and open {}?", plural(n, "1 pull request", "pull requests")),
        };
        let mut detail = plan
            .iter()
            .map(|step| {
                let action = match (step.create, step.retarget) {
                    (true, _) => format!("open a pull request into {}", step.parent),
                    (false, Some(number)) => format!("retarget #{number} to {}", step.parent),
                    (false, None) => "keep its pull request".to_string(),
                };
                let push = match (step.push, step.force) {
                    (false, _) => "up to date",
                    (true, false) => "push",
                    (true, true) => "force push (with lease)",
                };
                format!("{}: {push}, {action}", step.branch)
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !forced.is_empty() {
            detail.push_str(&format!(
                "\n\n{} rewrote commits already on {remote}; the force push refuses to overwrite anything pushed by someone else.",
                forced.join(", ")
            ));
        }
        let answer = Confirm::new(title).detail(detail).choice("Submit").cancel("Cancel").ask(window, cx);
        let this = cx.entity();
        window
            .spawn(cx, async move |cx| {
                if let Some(0) = answer.await {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.run_op(
                            "Submit stack",
                            move |root| git_stack::submit(&root, &stack, &prs).map(Some),
                            window,
                            cx,
                        );
                        this.pr_branches.clear();
                    });
                }
            })
            .detach();
    }

    /// Check out `branch`.
    pub fn checkout(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run_op(
            "Checkout",
            move |root| git_stack::checkout(&root, &branch).map(|_| Some(format!("Switched to {branch}"))),
            window,
            cx,
        );
    }

    pub fn continue_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_op(
            "Continue rebase",
            |root| git_stack::continue_rebase(&root).map(|_| Some("Rebase finished".into())),
            window,
            cx,
        );
    }

    /// Abort the rebase in progress, after asking.
    pub fn abort_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = Confirm::new("Abort the rebase?")
            .detail("Every branch goes back to where it was before the rebase started; conflict resolutions so far are lost.")
            .danger("Abort rebase")
            .cancel("Cancel")
            .ask(window, cx);
        let this = cx.entity();
        window
            .spawn(cx, async move |cx| {
                if let Some(0) = answer.await {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.run_op(
                            "Abort rebase",
                            |root| git_stack::abort_rebase(&root).map(|_| Some("Rebase aborted".into())),
                            window,
                            cx,
                        )
                    });
                }
            })
            .detach();
    }

    /// Fetch every remote, then read the history and pull requests again.
    pub fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pr_branches.clear();
        self.run_op("Fetch", |root| git_stack::fetch(&root).map(|_| Some("Fetched".into())), window, cx);
    }

    /// Read the pull requests again.
    pub fn refresh_prs(&mut self, cx: &mut Context<Self>) {
        self.gh = None;
        self.refresh_pull_requests(cx);
    }
}

/// Read the stack and the log for `scope`, and lay the log out.
fn load(root: &std::path::Path, scope: Scope, limit: usize, worktree: bool) -> anyhow::Result<Loaded> {
    let trunk = git_stack::trunk(root)?;
    let stack = git_stack::detect(root)?;
    let rebasing = git_stack::rebase_in_progress(root);
    let refs = git_log::read_refs(root)?;
    let trunk_ref = trunk.as_ref().map(|trunk| {
        let local = refs
            .by_commit
            .values()
            .flatten()
            .any(|label| label.kind == git_log::RefKind::Branch && label.name == *trunk);
        if local { trunk.clone() } else { format!("origin/{trunk}") }
    });
    let log_scope = match scope {
        Scope::All => LogScope::All,
        Scope::Stack => {
            let mut revisions = vec!["HEAD".to_string()];
            if let Some(stack) = &stack {
                revisions.extend(stack.branches.iter().map(|branch| branch.name.clone()));
                revisions.push(stack.onto.clone());
            }
            revisions.extend(trunk_ref.clone());
            LogScope::Revisions(revisions)
        }
        Scope::Trunk => LogScope::Revisions(trunk_ref.clone().into_iter().collect()),
    };
    let log = git_log::read_log(root, &log_scope, limit)?;
    let head = log.refs.head.clone();
    let head_loaded = head
        .as_ref()
        .is_some_and(|head| log.commits.iter().any(|commit| commit.id == *head));
    // The uncommitted row hangs off HEAD, so it shows wherever HEAD does (or
    // alone, before the first commit).
    let worktree = worktree && (head_loaded || (head.is_none() && scope != Scope::Trunk));

    // First-parent chains, within what was read.
    let parents: HashMap<&str, &str> = log
        .commits
        .iter()
        .filter_map(|commit| Some((commit.id.as_str(), commit.parents.first()?.as_str())))
        .collect();
    let loaded: HashSet<&str> = log.commits.iter().map(|commit| commit.id.as_str()).collect();
    let chain = |tip: &str| -> Vec<String> {
        let mut chain = Vec::new();
        let mut at = Some(tip);
        while let Some(id) = at.filter(|id| loaded.contains(id)) {
            chain.push(id.to_string());
            at = parents.get(id).copied();
        }
        chain
    };
    let trunk_tip = trunk_ref.as_ref().and_then(|name| {
        log.refs.by_commit.iter().find_map(|(id, labels)| {
            labels
                .iter()
                .any(|label| {
                    label.name == *name && matches!(label.kind, git_log::RefKind::Branch | git_log::RefKind::Remote)
                })
                .then(|| id.clone())
        })
    });
    let trunk_chain = trunk_tip.as_deref().map(|tip| chain(tip)).unwrap_or_default();
    let trunk_set: HashSet<&str> = trunk_chain.iter().map(String::as_str).collect();
    let mut head_chain: Vec<String> = match head.as_deref() {
        Some(head) if head_loaded => chain(head)
            .into_iter()
            .take_while(|id| !trunk_set.contains(id.as_str()))
            .collect(),
        _ => Vec::new(),
    };
    const WORKTREE: &str = "worktree";
    let mut trunk_pin = trunk_chain.clone();
    if worktree {
        if !head_chain.is_empty() || trunk_chain.is_empty() {
            head_chain.insert(0, WORKTREE.to_string());
        } else if head.as_deref() == trunk_tip.as_deref() {
            trunk_pin.insert(0, WORKTREE.to_string());
        }
    }
    let mut pins = Vec::new();
    let mut kinds = Vec::new();
    if !head_chain.is_empty() {
        pins.push(Pin {
            chain: head_chain,
            rail: false,
        });
        kinds.push(PinKind::Head);
    }
    if !trunk_pin.is_empty() {
        pins.push(Pin {
            chain: trunk_pin,
            rail: !kinds.is_empty(),
        });
        kinds.push(PinKind::Trunk);
    }

    let mut commits: Vec<GraphCommit<String>> = Vec::with_capacity(log.commits.len() + 1);
    if worktree {
        commits.push(GraphCommit {
            id: WORKTREE.to_string(),
            parents: head.iter().cloned().collect(),
        });
    }
    commits.extend(log.commits.iter().map(|commit| GraphCommit {
        id: commit.id.clone(),
        parents: commit.parents.clone(),
    }));
    let rows = graph::layout(&commits, &pins);
    let lanes = rows.iter().map(|row| row.width).max().unwrap_or(1);
    let stack_branches = stack
        .as_ref()
        .map(|stack| stack.branches.iter().map(|branch| branch.name.clone()).collect())
        .unwrap_or_default();
    Ok(Loaded {
        history: History {
            log,
            rows,
            worktree,
            pins: kinds,
            lanes,
            stack_branches,
            trunk,
        },
        stack,
        rebasing,
    })
}

// Shared drawing.

/// The colour of lane colour index `color`: the pins' (the checked-out
/// branch in the accent, the trunk in ink), then a rotation for branches.
pub fn lane_color(color: usize, pins: &[PinKind], t: &Tokens) -> Hsla {
    if let Some(kind) = pins.get(color) {
        return match kind {
            PinKind::Head => t.accent,
            PinKind::Trunk if pins.len() == 1 => t.accent,
            PinKind::Trunk => t.text,
        };
    }
    let rotation = [
        t.filetype.go,
        t.warning,
        t.link,
        t.git_conflict,
        t.git_added,
        t.syntax.type_,
        t.filetype.cpp,
    ];
    rotation[(color - pins.len()) % rotation.len()]
}

/// "1h", "3d", "2w": how long ago `time` (Unix seconds) was.
pub fn age(time: i64) -> SharedString {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(time);
    let seconds = (now - time).max(0);
    let text = match seconds {
        0..60 => "now".to_string(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        86_400..604_800 => format!("{}d", seconds / 86_400),
        604_800..2_629_800 => format!("{}w", seconds / 604_800),
        2_629_800..31_557_600 => format!("{}mo", seconds / 2_629_800),
        _ => format!("{}y", seconds / 31_557_600),
    };
    text.into()
}

/// The 22px tile with a 14px icon on the accent's tint, at the start of the
/// git panes' headers.
pub fn header_tile(icon: IconName, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .size(px(22.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(t.accent.opacity(0.12))
        .child(Icon::new(icon).size(px(14.)).text_color(t.accent))
}

/// Line counts of a diff side as "N lines".
pub fn lines_label(count: usize) -> String {
    format!("{count} line{}", if count == 1 { "" } else { "s" })
}
