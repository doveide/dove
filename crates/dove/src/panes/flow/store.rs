//! The board's store: one per window's project, shared by the board and
//! the card pane. It loads git, `TODO.md` and GitHub in the background,
//! keeps the local build, check and test results per branch, plans the
//! transitions a drag asks for, and runs them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Utc};
use dove_build::{Job, System};
use gpui_kit::*;

use super::{
    gh::{self, Check, CheckState, GhStatus, PrState},
    git::{self, Commit, LocalRepo},
    model::{self, Card, Column, Me, Origin, Sources, Workflow},
    todo::{self, TodoEntry},
};
use crate::{
    agents::{AgentSession, AgentStore},
    chrome::confirm::Confirm,
    panes::{build, problems},
    project::{NoticeLevel, Project},
    workspace::notify,
};

/// How often GitHub is asked again while the board is open.
const POLL: Duration = Duration::from_secs(60);
/// How many done cards the Merged column keeps.
const MERGED_LIMIT: usize = 8;

/// Everything the board shows, from one load.
#[derive(Clone, Debug)]
pub struct Board {
    pub root: PathBuf,
    pub local: LocalRepo,
    pub gh: GhStatus,
    /// Why GitHub's pull requests or issues could not be read.
    pub gh_error: Option<String>,
    pub cards: Vec<Card>,
    pub workflow: Workflow,
    /// GitHub Actions workflows that run on pull requests.
    pub ci: Vec<String>,
    /// The sprint: GitHub's next open milestone.
    pub milestone: Option<String>,
    /// `TODO.md` exists.
    pub todo_file: bool,
    /// The repository's most common kind of source file, for cards whose
    /// work touches no file yet.
    pub sample_file: Option<String>,
    pub loaded_at: DateTime<Utc>,
}

impl Board {
    pub fn card(&self, key: &str) -> Option<&Card> {
        self.cards.iter().find(|card| card.key == key)
    }

    pub fn column(&self, column: Column) -> impl Iterator<Item = &Card> {
        self.cards.iter().filter(move |card| card.column == column)
    }

    /// GitHub is signed in and the folder is a GitHub repository.
    pub fn github(&self) -> bool {
        self.gh.repo().is_some()
    }

    /// The header's sources: "TODO.md + GitHub".
    pub fn sources_label(&self) -> String {
        let local = if self.todo_file { "TODO.md" } else { "git" };
        if self.github() { format!("{local} + GitHub") } else { format!("{local} · local") }
    }
}

/// Read everything in the background.
fn load(root: &Path, dirty: &[String], files: &[String]) -> Board {
    let gh = gh::status(root);
    let (prs, issues, gh_error) = match gh.repo() {
        Some(_) => match gh::load(root) {
            Ok((prs, issues)) => (prs, issues, None),
            Err(err) => (Vec::new(), Vec::new(), Some(format!("{err:#}"))),
        },
        None => (Vec::new(), Vec::new(), None),
    };
    let milestone = gh.repo().and_then(|repo| gh::milestone(root, repo));
    let local = git::load(root, gh.repo().and_then(|repo| repo.default_branch.as_deref())).unwrap_or_default();
    let todo_text = std::fs::read_to_string(root.join(todo::FILE_NAME)).ok();
    let todos: Vec<TodoEntry> = todo_text.as_deref().map(todo::parse).unwrap_or_default();
    let workflow = Workflow::load(root);
    let ci = model::pr_workflows(root);
    let me = Me {
        login: gh.login().map(str::to_string),
        name: local.user_name.clone(),
        email: local.user_email.clone(),
    };
    let cards = model::build_cards(&Sources {
        local: Some(&local),
        prs: &prs,
        issues: &issues,
        todos: &todos,
        me,
        dirty_files: dirty,
        merged_limit: MERGED_LIMIT,
    });
    // Source files only: not docs, configs or lockfiles.
    let sources: Vec<String> = files
        .iter()
        .filter(|file| {
            !matches!(
                Path::new(file.as_str()).extension().and_then(|ext| ext.to_str()),
                Some("md" | "txt" | "json" | "toml" | "yml" | "yaml" | "lock" | "png" | "svg" | "jpg" | "ico" | "xml")
            )
        })
        .take(20_000)
        .cloned()
        .collect();
    Board {
        root: root.to_path_buf(),
        sample_file: model::dominant_file(&sources),
        local,
        gh,
        gh_error,
        cards,
        workflow,
        ci,
        milestone,
        todo_file: todo_text.is_some(),
        loaded_at: Utc::now(),
    }
}

/// What a local run is called on the board: "cargo check", "ctest".
pub fn check_name(system: &System, job: Job) -> String {
    match (system, job) {
        (System::Cargo, Job::Build) => "cargo build".into(),
        (System::Cargo, Job::Check) => "cargo check".into(),
        (System::Cargo, Job::Test) => "cargo test".into(),
        (System::CMake { .. }, Job::Test) => "ctest".into(),
        (System::CMake { .. }, _) => "cmake build".into(),
        (System::Ninja, Job::Test) => "ninja test".into(),
        (System::Ninja, _) => "ninja".into(),
        (System::Make, Job::Test) => "make test".into(),
        (System::Make, _) => "make".into(),
        (System::Go, Job::Build) => "go build".into(),
        (System::Go, Job::Check) => "go vet".into(),
        (System::Go, Job::Test) => "go test".into(),
        (System::Node { manager, .. }, Job::Build) => format!("{manager} run build"),
        (System::Node { manager, .. }, Job::Check) => format!("{manager} run lint"),
        (System::Node { manager, .. }, Job::Test) => format!("{manager} test"),
    }
}

/// One thing a transition does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Create `name` from `base` and check it out.
    StartBranch { name: String, base: String },
    /// Create `name` at HEAD, taking the uncommitted changes along.
    BranchHere { name: String },
    /// Push `branch` to `remote` and open a pull request into `base`.
    OpenPr {
        branch: String,
        base: String,
        remote: String,
        title: String,
        body: String,
        draft: bool,
    },
    /// Mark draft PR `number` ready for review.
    Ready { number: u64 },
    /// Ask `reviewers` (comma-separated logins) to review PR `number`.
    RequestReview { number: u64, reviewers: String },
    /// Merge PR `number`, then close what it finishes.
    MergePr {
        number: u64,
        method: String,
        issue: Option<u64>,
        todo_line: Option<usize>,
    },
    /// Squash `branch` into `base` locally, then check off the item.
    MergeLocal {
        branch: String,
        base: String,
        message: String,
        todo_line: Option<usize>,
    },
    DeleteBranch { branch: String, force: bool },
    SwitchBranch { branch: String },
    /// Close or reopen the issue / check or uncheck the `TODO.md` item.
    SetDone {
        issue: Option<u64>,
        todo_line: Option<usize>,
        done: bool,
    },
}

/// A transition, as the drag tooltip and the confirmation describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub step: Step,
    /// "Move to Review".
    pub title: String,
    /// "Pushes feat/142-batch and opens a draft PR into main that runs ci.yml".
    pub detail: String,
    /// Whether to ask first: the step changes something outside this
    /// machine or throws work away.
    pub confirm: bool,
}

fn todo_line(card: &Card) -> Option<usize> {
    match card.origin {
        Origin::Todo { line } => Some(line),
        _ => None,
    }
}

/// What moving `card` to `to` does, or why it can't move there.
pub fn plan(card: &Card, to: Column, board: &Board) -> Result<Plan, String> {
    let from = card.column;
    let base = board.local.default_branch.clone();
    let title = format!("Move to {}", to.label());
    let current = board.local.current.as_deref();
    let item = |card: &Card| match card.issue_number() {
        Some(number) => format!("issue #{number}"),
        None => card.id.clone(),
    };
    match (from, to) {
        _ if from == to => Err(String::new()),
        (Column::Backlog, Column::InProgress) => {
            let name = board.workflow.branch_for(card.branch_id().as_deref(), &card.title);
            Ok(Plan {
                detail: format!("Creates branch {name} from {base} and switches to it"),
                step: Step::StartBranch { name, base },
                title,
                confirm: false,
            })
        }
        (Column::Backlog, Column::Review) => Err("Start a branch first: move it to In progress".into()),
        (Column::Backlog, Column::Merged) | (Column::Merged, Column::Backlog)
            if card.branch_name.is_none() && card.pr.is_none() =>
        {
            let done = to == Column::Merged;
            let issue = card.issue_number();
            let detail = match (issue, done) {
                (Some(number), true) => format!("Closes issue #{number} on GitHub"),
                (Some(number), false) => format!("Reopens issue #{number} on GitHub"),
                (None, true) => format!("Checks off {} in TODO.md", card.id),
                (None, false) => format!("Unchecks {} in TODO.md", card.id),
            };
            Ok(Plan {
                step: Step::SetDone {
                    issue,
                    todo_line: todo_line(card),
                    done,
                },
                title: if done { "Mark as done".into() } else { title },
                detail,
                confirm: issue.is_some(),
            })
        }
        (Column::InProgress, Column::Backlog) => match (&card.origin, &card.branch) {
            (Origin::WorkingTree, _) => Err("Commit or discard the changes instead".into()),
            (_, Some(branch)) if current == Some(branch.name.as_str()) => {
                Err(format!("{} is checked out: switch to {base} first", branch.name))
            }
            (_, Some(branch)) => Ok(Plan {
                detail: if branch.ahead > 0 {
                    format!(
                        "Deletes branch {} and its {} {}",
                        branch.name,
                        branch.ahead,
                        if branch.ahead == 1 { "commit" } else { "commits" }
                    )
                } else {
                    format!("Deletes the empty branch {}", branch.name)
                },
                step: Step::DeleteBranch {
                    branch: branch.name.clone(),
                    force: branch.ahead > 0,
                },
                title,
                confirm: true,
            }),
            _ => Err("Its branch isn't local".into()),
        },
        (Column::InProgress, Column::Review) => {
            let Some(branch) = &card.branch else {
                return Err(if card.origin == Origin::WorkingTree {
                    "Move the changes to a branch first".into()
                } else {
                    "Its branch isn't local".into()
                });
            };
            if !board.github() {
                return Err(match &board.gh {
                    GhStatus::Ready { .. } => "Publish the repository to GitHub to open pull requests".into(),
                    _ => "Connect GitHub to open pull requests".into(),
                });
            }
            if branch.ahead == 0 {
                return Err(format!("{} has no commits to review yet", branch.name));
            }
            let Some(remote) = board.local.remote.clone() else {
                return Err("The repository has no remote to push to".into());
            };
            let draft = board.workflow.draft;
            let pr = if draft { "a draft PR" } else { "a PR" };
            let detail = match board.ci.as_slice() {
                [] => format!("Pushes {} and opens {pr} into {base}", branch.name),
                [one] => format!("Pushes {} and opens {pr} into {base} that runs {one}", branch.name),
                many => format!("Pushes {} and opens {pr} into {base} that runs {}", branch.name, many.join(", ")),
            };
            let mut body = match card.issue_number() {
                Some(number) => format!("Closes #{number}"),
                None => String::new(),
            };
            if !card.description.is_empty() && card.issue_number().is_none() {
                body.push_str(&card.description);
            }
            let title = match card.origin {
                Origin::Branch => branch.subject.clone(),
                _ => card.title.clone(),
            };
            Ok(Plan {
                step: Step::OpenPr {
                    branch: branch.name.clone(),
                    base,
                    remote,
                    title,
                    body,
                    draft,
                },
                title: "Move to Review".into(),
                detail,
                confirm: true,
            })
        }
        (Column::InProgress, Column::Merged) => {
            if board.github() {
                return Err("Open a pull request first: move it to Review".into());
            }
            let Some(branch) = &card.branch else {
                return Err("Move the changes to a branch first".into());
            };
            if branch.ahead == 0 {
                return Err(format!("{} has nothing to merge", branch.name));
            }
            let close = board.workflow.close_issue;
            let method = "Squashes";
            let mut detail = format!("{method} {} into {base}", branch.name);
            if close && card.issue_number().is_none() && todo_line(card).is_some() {
                detail.push_str(&format!(" and checks off {}", card.id));
            }
            let message = match &card.origin {
                Origin::Todo { .. } | Origin::Issue(_) => format!("{} ({})", card.title, card.id),
                _ => branch.subject.clone(),
            };
            Ok(Plan {
                step: Step::MergeLocal {
                    branch: branch.name.clone(),
                    base,
                    message,
                    todo_line: if close { todo_line(card) } else { None },
                },
                title,
                detail,
                confirm: true,
            })
        }
        (Column::Review, Column::Merged) => {
            let Some(pr) = card.pr.as_ref().filter(|pr| pr.state == PrState::Open) else {
                return Err("It has no open pull request".into());
            };
            if pr.draft {
                return Err(format!("PR #{} is a draft: mark it ready first", pr.number));
            }
            let method = board.workflow.merge_method().to_string();
            let close = board.workflow.close_issue;
            let verb = match method.as_str() {
                "merge" => "Merges",
                "rebase" => "Rebases",
                _ => "Squash-merges",
            };
            let mut detail = format!("{verb} #{} into {}", pr.number, pr.base);
            let issue = card.issue_number().filter(|_| close);
            if close && (issue.is_some() || todo_line(card).is_some()) {
                detail.push_str(&format!(" and closes {}", item(card)));
            }
            let failing = model::failing(&pr.checks);
            if failing > 0 {
                detail.push_str(&format!(
                    " ({failing} {} failing)",
                    if failing == 1 { "check" } else { "checks" }
                ));
            }
            Ok(Plan {
                step: Step::MergePr {
                    number: pr.number,
                    method,
                    issue,
                    todo_line: if close { todo_line(card) } else { None },
                },
                // The card's button says Merge, and so does its question.
                title: format!("Merge #{}", pr.number),
                detail,
                confirm: true,
            })
        }
        (Column::Review, _) => Err("Close the pull request on GitHub to move it back".into()),
        (Column::Merged, _) => Err("Merged work stays merged".into()),
        (Column::Backlog, Column::Merged) => Err("It has a branch: merge that instead".into()),
        (Column::InProgress, Column::InProgress) | (Column::Backlog, Column::Backlog) => Err(String::new()),
    }
}

/// The local checks of one branch, by name.
type LocalChecks = HashMap<String, Vec<Check>>;

/// A continuation after a step: start an agent on the new branch.
pub type Then = Box<dyn FnOnce(&mut Window, &mut App)>;

/// A step in flight on a card, for its busy state.
#[derive(Clone, Debug)]
pub struct Busy {
    pub label: SharedString,
}

pub struct FlowStore {
    project: Entity<Project>,
    root: Option<PathBuf>,
    board: Option<Arc<Board>>,
    loading: bool,
    load_task: Option<Task<()>>,
    queued: bool,
    /// What the project's git state looked like at the last load.
    signature: u64,
    local_checks: LocalChecks,
    /// The build run being tracked: its id, branch and check name.
    tracked_run: Option<(u64, String, String)>,
    busy: HashMap<String, Busy>,
    /// The card the card pane shows.
    selected: Option<String>,
    /// What to do once a card's step succeeded (start an agent on it).
    after: HashMap<String, Then>,
    commits: HashMap<String, (String, Arc<Vec<Commit>>)>,
    commit_tasks: HashMap<String, Task<()>>,
    _poll: Task<()>,
    _subscriptions: Vec<Subscription>,
}

struct FlowGlobal(Entity<FlowStore>);

impl Global for FlowGlobal {}

/// The board store for `project` (made on first use).
pub fn store(project: &Entity<Project>, cx: &mut App) -> Entity<FlowStore> {
    if let Some(global) = cx.try_global::<FlowGlobal>()
        && global.0.read(cx).project == *project
    {
        return global.0.clone();
    }
    let store = cx.new(|cx| FlowStore::new(project.clone(), cx));
    cx.set_global(FlowGlobal(store.clone()));
    store
}

/// The board's sprint (GitHub's next open milestone) once `project`'s board
/// is read: the Flow view's crumb.
pub fn sprint(project: &Entity<Project>, cx: &App) -> Option<String> {
    let store = cx.try_global::<FlowGlobal>()?.0.read(cx);
    if store.project != *project {
        return None;
    }
    store.board()?.milestone.clone()
}

fn signature(project: &Project) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    project.git_root().hash(&mut hasher);
    if let Some(git) = project.git() {
        git.branch.name.hash(&mut hasher);
        (git.branch.ahead, git.branch.behind, git.branch.detached).hash(&mut hasher);
        for file in &git.files {
            file.path.hash(&mut hasher);
        }
    }
    hasher.finish()
}

impl FlowStore {
    fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let builds = build::builds(cx);
        let subscriptions = vec![
            cx.observe(&project, |this, project, cx| {
                let signature = signature(project.read(cx));
                if signature != this.signature {
                    this.refresh(cx);
                }
            }),
            cx.subscribe(&builds, |this, _, event: &build::BuildsEvent, cx| this.build_finished(*event, cx)),
            cx.observe(&builds, |this, _, cx| this.build_changed(cx)),
            cx.observe(&AgentStore::global(cx), |_, _, cx| cx.notify()),
        ];
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    return;
                }
            }
        });
        let mut this = Self {
            project,
            root: None,
            board: None,
            loading: false,
            load_task: None,
            queued: false,
            signature: 0,
            local_checks: HashMap::new(),
            tracked_run: None,
            busy: HashMap::new(),
            selected: None,
            after: HashMap::new(),
            commits: HashMap::new(),
            commit_tasks: HashMap::new(),
            _poll: poll,
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    pub fn board(&self) -> Option<&Arc<Board>> {
        self.board.as_ref()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// The git root, once the project has one.
    pub fn root(&self, cx: &App) -> Option<PathBuf> {
        self.project.read(cx).git_root().map(Path::to_path_buf)
    }

    pub fn project(&self) -> &Entity<Project> {
        &self.project
    }

    pub fn busy(&self, key: &str) -> Option<&Busy> {
        self.busy.get(key)
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Show `key` in the card pane (`None` when it closes).
    pub fn select(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        if self.selected != key {
            self.selected = key;
            cx.notify();
        }
    }

    /// The selected card, from the latest load.
    pub fn selected_card(&self) -> Option<&Card> {
        self.board.as_ref()?.card(self.selected.as_deref()?)
    }

    /// Load everything again (a load in flight finishes first).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.load_task.is_some() {
            self.queued = true;
            return;
        }
        let project = self.project.read(cx);
        let signature = signature(project);
        let root = project.git_root().map(Path::to_path_buf);
        let dirty: Vec<String> = project
            .git()
            .map(|git| git.files.iter().map(|file| file.path.clone()).collect())
            .unwrap_or_default();
        let files = project.files().clone();
        self.signature = signature;
        let Some(root) = root else {
            self.root = None;
            self.board = None;
            cx.notify();
            return;
        };
        if self.root.as_ref() != Some(&root) {
            self.root = Some(root.clone());
            self.board = None;
            self.local_checks.clear();
            self.commits.clear();
        }
        self.loading = true;
        cx.notify();
        let work = cx
            .background_executor()
            .spawn(async move { load(&root, &dirty, &files) });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let board = work.await;
            let _ = this.update(cx, |this, cx| {
                this.load_task = None;
                this.loading = false;
                if this.root.as_deref() == Some(board.root.as_path()) {
                    this.board = Some(Arc::new(board));
                }
                if std::mem::take(&mut this.queued) {
                    this.refresh(cx);
                }
                cx.notify();
            });
        }));
    }

    /// The local build, check and test results on `branch`.
    pub fn local_checks(&self, branch: &str) -> Option<&[Check]> {
        self.local_checks.get(branch).map(Vec::as_slice)
    }

    /// `card`'s checks: its PR's CI, else the local runs on its branch.
    pub fn checks<'a>(&'a self, card: &'a Card) -> &'a [Check] {
        let local = card.branch_name.as_deref().and_then(|branch| self.local_checks(branch));
        model::card_checks(card, local)
    }

    fn current_branch(&self, cx: &App) -> Option<String> {
        self.project
            .read(cx)
            .git()
            .filter(|git| !git.branch.detached)
            .map(|git| git.branch.name.clone())
    }

    fn check_name_for(&self, job: Job) -> Option<String> {
        let root = self.root.as_ref()?;
        dove_build::detect(root).map(|project| check_name(&project.system, job))
    }

    fn upsert_check(&mut self, branch: String, check: Check) {
        let checks = self.local_checks.entry(branch).or_default();
        match checks.iter_mut().find(|existing| existing.name == check.name) {
            Some(existing) => *existing = check,
            None => checks.push(check),
        }
    }

    /// A build, check or test started: show it pending on the branch.
    fn build_changed(&mut self, cx: &mut Context<Self>) {
        let builds = build::builds(cx);
        let Some((id, job)) = builds
            .read(cx)
            .run()
            .filter(|_| builds.read(cx).is_running())
            .map(|run| (run.id, run.job))
        else {
            return;
        };
        if self.tracked_run.as_ref().is_some_and(|(tracked, ..)| *tracked == id) {
            return;
        }
        let (Some(branch), Some(name)) = (self.current_branch(cx), self.check_name_for(job)) else {
            return;
        };
        self.tracked_run = Some((id, branch.clone(), name.clone()));
        self.upsert_check(
            branch,
            Check {
                name,
                state: CheckState::Pending,
                detail: Some("running".into()),
                url: None,
            },
        );
        cx.notify();
    }

    /// A run ended: record how it went on the branch it ran on.
    fn build_finished(&mut self, event: build::BuildsEvent, cx: &mut Context<Self>) {
        let build::BuildsEvent::Finished {
            run,
            success,
            diagnostics,
        } = event;
        let tracked = self.tracked_run.take().filter(|(id, ..)| *id == run);
        let (branch, name) = match tracked {
            Some((_, branch, name)) => (branch, name),
            None => {
                let job = build::builds(cx).read(cx).run().filter(|r| r.id == run).map(|r| r.job);
                let (Some(branch), Some(name)) = (self.current_branch(cx), job.and_then(|job| self.check_name_for(job)))
                else {
                    return;
                };
                (branch, name)
            }
        };
        let detail = if success {
            Some(match diagnostics {
                0 => "passed".to_string(),
                1 => "1 warning".to_string(),
                n => format!("{n} warnings"),
            })
        } else {
            let root = self.root.clone();
            problems::store(cx)
                .read(cx)
                .next(None, true)
                .map(|(path, line, _)| {
                    let shown = root
                        .as_deref()
                        .and_then(|root| path.strip_prefix(root).ok())
                        .unwrap_or(&path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    format!("{shown}:{line}")
                })
                .or(Some("failed".into()))
        };
        self.upsert_check(
            branch,
            Check {
                name,
                state: if success { CheckState::Pass } else { CheckState::Fail },
                detail,
                url: None,
            },
        );
        cx.notify();
    }

    /// The commits `branch` adds (or the latest, on the default branch),
    /// loaded on first ask.
    pub fn commits(&mut self, branch: &str, tip: &str, cx: &mut Context<Self>) -> Option<Arc<Vec<Commit>>> {
        if let Some((seen, commits)) = self.commits.get(branch)
            && seen == tip
        {
            return Some(commits.clone());
        }
        if self.commit_tasks.contains_key(branch) {
            return self.commits.get(branch).map(|(_, commits)| commits.clone());
        }
        let (root, base) = (self.root.clone()?, self.board.as_ref()?.local.default_branch.clone());
        let name = branch.to_string();
        let tip = tip.to_string();
        let work = cx.background_executor().spawn({
            let name = name.clone();
            async move { git::commits(&root, &base, &name, 20) }
        });
        self.commit_tasks.insert(
            name.clone(),
            cx.spawn(async move |this, cx| {
                let commits = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.commit_tasks.remove(&name);
                    this.commits.insert(name, (tip, Arc::new(commits)));
                    cx.notify();
                });
            }),
        );
        self.commits.get(branch).map(|(_, commits)| commits.clone())
    }

    /// The agent sessions working on `card`'s branch: in its worktree, or
    /// in the main one while the branch is checked out there.
    pub fn agents(&self, card: &Card, cx: &App) -> Vec<Entity<AgentSession>> {
        let (Some(board), Some(branch)) = (self.board.as_ref(), card.branch_name.as_deref()) else {
            return Vec::new();
        };
        let current = board.local.current.as_deref();
        AgentStore::read_global(cx)
            .sessions()
            .iter()
            .filter(|session| {
                let cwd = session.read(cx).cwd();
                let in_tree = board
                    .local
                    .branches
                    .iter()
                    .find(|candidate| candidate.worktree.as_deref().is_some_and(|tree| cwd.starts_with(tree)));
                match in_tree {
                    Some(tree) => tree.name == branch,
                    None => cwd.starts_with(&board.root) && current == Some(branch),
                }
            })
            .cloned()
            .collect()
    }

    /// Run `plan` for `card`, asking first when it says so.
    pub fn perform(&mut self, card: &Card, plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        let key = card.key.clone();
        if self.busy.contains_key(&key) {
            return;
        }
        if plan.confirm {
            let answer = Confirm::new(format!("{}?", plan.title))
                .detail(format!("{}.", plan.detail))
                .choice(plan.title.clone())
                .cancel("Cancel")
                .ask(window, cx);
            cx.spawn_in(window, async move |this, cx| {
                let confirmed = answer.await == Some(0);
                let _ = this.update_in(cx, |this, window, cx| {
                    if confirmed {
                        this.run(key, plan, window, cx);
                    } else {
                        this.after.remove(&key);
                    }
                });
            })
            .detach();
        } else {
            self.run(key, plan, window, cx);
        }
    }

    /// [`Self::perform`], then `then` once the step succeeded.
    pub fn perform_then(&mut self, card: &Card, plan: Plan, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.contains_key(&card.key) {
            return;
        }
        self.after.insert(card.key.clone(), then);
        self.perform(card, plan, window, cx);
    }

    fn run(&mut self, key: String, plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.busy.insert(
            key.clone(),
            Busy {
                label: plan.title.clone().into(),
            },
        );
        cx.notify();
        let step = plan.step.clone();
        let work = cx.background_executor().spawn(async move { execute(&root, &step) });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy.remove(&key);
                let then = this.after.remove(&key);
                match result {
                    Ok(message) => {
                        notify(window, cx, NoticeLevel::Success, message);
                        if let Some(then) = then {
                            then(window, cx);
                        }
                    }
                    Err(err) => notify(window, cx, NoticeLevel::Error, format!("{}: {err:#}", plan.title)),
                }
                this.project.update(cx, |project, cx| project.refresh_git(cx));
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Check or uncheck item `index` of `card`'s checklist: its `TODO.md`
    /// line, or the task list in the issue's (or PR's) body on GitHub.
    pub fn toggle_subtask(&mut self, card: &Card, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(subtask) = card.subtasks.get(index) else {
            return;
        };
        let done = !subtask.done;
        let step = match (subtask.line, &card.origin, &card.pr) {
            (Some(line), ..) => Step::SetDone {
                issue: None,
                todo_line: Some(line),
                done,
            },
            _ => return self.toggle_remote_task(card, index, done, window, cx),
        };
        self.run(
            card.key.clone(),
            Plan {
                step,
                title: if done { "Check off".into() } else { "Uncheck".into() },
                detail: subtask.text.clone(),
                confirm: false,
            },
            window,
            cx,
        );
    }

    fn toggle_remote_task(&mut self, card: &Card, index: usize, done: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = match (&card.origin, &card.pr) {
            (Origin::Issue(number), _) => ("issue", *number),
            (_, Some(pr)) => ("pr", pr.number),
            _ => return,
        };
        let Some(root) = self.root.clone() else { return };
        let key = card.key.clone();
        self.busy.insert(key.clone(), Busy { label: "Saving".into() });
        cx.notify();
        let work = cx.background_executor().spawn(async move { gh::set_task(&root, target.0, target.1, index, done) });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy.remove(&key);
                if let Err(err) = result {
                    notify(window, cx, NoticeLevel::Error, format!("Couldn't update the task list: {err:#}"));
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Add a work item: to `TODO.md`, or as a GitHub issue (`github`).
    pub fn add_item(&mut self, title: String, github: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        self.busy.insert("new".into(), Busy { label: "Adding".into() });
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            if github {
                gh::create_issue(&root, &title).map(|url| format!("Opened {url}"))
            } else {
                let path = root.join(todo::FILE_NAME);
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                std::fs::write(&path, todo::append(&text, &title, &[]))?;
                Ok(format!("Added “{title}” to TODO.md"))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy.remove("new");
                match result {
                    Ok(message) => notify(window, cx, NoticeLevel::Success, message),
                    Err(err) => notify(window, cx, NoticeLevel::Error, format!("Couldn't add the item: {err:#}")),
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Run a step that isn't a column move (a new branch, mark ready,
    /// request review, switch).
    pub fn run_step(&mut self, key: &str, title: &str, step: Step, confirm: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let plan = Plan {
            step,
            title: title.to_string(),
            detail: confirm.clone().unwrap_or_default(),
            confirm: confirm.is_some(),
        };
        if plan.confirm {
            let key = key.to_string();
            let answer = Confirm::new(format!("{}?", plan.title))
                .detail(format!("{}.", plan.detail))
                .choice(plan.title.clone())
                .cancel("Cancel")
                .ask(window, cx);
            cx.spawn_in(window, async move |this, cx| {
                if answer.await == Some(0) {
                    let _ = this.update_in(cx, |this, window, cx| this.run(key, plan, window, cx));
                }
            })
            .detach();
        } else {
            self.run(key.to_string(), plan, window, cx);
        }
    }
}

/// Do `step` in `root`; the success message.
fn execute(root: &Path, step: &Step) -> anyhow::Result<String> {
    match step {
        Step::StartBranch { name, base } => {
            git::start_branch(root, name, base)?;
            Ok(format!("Switched to the new branch {name}"))
        }
        Step::BranchHere { name } => {
            git::branch_here(root, name)?;
            Ok(format!("Your changes are on the new branch {name}"))
        }
        Step::OpenPr {
            branch,
            base,
            remote,
            title,
            body,
            draft,
        } => {
            git::push(root, remote, branch)?;
            let url = gh::create_pr(root, branch, base, title, body, *draft, &[])?;
            Ok(format!("Opened {url}"))
        }
        Step::Ready { number } => {
            gh::set_ready(root, *number, false)?;
            Ok(format!("PR #{number} is ready for review"))
        }
        Step::RequestReview { number, reviewers } => {
            gh::request_review(root, *number, reviewers)?;
            Ok(format!("Asked {reviewers} to review #{number}"))
        }
        Step::MergePr {
            number,
            method,
            issue,
            todo_line,
        } => {
            gh::merge_pr(root, *number, method)?;
            if let Some(issue) = issue {
                // Usually closed by the merge already ("Closes #n").
                let _ = gh::close_issue(root, *issue);
            }
            if let Some(line) = todo_line {
                set_todo(root, *line, true)?;
            }
            Ok(format!("Merged #{number}"))
        }
        Step::MergeLocal {
            branch,
            base,
            message,
            todo_line,
        } => {
            git::squash_merge(root, base, branch, message)?;
            if let Some(line) = todo_line {
                set_todo(root, *line, true)?;
            }
            Ok(format!("Squashed {branch} into {base}"))
        }
        Step::DeleteBranch { branch, force } => {
            git::delete_branch(root, branch, *force)?;
            Ok(format!("Deleted {branch}"))
        }
        Step::SwitchBranch { branch } => {
            git::switch(root, branch)?;
            Ok(format!("Switched to {branch}"))
        }
        Step::SetDone { issue, todo_line, done } => {
            if let Some(number) = issue {
                if *done {
                    gh::close_issue(root, *number)?;
                } else {
                    gh::reopen_issue(root, *number)?;
                }
                return Ok(format!("{} #{number}", if *done { "Closed" } else { "Reopened" }));
            }
            if let Some(line) = todo_line {
                set_todo(root, *line, *done)?;
                return Ok(if *done { "Checked off in TODO.md".into() } else { "Unchecked in TODO.md".into() });
            }
            Err(anyhow::anyhow!("nothing to change"))
        }
    }
}

fn set_todo(root: &Path, line: usize, done: bool) -> anyhow::Result<()> {
    let path = root.join(todo::FILE_NAME);
    let text = std::fs::read_to_string(&path)?;
    let updated =
        todo::set_checked(&text, line, done).ok_or_else(|| anyhow::anyhow!("TODO.md changed: line {} has no checkbox", line + 1))?;
    std::fs::write(&path, updated)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // gpui_kit's glob exports a `test` macro; this keeps the built-in one.
    use core::prelude::v1::test;
    use crate::panes::flow::{
        gh::{Pr, Repo, ReviewDecision},
        git::LocalBranch,
    };

    fn board(github: bool, cards: Vec<Card>) -> Board {
        Board {
            root: PathBuf::from("."),
            local: LocalRepo {
                default_branch: "main".into(),
                current: Some("main".into()),
                remote: Some("origin".into()),
                ..LocalRepo::default()
            },
            gh: if github {
                GhStatus::Ready {
                    login: "wren".into(),
                    repo: Some(Repo {
                        name_with_owner: "o/r".into(),
                        url: String::new(),
                        default_branch: Some("main".into()),
                    }),
                }
            } else {
                GhStatus::SignedOut
            },
            gh_error: None,
            cards,
            workflow: Workflow::default(),
            ci: vec!["ci.yml".into()],
            milestone: None,
            todo_file: true,
            sample_file: None,
            loaded_at: Utc::now(),
        }
    }

    fn card(origin: Origin, column: Column) -> Card {
        Card {
            key: "k".into(),
            id: match origin {
                Origin::Issue(number) => format!("#{number}"),
                _ => "TODO-1".into(),
            },
            origin,
            title: "Batch queue submits per frame".into(),
            description: String::new(),
            subtasks: vec![],
            labels: vec![],
            person: None,
            updated: None,
            milestone: None,
            column,
            branch: None,
            branch_name: None,
            pr: None,
            url: None,
            done: false,
            icon_file: None,
            dirty: 0,
        }
    }

    fn with_branch(mut card: Card, ahead: usize) -> Card {
        let branch = LocalBranch {
            name: "feat/142-batch".into(),
            tip: "a".into(),
            upstream: None,
            gone: false,
            date: None,
            author: String::new(),
            email: String::new(),
            subject: "render: flush".into(),
            ahead,
            behind: 0,
            merged: false,
            worktree: None,
            files: vec![],
        };
        card.branch_name = Some(branch.name.clone());
        card.branch = Some(branch);
        card
    }

    #[test]
    fn plans_each_transition() {
        let gh = board(true, vec![]);
        let local = board(false, vec![]);

        let backlog = card(Origin::Issue(142), Column::Backlog);
        let start = plan(&backlog, Column::InProgress, &gh).unwrap();
        assert_eq!(
            start.step,
            Step::StartBranch {
                name: "feat/142-batch-queue-submits".into(),
                base: "main".into()
            }
        );
        assert!(!start.confirm);
        assert!(plan(&backlog, Column::Review, &gh).is_err());
        let close = plan(&backlog, Column::Merged, &gh).unwrap();
        assert_eq!(close.detail, "Closes issue #142 on GitHub");
        assert!(close.confirm);

        let todo = card(Origin::Todo { line: 3 }, Column::Backlog);
        let check = plan(&todo, Column::Merged, &local).unwrap();
        assert_eq!(check.detail, "Checks off TODO-1 in TODO.md");
        assert!(!check.confirm);

        let working = with_branch(card(Origin::Issue(142), Column::InProgress), 3);
        let review = plan(&working, Column::Review, &gh).unwrap();
        assert_eq!(review.detail, "Pushes feat/142-batch and opens a draft PR into main that runs ci.yml");
        assert!(matches!(&review.step, Step::OpenPr { body, draft: true, .. } if body == "Closes #142"));
        assert_eq!(
            plan(&working, Column::Review, &local).unwrap_err(),
            "Connect GitHub to open pull requests"
        );
        assert!(plan(&with_branch(card(Origin::Branch, Column::InProgress), 0), Column::Review, &gh).is_err());
        // Locally, In progress merges straight away; with GitHub it goes through a PR.
        assert!(plan(&working, Column::Merged, &gh).is_err());
        let squash = plan(&with_branch(card(Origin::Todo { line: 3 }, Column::InProgress), 2), Column::Merged, &local).unwrap();
        assert_eq!(squash.detail, "Squashes feat/142-batch into main and checks off TODO-1");
        let delete = plan(&working, Column::Backlog, &gh).unwrap();
        assert_eq!(delete.step, Step::DeleteBranch { branch: "feat/142-batch".into(), force: true });

        let mut in_review = with_branch(card(Origin::Issue(142), Column::Review), 3);
        in_review.pr = Some(Pr {
            number: 88,
            title: String::new(),
            state: PrState::Open,
            draft: true,
            head: "feat/142-batch".into(),
            base: "main".into(),
            author: None,
            labels: vec![],
            updated: None,
            merged_at: None,
            url: String::new(),
            review: ReviewDecision::Approved,
            checks: vec![Check {
                name: "build".into(),
                state: CheckState::Fail,
                detail: None,
                url: None,
            }],
            closes: vec![142],
            body: String::new(),
            milestone: None,
        });
        assert_eq!(
            plan(&in_review, Column::Merged, &gh).unwrap_err(),
            "PR #88 is a draft: mark it ready first"
        );
        in_review.pr.as_mut().unwrap().draft = false;
        let merge = plan(&in_review, Column::Merged, &gh).unwrap();
        assert_eq!(merge.detail, "Squash-merges #88 into main and closes issue #142 (1 check failing)");
        assert!(plan(&in_review, Column::InProgress, &gh).is_err());

        let merged = card(Origin::Issue(142), Column::Merged);
        assert_eq!(plan(&merged, Column::Backlog, &gh).unwrap().detail, "Reopens issue #142 on GitHub");
        assert!(plan(&with_branch(merged, 0), Column::Backlog, &gh).is_err());
    }

    #[test]
    fn names_local_checks() {
        assert_eq!(check_name(&System::Cargo, Job::Check), "cargo check");
        assert_eq!(check_name(&System::CMake { build_dir: None }, Job::Build), "cmake build");
        assert_eq!(check_name(&System::CMake { build_dir: None }, Job::Test), "ctest");
        assert_eq!(check_name(&System::Go, Job::Check), "go vet");
        assert_eq!(
            check_name(&System::Node { manager: "pnpm", scripts: vec![] }, Job::Check),
            "pnpm run lint"
        );
    }
}
