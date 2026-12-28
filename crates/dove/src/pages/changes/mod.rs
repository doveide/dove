//! The Changes view (frames "Dove IDE · Changes tab", "· reviewing a task",
//! "· a pull with a conflict" and the sheets of its interactions and
//! states): everything not committed yet, in three columns.
//!
//! On the left, your changes (the working tree's files, staged one by one
//! or a block at a time, and the commit box with its AI-written message),
//! then what agents changed that nobody kept yet, grouped by task, and the
//! tasks ready to review ([`files`], [`commit`]). In the middle, the
//! selected file's diff, hunk by hunk, with Keep and Undo for an agent's
//! change and Stage, Unstage and Undo for yours ([`diff`]). On the right,
//! the history, the branches and the pull requests ([`side`]).
//!
//! Reviewing a task swaps the columns for the task's files, its diff and
//! what the task was about ([`review`]); a pull that stopped on a conflict
//! shows the conflict and how to finish it ([`conflict`]); a commit or a
//! pull request opens in the middle ([`opened`]).
//!
//! The working tree comes from the project's git state; an agent's change
//! is its task's change set ([`crate::changes::sessions`]), shared with
//! every other view of the task, so what is kept here is kept everywhere.

pub(crate) mod ai;
pub mod auto_fetch;
mod branchwork;
mod comments;
mod commit;
mod conflict;
mod diff;
mod files;
pub(crate) mod gitkit;
mod hunks;
mod menu;
pub(crate) mod model;
mod opened;
mod pull;
mod repo;
mod review;
mod side;
mod sight;
mod states;
mod steps;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui_kit::component::dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState};
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentStore},
    changes::{ChangeFile, ChangeSet, ChangeSetEvent, GitCompare, KeepMark, sessions},
    kit::Role,
    panes::PaneDeps,
    project::{NoticeLevel, ProjectEvent},
    tasks::{self, TaskSummary},
    theme::tokens,
    workspace::notify,
};

pub const PANEL_NAME: &str = "dove.page.changes";

/// The left column's width.
const FILES_WIDTH: f32 = 300.;
/// The right column's width.
const SIDE_WIDTH: f32 = 339.;
/// How long a kept file stays tinted in Your changes.
const ARRIVED_FOR: Duration = Duration::from_secs(4);
/// How long work undone with "Undo changes…" can be brought back.
const BRING_BACK_FOR: Duration = Duration::from_secs(30 * 60);
/// How often ages ("Fetched 4 min ago") redraw.
const TICK: Duration = Duration::from_secs(30);

/// What the middle column shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// One of your files, by its path in the repository.
    Mine(String),
    /// A file an agent changed, in a task.
    Agent { session: EntityId, path: PathBuf },
}

/// The view's mode.
enum Mode {
    /// Your changes and the agents'.
    Changes,
    /// Going through one task's files.
    Review(review::Review),
    /// A commit or a pull request, in the middle.
    Opened(opened::Opened),
    /// A pull request's Conversation, Files and Checks.
    Pull(pull::PullView),
}

/// A task with changes nobody kept or undone yet.
#[derive(Clone)]
pub struct Group {
    pub task: TaskSummary,
    pub set: Entity<ChangeSet>,
    pub files: Vec<ChangeFile>,
    /// Who made the change (the role of the agent that edited most).
    pub role: Role,
}

/// What the left column says above the commit box after an action.
enum Banner {
    /// "Committed 9f2c1e4 · Undo": Undo takes back that commit only, and
    /// the banner goes once HEAD is elsewhere (another commit, a merge,
    /// another branch).
    Committed { made: dove_git::sync::Made },
    /// "Kept 3 files from gutter debounce · Undo".
    Kept { set: Entity<ChangeSet>, mark: KeepMark, files: usize, task: SharedString, role: Role },
}

/// A file "Undo changes…" threw away, kept to bring back.
pub struct Undone {
    pub path: String,
    /// The files the undo changed (a rename's both names): what each held
    /// before and what the undo left.
    pub files: Vec<crate::changes::Snapshot>,
    pub at: Instant,
}

/// A question asked beside what it is about.
enum Dialog {
    /// "Undo your changes to Cargo.toml?"
    UndoMine { path: String, added: usize, removed: usize, at: Point<Pixels> },
    /// "Delete old-experiment?" for a branch whose deleting loses
    /// something, saying what ([`dove_git::sync::BranchLoss::question`]).
    DeleteBranch { name: String, at: Point<Pixels>, note: String },
}

/// Cached sorted list of your changed files (`model::mine`), invalidated only
/// when git's `RepoState`, repository root, agents' pending paths, or
/// `kept_order` changes — avoiding O(N log N) cloning and sorting on every
/// scroll or hover frame.
struct MineCache {
    git: Arc<dove_git::RepoState>,
    root: PathBuf,
    pending: HashSet<PathBuf>,
    kept_gen: u64,
    mine: Arc<Vec<model::Mine>>,
}

pub struct ChangesPage {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    /// The repository's root, `None` when the project is not in one.
    root: Option<PathBuf>,
    snapshot: Option<Arc<repo::Snapshot>>,
    reading: Option<Task<()>>,
    /// Read again once the running read is done.
    read_again: bool,
    /// How many files the repository at the root tracks, for "Checking N
    /// files": read once, off the UI thread (0 until then).
    tracked_files: Option<(PathBuf, usize)>,
    /// The working tree against the index, and the index against `HEAD`.
    working: Option<Entity<ChangeSet>>,
    staged: Option<Entity<ChangeSet>>,
    picked: Option<Pick>,
    mode: Mode,
    diff: diff::DiffState,
    comments: comments::CommentsState,
    side: side::SideState,
    commit: commit::CommitState,
    menu: Option<menu::Open>,
    dialog: Option<Dialog>,
    banner: Option<Banner>,
    /// A git operation under way ("Pushing…"): the last started of
    /// `running`.
    busy: Option<SharedString>,
    /// Every operation under way, in the order started: a push still runs
    /// after a staging started and finished.
    running: Vec<SharedString>,
    /// The last push was turned away: the remote has commits this branch
    /// does not. The left column says so and offers Pull, then push.
    push_rejected: bool,
    /// What the remote has that the rejected push lacks is only commits
    /// replaced here (amended, undone): the remote's tip, to push over.
    push_replaces: Option<String>,
    /// The commits Push sent last, to light the button after a commit.
    pushed_hint: bool,
    /// Kept files, tinted in Your changes until then.
    arrived: HashMap<String, Instant>,
    /// Kept files not committed yet, listed after your own in the order
    /// kept: when, and the place in what was kept.
    kept_order: HashMap<String, (Instant, usize)>,
    kept_order_gen: u64,
    /// Cached sorted `Your changes` list.
    mine_cache: Option<MineCache>,
    /// Scroll state for the left column (`#changes-files`) so only visible
    /// file rows are materialized.
    files_scroll: ScrollHandle,
    /// The agents your kept files came from, for the commit's trailers.
    kept_from: HashMap<String, (Role, String)>,
    undone: Vec<Undone>,
    conflict: conflict::ConflictState,
    /// "Want something different?" while reviewing.
    ask: Entity<gpui_kit::component::input::TextareaState>,
    hovered_file: Option<SharedString>,
    /// The task whose files are all kept or undone and which was marked
    /// reviewed, so it is marked once.
    reviewed: HashSet<EntityId>,
    observed: HashMap<EntityId, Subscription>,
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ChangesPage {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = deps.project.clone();
        let subscriptions = vec![
            cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| match event {
                ProjectEvent::GitChanged | ProjectEvent::RootChanged => this.git_changed(cx),
                _ => {}
            }),
            cx.observe(&AgentStore::global(cx), |_, _, cx| cx.notify()),
        ];
        let workspace_id = deps.workspace.entity_id();
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let ok = this.update(cx, |_, cx| {
                    if crate::projects::is_shown(workspace_id, cx) {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        });
        let mut subscriptions = subscriptions;
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.prs_on_focus(cx);
            }
        }));
        let side = side::SideState::new(window, cx);
        for input in [&side.branch_query, &side.filter] {
            subscriptions.push(cx.subscribe(input, |_, _, _: &gpui_kit::component::input::InputEvent, cx| cx.notify()));
        }
        subscriptions.push(cx.subscribe_in(
            &side.new_branch_name,
            window,
            |this, _, event: &gpui_kit::component::input::InputEvent, window, cx| match event {
                gpui_kit::component::input::InputEvent::PressEnter { .. } => this.make_branch(window, cx),
                // What the field says under it follows the name typed.
                gpui_kit::component::input::InputEvent::Change => {
                    this.side.new_branch_error = None;
                    cx.notify();
                }
                _ => {}
            },
        ));
        let mut this = Self {
            deps,
            focus_handle: cx.focus_handle(),
            root: None,
            snapshot: None,
            reading: None,
            read_again: false,
            tracked_files: None,
            working: None,
            staged: None,
            picked: None,
            mode: Mode::Changes,
            diff: diff::DiffState::default(),
            comments: comments::CommentsState::default(),
            side,
            conflict: conflict::ConflictState::default(),
            ask: cx.new(|cx| gpui_kit::component::input::TextareaState::new(window, cx).placeholder("Tell AI what to change")),
            commit: commit::CommitState::new(window, cx),
            menu: None,
            dialog: None,
            banner: None,
            busy: None,
            running: Vec::new(),
            push_rejected: false,
            push_replaces: None,
            pushed_hint: false,
            arrived: HashMap::new(),
            kept_order: HashMap::new(),
            kept_order_gen: 0,
            mine_cache: None,
            files_scroll: ScrollHandle::new(),
            kept_from: HashMap::new(),
            undone: Vec::new(),
            hovered_file: None,
            reviewed: HashSet::new(),
            observed: HashMap::new(),
            _tick: tick,
            _subscriptions: subscriptions,
        };
        this.git_changed(cx);
        this
    }

    /// Git's state moved (or the project changed): read what the view
    /// shows again.
    fn git_changed(&mut self, cx: &mut Context<Self>) {
        let root = self.deps.project.read(cx).git_root().map(Path::to_path_buf);
        if root != self.root {
            self.root = root.clone();
            self.snapshot = None;
            self.working = None;
            self.staged = None;
            self.picked = None;
            self.diff = diff::DiffState::default();
            self.comments = comments::CommentsState::default();
            self.mine_cache = None;
        }
        let Some(root) = root else {
            cx.notify();
            return;
        };
        if self.working.is_none() {
            let working = cx.new(|cx| ChangeSet::git(root.clone(), GitCompare::WorkingTree, cx));
            let staged = cx.new(|cx| ChangeSet::git(root.clone(), GitCompare::Staged, cx));
            self.observe_set(&working, cx);
            self.observe_set(&staged, cx);
            self.working = Some(working);
            self.staged = Some(staged);
        } else {
            for set in [&self.working, &self.staged].into_iter().flatten() {
                set.update(cx, |set, cx| set.refresh(cx));
            }
        }
        self.read_repo(cx);
        self.refresh_branches(cx);
    }

    /// Read the repository's state off the UI thread.
    fn read_repo(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if self.reading.is_some() {
            self.read_again = true;
            return;
        }
        let partly: Vec<String> = self
            .deps
            .project
            .read(cx)
            .git()
            .map(|git| {
                git.files.iter().filter(|file| model::Staged::of(file) == model::Staged::Partly).map(|file| file.path.clone()).collect()
            })
            .unwrap_or_default();
        let (file, history) = (self.side.file.clone(), self.side.history);
        let job = cx
            .background_executor()
            .spawn(async move { repo::read(&root, &partly, file.as_ref().map(|(path, line)| (path.as_str(), *line)), history) });
        self.reading = Some(cx.spawn(async move |this, cx| {
            let read = job.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                // A git change came while reading: what was read may be from
                // before it, and the next read tells.
                let again = std::mem::take(&mut this.read_again);
                match read {
                    Ok(snapshot) => {
                        if !again
                            && let Some(Banner::Committed { made }) = &this.banner
                            && (snapshot.refs.head.as_deref() != Some(made.id.as_str()) || snapshot.refs.head_branch != made.branch)
                        {
                            this.banner = None;
                        }
                        this.snapshot = Some(Arc::new(snapshot));
                    }
                    Err(error) => log::warn!("reading the repository: {error:#}"),
                }
                if again {
                    this.read_repo(cx);
                }
                cx.notify();
            });
        }));
    }

    /// Redraw, and read the diff again, when `set` changes.
    fn observe_set(&mut self, set: &Entity<ChangeSet>, cx: &mut Context<Self>) {
        if self.observed.contains_key(&set.entity_id()) {
            return;
        }
        let subscription = cx.subscribe(set, |this, _, event: &ChangeSetEvent, cx| {
            if !matches!(event, ChangeSetEvent::Texts(_)) {
                this.diff.stale = true;
            }
            cx.notify();
        });
        self.observed.insert(set.entity_id(), subscription);
    }

    /// Redraw when `session` updates (for held worker changes surfaced in the
    /// Changes file list).
    fn observe_session(&mut self, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        if self.observed.contains_key(&session.entity_id()) {
            return;
        }
        let subscription = cx.observe(session, |_, _, cx| cx.notify());
        self.observed.insert(session.entity_id(), subscription);
    }

    /// Every held isolated worker change across tasks in this project.
    pub(super) fn held_merges(&mut self, cx: &mut Context<Self>) -> Vec<(Entity<AgentSession>, dove_agent::isolation::HeldMerge)> {
        let root = self.deps.project.read(cx).root().to_path_buf();
        let in_project = tasks::in_project(&root);
        let sessions: Vec<Entity<AgentSession>> = AgentStore::read_global(cx)
            .sessions()
            .iter()
            .filter(|session| {
                let s = session.read(cx);
                !s.is_unpromoted_side_thread() && in_project(s.cwd()) && !s.held_merges().is_empty()
            })
            .cloned()
            .collect();
        let mut held = Vec::new();
        for session in sessions {
            self.observe_session(&session, cx);
            for item in session.read(cx).held_merges().iter().cloned() {
                held.push((session.clone(), item));
            }
        }
        held
    }

    /// Every task of the page's project with changes nobody kept or undone
    /// yet, newest first.
    fn groups(&mut self, cx: &mut Context<Self>) -> Vec<Group> {
        let mut groups = Vec::new();
        let root = self.deps.project.read(cx).root().to_path_buf();
        for task in tasks::tasks_of(Some(&root), cx) {
            let has_worker_edits = !task.session.read(cx).worker_edits().is_empty();
            if task.files == 0 && !has_worker_edits && sessions::existing(&task.session, cx).is_none() {
                continue;
            }
            let set = sessions::of_session(&task.session, cx);
            self.observe_set(&set, cx);
            let files = task_files(&task.session, &set, cx);
            if files.is_empty() {
                continue;
            }
            let role = editor_role(&task.session, &files, cx);
            groups.push(Group { task, set, files, role });
        }
        groups
    }

    /// The files agents have pending, absolute.
    fn pending_paths(groups: &[Group]) -> HashSet<PathBuf> {
        groups
            .iter()
            .flat_map(|group| group.files.iter().filter_map(|file| file.new_path.clone().or_else(|| file.old_path.clone())))
            .collect()
    }

    /// Your changed files (cached across scroll/hover frames while git state,
    /// agents' pending files, and kept order are unchanged).
    fn mine(&mut self, groups: &[Group], cx: &App) -> Arc<Vec<model::Mine>> {
        let (Some(root), Some(git)) = (self.root.as_deref(), self.deps.project.read(cx).git()) else {
            self.mine_cache = None;
            return Arc::new(Vec::new());
        };
        if let Some(cache) = &self.mine_cache
            && Arc::ptr_eq(&cache.git, git)
            && cache.root == root
            && cache.kept_gen == self.kept_order_gen
        {
            if groups.is_empty() && cache.pending.is_empty() {
                return cache.mine.clone();
            }
            let pending = Self::pending_paths(groups);
            if cache.pending == pending {
                return cache.mine.clone();
            }
            let mine = Arc::new(model::mine(&git.files, root, &pending, &self.kept_order));
            self.mine_cache =
                Some(MineCache { git: git.clone(), root: root.to_path_buf(), pending, kept_gen: self.kept_order_gen, mine: mine.clone() });
            return mine;
        }
        let pending = if groups.is_empty() { HashSet::new() } else { Self::pending_paths(groups) };
        let mine = Arc::new(model::mine(&git.files, root, &pending, &self.kept_order));
        self.mine_cache =
            Some(MineCache { git: git.clone(), root: root.to_path_buf(), pending, kept_gen: self.kept_order_gen, mine: mine.clone() });
        mine
    }

    /// The task `session` is, among the groups.
    fn group_of(groups: &[Group], session: EntityId) -> Option<&Group> {
        groups.iter().find(|group| group.task.session.entity_id() == session)
    }

    /// Show `pick` in the middle.
    fn pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        if self.picked.as_ref() != Some(&pick) {
            self.close_comment_composer(cx);
            self.picked = Some(pick);
            self.diff.reset();
        }
        if let Mode::Opened(_) = self.mode {
            self.mode = Mode::Changes;
        }
        // A narrow window shows the picked file's diff alone.
        steps::set_on_diff(cx.entity_id(), true, cx);
        cx.notify();
    }

    /// Open the editor on `path` (absolute), at `line` when known.
    fn open_in_editor(&self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
        });
    }

    /// Run git work off the UI thread with "`label`…" showing, then read
    /// the repository again. `done` gets the result on the UI thread.
    fn run_git<T: Send + 'static>(
        &mut self,
        label: &str,
        work: impl FnOnce(PathBuf) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, anyhow::Result<T>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else { return };
        let label: SharedString = format!("{label}\u{2026}").into();
        self.start_busy(label.clone());
        cx.notify();
        let job = cx.background_executor().spawn(async move { work(root) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.end_busy(&label);
                done(this, result, window, cx);
                this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                this.git_changed(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// An operation labelled `label` starts: it is what the page shows busy.
    fn start_busy(&mut self, label: SharedString) {
        self.running.push(label.clone());
        self.busy = Some(label);
    }

    /// The operation labelled `label` ended: busy shows the last one still
    /// running, if any.
    fn end_busy(&mut self, label: &SharedString) {
        if let Some(ix) = self.running.iter().position(|running| running == label) {
            self.running.remove(ix);
        }
        self.busy = self.running.last().cloned();
    }

    /// Tell the user `message` went wrong.
    fn fail(window: &mut Window, cx: &mut App, message: impl Into<SharedString>) {
        notify(window, cx, NoticeLevel::Error, message);
    }

    /// Stage (or unstage) your file `path` whole.
    fn set_staged(&mut self, path: String, stage: bool, window: &mut Window, cx: &mut Context<Self>) {
        let label = if stage { "Staging" } else { "Unstaging" };
        self.run_git(
            label,
            move |root| if stage { dove_git::stage(&root, &[path]) } else { dove_git::unstage(&root, &[path]) },
            |_, result, window, cx| {
                if let Err(error) = result {
                    Self::fail(window, cx, format!("{error:#}"));
                }
            },
            window,
            cx,
        );
    }

    /// Stage every unstaged file of yours (computed on click rather than cloned
    /// on every render frame).
    fn stage_all_unstaged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups = self.groups(cx);
        let mine = self.mine(&groups, cx);
        let paths: Vec<String> = mine.iter().filter(|file| file.staged != model::Staged::All).map(|file| file.path.clone()).collect();
        self.stage_all(paths, window, cx);
    }

    /// Stage every file of yours (not the agents' pending ones).
    fn stage_all(&mut self, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.run_git(
            "Staging",
            move |root| dove_git::stage(&root, &paths),
            |_, result, window, cx| {
                if let Err(error) = result {
                    Self::fail(window, cx, format!("{error:#}"));
                }
            },
            window,
            cx,
        );
    }

    /// Keep everything `group` changed: its files join Your changes.
    fn keep_group(&mut self, group: &Group, cx: &mut Context<Self>) {
        let mark = group.set.read(cx).keep_mark();
        self.note_kept(group, &group.files, cx);
        let keep = group.set.update(cx, |set, cx| set.keep(None, cx));
        keep.detach();
        if let Some(mark) = mark {
            self.banner = Some(Banner::Kept {
                set: group.set.clone(),
                mark,
                files: group.files.len(),
                task: group.task.title.clone(),
                role: group.role,
            });
        }
        self.after_settle(group.task.session.clone(), cx);
    }

    /// Remember that `files` were kept from `group`: tinted on arrival, and
    /// named in the commit that takes them.
    fn note_kept(&mut self, group: &Group, files: &[ChangeFile], cx: &App) {
        let Some(root) = self.root.as_deref() else { return };
        let now = Instant::now();
        for (ix, file) in files.iter().enumerate() {
            let Some(relative) = file.new_path.as_deref().and_then(|path| path.strip_prefix(root).ok()) else {
                continue;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            self.arrived.insert(relative.clone(), now);
            self.kept_order.insert(relative.clone(), (now, ix));
            self.kept_order_gen = self.kept_order_gen.wrapping_add(1);
            self.kept_from.insert(relative, (file_role(&group.task.session, file, cx), group.task.title.to_string()));
        }
    }

    /// Keep one file of an agent's change.
    fn keep_file(&mut self, group: &Group, file: &ChangeFile, cx: &mut Context<Self>) {
        self.note_kept(group, std::slice::from_ref(file), cx);
        let id = file.id;
        group.set.update(cx, |set, cx| set.keep(Some(id), cx)).detach();
        self.diff.kept_banner = true;
        self.after_settle(group.task.session.clone(), cx);
    }

    /// Undo one file of an agent's change (or all of it), asking first when
    /// the file was edited since.
    fn undo_agent(
        &mut self,
        set: Entity<ChangeSet>,
        session: Entity<AgentSession>,
        file: Option<crate::changes::FileId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plan = set.read(cx).plan_undo(file, cx);
        cx.spawn_in(window, async move |this, cx| {
            let plan = match plan.await {
                Ok(plan) => plan,
                Err(error) => {
                    let _ = cx.update(|window, cx| Self::fail(window, cx, error));
                    return;
                }
            };
            if !plan.edited_since.is_empty() {
                let names: Vec<String> = plan.edited_since.iter().filter_map(|path| path.file_name()).map(|name| name.to_string_lossy().into_owned()).collect();
                let asked = cx.update(|window, cx| {
                    crate::chrome::confirm::Confirm::new("Undo the agent's changes?")
                        .detail(format!("{} changed since the agent's edit. Undoing puts back the text from before the agent, and those changes go too.", names.join(", ")))
                        .danger("Undo")
                        .cancel("Cancel")
                        .ask(window, cx)
                });
                let Ok(asked) = asked else { return };
                if asked.await != Some(0) {
                    return;
                }
            }
            let undo = set.update(cx, |set, cx| set.undo(file, plan, cx));
            let result = undo.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(error) = result {
                    Self::fail(window, cx, error);
                }
                this.after_settle(session, cx);
            });
        })
        .detach();
    }

    /// After a Keep or an Undo: a task with nothing left pending is
    /// reviewed.
    fn after_settle(&mut self, session: Entity<AgentSession>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // The change set derives its files again on its own turn.
            cx.background_executor().timer(Duration::from_millis(50)).await;
            let _ = this.update(cx, |this, cx| {
                let empty = sessions::existing(&session, cx).is_none_or(|set| set.read(cx).files().is_empty());
                if empty && this.reviewed.insert(session.entity_id()) {
                    tasks::mark_reviewed(&session, cx);
                    if let Mode::Review(review) = &this.mode
                        && review.session.entity_id() == session.entity_id()
                    {
                        this.mode = Mode::Changes;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Start reviewing `session`'s task.
    pub fn review_task(&mut self, session: Entity<AgentSession>, agent: Option<Arc<str>>, cx: &mut Context<Self>) {
        let set = sessions::of_session(&session, cx);
        self.observe_set(&set, cx);
        self.reviewed.remove(&session.entity_id());
        self.close_comment_composer(cx);
        self.mode = Mode::Review(review::Review::new(session, set, agent));
        self.diff.reset();
        cx.notify();
    }

    /// Show one of your files (or an agent's), by absolute path, scrolled
    /// to `line` (1-based) when given.
    pub fn show_file(&mut self, path: PathBuf, line: Option<u32>, cx: &mut Context<Self>) {
        self.mode = Mode::Changes;
        let groups = self.groups(cx);
        let pick = match groups.iter().find(|group| {
            group
                .files
                .iter()
                .any(|file| file.new_path.as_deref() == Some(path.as_path()) || file.old_path.as_deref() == Some(path.as_path()))
        }) {
            Some(group) => Pick::Agent { session: group.task.session.entity_id(), path },
            None => {
                let Some(relative) = self.root.as_deref().and_then(|root| path.strip_prefix(root).ok()) else { return };
                Pick::Mine(relative.to_string_lossy().replace('\\', "/"))
            }
        };
        self.pick(pick, cx);
        self.diff.reveal = line.map(|line| line as usize);
    }

    /// Show the history of one file (absolute path) on the right.
    pub fn show_file_history(&mut self, path: PathBuf, line: Option<u32>, cx: &mut Context<Self>) {
        let Some(relative) = self.root.as_deref().and_then(|root| path.strip_prefix(root).ok()) else { return };
        self.side.tab = side::Tab::History;
        self.side.file = Some((relative.to_string_lossy().replace('\\', "/"), line));
        self.read_repo(cx);
        cx.notify();
    }

    /// The live undone files: those under half an hour old.
    fn undone(&mut self) -> &[Undone] {
        self.undone.retain(|undone| undone.at.elapsed() < BRING_BACK_FOR);
        &self.undone
    }

    /// Seconds since `time` (a git time or a file's).
    fn seconds_since(time: SystemTime) -> i64 {
        SystemTime::now().duration_since(time).map_or(0, |elapsed| elapsed.as_secs() as i64)
    }

    fn now_unix() -> i64 {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |now| now.as_secs() as i64)
    }
}

/// The files of a task's change set in the order its agents first wrote
/// them.
pub(super) fn task_files(session: &Entity<AgentSession>, set: &Entity<ChangeSet>, cx: &App) -> Vec<ChangeFile> {
    let mut files = set.read(cx).files().to_vec();
    let s = session.read(cx);
    let mut edits = crate::changes::edits::session_edits(s.items(), s.worker_edits());
    edits.sort_by_key(|edit| edit.at);
    let edited: Vec<PathBuf> = edits.iter().filter_map(|edit| crate::changes::edits::edited_path(edit.call, s.cwd())).collect();
    model::in_edit_order(&mut files, |file| file.new_path.as_deref().or(file.old_path.as_deref()), &edited);
    files
}

/// The Changes tab's count: the working tree's changed files (`changed`)
/// less those of the project's (at `root`) tasks ready to review, which
/// wait under Review rather than as changes to commit; the same files "Not
/// committed yet" counts.
pub fn tab_count(changed: usize, root: &std::path::Path, cx: &App) -> usize {
    let ready: usize = tasks::tasks_of(Some(root), cx)
        .iter()
        .filter(|task| task.column == tasks::Column::ReadyToReview)
        .filter_map(|task| sessions::existing(&task.session, cx))
        .map(|set| set.read(cx).files().len())
        .sum();
    changed.saturating_sub(ready)
}

/// The role of the agent that edited most of `files` in `session`'s task.
fn editor_role(session: &Entity<AgentSession>, files: &[ChangeFile], cx: &App) -> Role {
    let mut counts: HashMap<Role, usize> = HashMap::new();
    for file in files {
        *counts.entry(file_role(session, file, cx)).or_default() += 1;
    }
    counts.into_iter().max_by_key(|(role, count)| (*count, *role == Role::Worker)).map_or(Role::Worker, |(role, _)| role)
}

/// The role of the agent that changed `file`: the last agent the change
/// names, by the kind of that agent in the task; the session's own agent
/// edits as a Worker.
pub(crate) fn file_role(session: &Entity<AgentSession>, file: &ChangeFile, cx: &App) -> Role {
    let session = session.read(cx);
    file.agents
        .last()
        .and_then(|name| session.subagents().iter().find(|agent| agent.id == *name))
        .map_or(Role::Worker, |agent| Role::of_agent(agent.agent.as_deref().unwrap_or("worker")))
}

/// The name of the agent that changed `file` ([`file_role`]'s agent):
/// "Parser", or "AI" for the task's own agent.
pub(crate) fn file_agent(session: &Entity<AgentSession>, file: &ChangeFile, cx: &App) -> SharedString {
    file.agents.last().map_or(SharedString::new_static(tasks::LEAD_NAME), |name| tasks::agent_name(session.read(cx), name))
}

impl EventEmitter<PanelEvent> for ChangesPage {}

impl Focusable for ChangesPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ChangesPage {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ChangesPage {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Changes".into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Changes"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for ChangesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.arrived.retain(|_, at| at.elapsed() < ARRIVED_FOR);
        let page = div()
            .id("changes-page")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .bg(t.hairline)
            .gap(px(1.))
            .overflow_hidden()
            // A click in the page that no text box (or other control) took
            // focuses the page, so its keys (Esc, Ctrl+Z) reach it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !this.focus_handle.contains_focused(window, cx) {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            // Esc closes an inline comment composer, line pick, menu, or
            // dialog before it leaves the view.
            // C comments on the picked or hovered diff line.
            // Cmd/Ctrl+Shift+Enter sends pending review comments.
            // Ctrl+Z (not in a text box) brings back what was undone last.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                if keys.key == "escape" && !keys.modifiers.modified() {
                    if this.close_comment_composer(cx) {
                        this.focus_handle.focus(window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.diff.picked.take().is_some()
                        || this.menu.take().is_some()
                        || this.dialog.take().is_some()
                        || this.side.work.ask.take().is_some()
                    {
                        cx.stop_propagation();
                        cx.notify();
                    }
                } else if keys.key == "c"
                    && !keys.modifiers.modified()
                    && !this.comments.input_focused(window, cx)
                    && this.focus_handle.is_focused(window)
                    && this.comment_here(window, cx)
                {
                    cx.stop_propagation();
                } else if keys.key == "enter"
                    && (keys.modifiers.control || keys.modifiers.platform)
                    && keys.modifiers.shift
                    && !keys.modifiers.alt
                    && this.comments.doc.is_some()
                {
                    this.send_comment_review(false, window, cx);
                    cx.stop_propagation();
                } else if keys.key == "z"
                    && (keys.modifiers.control || keys.modifiers.platform)
                    && !keys.modifiers.shift
                    && !keys.modifiers.alt
                    && this.focus_handle.is_focused(window)
                    && let Some(last) = this.undone().len().checked_sub(1)
                {
                    cx.stop_propagation();
                    this.bring_back(last, window, cx);
                }
            }));
        let Some(root) = self.root.clone() else {
            return page.child(self.render_no_git(cx)).into_any_element();
        };
        let groups = self.groups(cx);
        let conflict = self.snapshot.as_ref().and_then(|snapshot| snapshot.merge.clone());
        // A narrow window goes one step at a time: the files, then the diff.
        let stepped = crate::narrow::Fit::of(window).compact_bar && conflict.is_none() && matches!(self.mode, Mode::Changes);
        let columns: [AnyElement; 3] = if let Some(merge) = conflict {
            self.render_conflict(&root, &merge, window, cx)
        } else if let Mode::Review(_) = self.mode {
            match self.render_review(&groups, window, cx) {
                Some(columns) => columns,
                None => {
                    self.mode = Mode::Changes;
                    self.render_changes(&groups, window, cx)
                }
            }
        } else {
            self.render_changes(&groups, window, cx)
        };
        let [left, middle, right] = columns;
        let page = if !stepped {
            page.child(div().flex_none().w(px(FILES_WIDTH)).h_full().child(left))
                .child(div().flex_1().min_w_0().h_full().child(middle))
                .child(div().flex_none().w(px(SIDE_WIDTH)).h_full().child(right))
        } else if steps::on_diff(cx.entity_id(), cx) && self.picked.is_some() {
            page.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(t.panel_bg)
                    .child(self.render_step_back(cx))
                    .child(div().flex_1().min_h_0().child(middle)),
            )
        } else {
            page.child(div().flex_1().min_w_0().h_full().child(left)).child(div().flex_none().w(px(SIDE_WIDTH)).h_full().child(right))
        };
        page.children(self.render_ask(cx)).children(self.render_menu(cx)).children(self.render_dialog(cx)).into_any_element()
    }
}

impl ChangesPage {
    /// The three columns of the usual view.
    fn render_changes(&mut self, groups: &[Group], window: &mut Window, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let mine = self.mine(groups, cx);
        // A kept file of the pick moved to Your changes: show it there, with
        // the note that says so.
        if let Some(Pick::Agent { path, .. }) = &self.picked
            && !self.pick_exists(groups, &mine)
            && let Some(root) = self.root.as_deref()
            && let Ok(relative) = path.strip_prefix(root)
        {
            let relative = relative.to_string_lossy().replace('\\', "/");
            if mine.iter().any(|file| file.path == relative) {
                self.picked = Some(Pick::Mine(relative));
                self.diff.reset();
                self.diff.kept_banner = true;
            }
        }
        // Keep a pick that is gone from the lists from showing nothing. In a
        // repository with no commits every file is new: none is picked for
        // you (nor before the repository is read, when that isn't known).
        if self.picked.is_none() || !self.pick_exists(groups, &mine) {
            let unborn = self.snapshot.as_ref().is_none_or(|snapshot| snapshot.unborn);
            let pick = groups
                .first()
                .and_then(|group| group.files.first().map(|file| (group, file)))
                .and_then(|(group, file)| {
                    Some(Pick::Agent {
                        session: group.task.session.entity_id(),
                        path: file.new_path.clone().or_else(|| file.old_path.clone())?,
                    })
                })
                .or_else(|| mine.first().filter(|_| !unborn).map(|file| Pick::Mine(file.path.clone())));
            if pick != self.picked {
                self.picked = pick;
                self.diff.reset();
            }
        }
        let left = self.render_files(groups, &mine, window, cx);
        let middle = match &self.mode {
            Mode::Opened(_) => self.render_opened(window, cx),
            Mode::Pull(_) => self.render_pull(window, cx),
            _ => self.render_diff(groups, &mine, window, cx),
        };
        let right = self.render_side(groups, &mine, window, cx);
        [left, middle, right]
    }

    fn pick_exists(&self, groups: &[Group], mine: &[model::Mine]) -> bool {
        match &self.picked {
            Some(Pick::Mine(path)) => mine.iter().any(|file| &file.path == path),
            Some(Pick::Agent { session, path }) => Self::group_of(groups, *session).is_some_and(|group| {
                group
                    .files
                    .iter()
                    .any(|file| file.new_path.as_deref() == Some(path.as_path()) || file.old_path.as_deref() == Some(path.as_path()))
            }),
            None => false,
        }
    }
}

/// The Changes page of the window in front, shown (opened the first time).
fn shown_page(window: &mut Window, cx: &mut App) -> Option<Entity<ChangesPage>> {
    let workspace = cx.try_global::<PaneDeps>()?.workspace.upgrade()?;
    workspace.update(cx, |workspace, cx| workspace.show_changes_page(window, cx))
}

/// Show the Changes view reviewing `session`'s task (only `agent`'s files
/// when one is named): the board's and the agents panel's Review. A task
/// whose work is on a branch of its own, not merged yet, with nothing in
/// its change set, shows that branch and its worktree's uncommitted files
/// compared with the branch it started from.
pub fn review_task(session: Entity<AgentSession>, agent: Option<Arc<str>>, window: &mut Window, cx: &mut App) {
    let nothing_to_keep = sessions::existing(&session, cx).is_none_or(|set| set.read(cx).files().is_empty());
    let branch = crate::tasks::branch::unmerged(&session, cx).filter(|_| agent.is_none() && nothing_to_keep);
    let tree = session.read(cx).cwd().to_path_buf();
    if let Some(page) = shown_page(window, cx) {
        page.update(cx, |page, cx| match branch {
            Some(branch) => page.compare_branches(branch.base, branch.branch, Some(tree), cx),
            None => page.review_task(session, agent, cx),
        });
    }
}

/// Show the Changes view with `path`'s change (absolute) picked.
pub fn reveal_file(path: &Path, line: Option<u32>, window: &mut Window, cx: &mut App) {
    if let Some(page) = shown_page(window, cx) {
        page.update(cx, |page, cx| page.show_file(path.to_path_buf(), line, cx));
    }
}

/// Show the history of `path` (absolute), of one line of it when given.
pub fn show_history(path: &Path, line: Option<u32>, window: &mut Window, cx: &mut App) {
    if let Some(page) = shown_page(window, cx) {
        page.update(cx, |page, cx| page.show_file_history(path.to_path_buf(), line, cx));
    }
}

/// Show one file of an agent's change set in the Changes view.
pub fn show_agent_change(set: Entity<ChangeSet>, file: crate::changes::FileId, window: &mut Window, cx: &mut App) {
    let path = set.read(cx).file(file).and_then(|file| file.new_path.clone().or_else(|| file.old_path.clone()));
    if let Some(path) = path {
        reveal_file(&path, None, window, cx);
    }
}

/// Show commit `id` (the blame card's and the file history's See the
/// change) in the Changes view.
pub fn show_commit(id: String, window: &mut Window, cx: &mut App) {
    if let Some(page) = shown_page(window, cx) {
        page.update(cx, |page, cx| page.open_commit_id(&id, cx));
    }
}

/// Show pull request `number`'s Conversation in the Changes view.
pub fn show_pull_request(number: u64, window: &mut Window, cx: &mut App) {
    if let Some(page) = shown_page(window, cx) {
        page.update(cx, |page, cx| page.open_pull(number, cx));
    }
}

impl ChangesPage {
    /// Show commit `id` in the middle, read from the repository.
    fn open_commit_id(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Ok(detail) = dove_git::log::commit_detail(&root, id) else { return };
        let commit = dove_git::log::CommitInfo {
            summary: detail.message.lines().next().unwrap_or_default().to_owned(),
            id: detail.id,
            parents: detail.parents,
            author: detail.author,
            email: detail.email,
            time: detail.time,
        };
        self.open_commit(&commit, cx);
    }
}
