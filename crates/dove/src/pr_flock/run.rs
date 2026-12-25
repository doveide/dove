//! A review run: the Flock session addressing one PR's review, its jobs
//! ([`super::jobs`]) and what each is at. The run follows its session's
//! workers: a worker tied to a job starts it, its finish queues the job's
//! commit, push and reply, which run one at a time in the background (so
//! two jobs' commits never interleave). The agent block of the session
//! draws the run as its Flock card (`panes::agent::review`).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use dove_agents::{MessageKind, Status};
use dove_git::cli::git_read;
use gpui_kit::*;

use super::jobs::{self, GitRemote, Job, JobState, PrRef};
use crate::{agents::AgentSession, github, panes::agent::flock::plain_line};

/// How long a finished worker's job waits for its result to arrive.
const RESULT_GRACE: Duration = Duration::from_millis(1500);

/// The review runs by their session.
#[derive(Default)]
struct ReviewRuns(HashMap<EntityId, Entity<ReviewRun>>);

impl Global for ReviewRuns {}

/// What [`prepare`] made ready for a run.
pub struct Prepared {
    pub pr: PrRef,
    pub jobs: Vec<Job>,
    /// The detached worktree of the PR's head.
    pub tree: PathBuf,
    /// The remote the PR's branch is on.
    pub remote: String,
    /// The lead's brief, attached to the prompt.
    pub brief: PathBuf,
}

/// Get PR `number` of the project at `root` ready for Flock: its unresolved
/// threads as jobs, its head fetched and checked out (detached) in dove's
/// own worktree, and the brief written. Blocking: git and `gh`.
pub fn prepare(root: &Path, number: u64) -> Result<Prepared> {
    let detail = github::pr(root, number).map_err(|err| anyhow!("{err}"))?;
    let pr = PrRef { number, title: detail.summary.title.clone(), head: detail.summary.head.clone() };
    let jobs = jobs::jobs_of(&detail.threads);
    if jobs.is_empty() {
        bail!("#{number} has no unresolved review threads");
    }
    let (_, head) = github::fetch(root, &detail).context("fetching the PR")?;
    let (owner, name) = github::repo(root).map_err(|err| anyhow!("{err}"))?;
    let remote = github::remote_for(&git_read(root, &["remote", "-v"]).unwrap_or_default(), &owner, &name);
    // Pushes go to the PR's own branch, so it has to be a branch of this
    // repository (a fork's isn't) and where GitHub says its head is.
    let listed =
        git_read(root, &["ls-remote", &remote, &format!("refs/heads/{}", pr.head)]).context("asking the remote for the PR's branch")?;
    let tip = listed.split_whitespace().next().unwrap_or_default();
    if tip.is_empty() {
        bail!("#{number}'s branch {} isn't on {remote} (a fork?): dove can only push to this repository's branches", pr.head);
    }
    if tip != head {
        bail!("{} moved on {remote} since GitHub last saw it; try again in a moment", pr.head);
    }
    let dir = runs_dir(root);
    let tree = dir.join(format!("pr-{number}"));
    jobs::checkout(root, &tree, &head)?;
    let brief = dir.join(format!("pr-{number}-review.md"));
    std::fs::write(&brief, jobs::brief(&pr, &jobs)).context("writing the brief")?;
    Ok(Prepared { pr, jobs, tree, remote, brief })
}

/// Where the project at `root` keeps its review runs' worktrees and briefs:
/// dove's local data, outside the repository (agents' tools pass `.git`
/// by), one folder per project.
fn runs_dir(root: &Path) -> PathBuf {
    let key = root.to_string_lossy().replace('\\', "/").to_lowercase();
    // FNV-1a: the same folder every run.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    let name = root.file_name().map_or_else(|| "project".into(), |name| name.to_string_lossy().into_owned());
    dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("pr-runs").join(format!("{name}-{:08x}", hash as u32))
}

pub struct ReviewRun {
    pub pr: PrRef,
    pub jobs: Vec<Job>,
    root: PathBuf,
    tree: PathBuf,
    remote: String,
    session: WeakEntity<AgentSession>,
    /// The lead has worked since the run began (before that, no worker
    /// started is no news).
    started: bool,
    /// Jobs whose workers finished, waiting for their commit and push.
    queue: VecDeque<usize>,
    /// Jobs that already waited for their worker's result to arrive.
    waited: HashSet<usize>,
    finishing: Option<Task<()>>,
    /// Nothing is committed, pushed or replied until you say so: the
    /// finished jobs wait (the Changes view's "Push and reply").
    held: bool,
    _subscriptions: Vec<Subscription>,
}

impl ReviewRun {
    /// The run of `prepared` in `session`, kept alive as long as the
    /// session is.
    pub fn register(root: PathBuf, prepared: Prepared, session: &Entity<AgentSession>, cx: &mut App) -> Entity<Self> {
        let run = cx.new(|cx| {
            let subscriptions = vec![cx.subscribe(session, |this: &mut Self, _, _: &crate::agents::AgentSessionEvent, cx| this.sync(cx))];
            Self {
                pr: prepared.pr,
                jobs: prepared.jobs,
                root,
                tree: prepared.tree,
                remote: prepared.remote,
                session: session.downgrade(),
                started: false,
                queue: VecDeque::new(),
                waited: HashSet::new(),
                finishing: None,
                held: true,
                _subscriptions: subscriptions,
            }
        });
        let id = session.entity_id();
        cx.default_global::<ReviewRuns>().0.insert(id, run.clone());
        cx.observe_release(session, move |_, cx| {
            cx.default_global::<ReviewRuns>().0.remove(&id);
        })
        .detach();
        run
    }

    /// The run for pull request `number`, and its session.
    pub fn for_pr(number: u64, cx: &App) -> Option<(Entity<AgentSession>, Entity<Self>)> {
        cx.try_global::<ReviewRuns>()?
            .0
            .values()
            .filter(|run| run.read(cx).pr.number == number)
            .find_map(|run| Some((run.read(cx).session.upgrade()?, run.clone())))
    }

    /// Whether finished jobs wait for you to let them push.
    pub fn held(&self) -> bool {
        self.held
    }

    /// Let the finished jobs (and those to come) commit, push and reply.
    pub fn approve(&mut self, cx: &mut Context<Self>) {
        self.held = false;
        cx.notify();
        self.drain(cx);
    }

    /// Follow the session: tie its workers to jobs and move each job on.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else { return };
        let session = session.read(cx);
        let mut changed = false;
        self.started |= session.is_working() || !session.subagents().is_empty();
        for agent in session.subagents() {
            let Some(ix) = jobs::job_of(&self.jobs, &agent.name, &agent.task) else { continue };
            let job = &mut self.jobs[ix];
            if job.worker != agent.name {
                // Flock named it otherwise: the card and its edits go by
                // the name it runs under.
                job.worker = agent.name.clone();
                changed = true;
            }
            let next = match (&job.state, &agent.status) {
                (JobState::Queued | JobState::Working, Status::Starting | Status::Working | Status::NeedsYou) => JobState::Working,
                (JobState::Queued | JobState::Working, Status::Done | Status::Idle | Status::Exited) => {
                    self.queue.push_back(ix);
                    JobState::Finishing
                }
                (JobState::Queued | JobState::Working, Status::Failed(error)) => JobState::Failed(format!("The worker failed: {error}")),
                (state, _) => state.clone(),
            };
            if next != job.state {
                job.state = next;
                changed = true;
            }
        }
        // The lead stopped with jobs nobody took.
        let lead_stopped = match session.status() {
            Status::Failed(error) => Some(format!("The task stopped: {error}")),
            Status::Exited => Some("The task stopped".to_string()),
            _ if self.started && !session.is_busy() && crate::panes::agent::flock::running_workers(session.subagents()) == 0 => {
                Some("No worker was started for this thread".to_string())
            }
            _ => None,
        };
        if let Some(reason) = lead_stopped {
            for job in &mut self.jobs {
                if matches!(job.state, JobState::Queued) || (matches!(job.state, JobState::Working) && !session.is_live()) {
                    job.state = JobState::Failed(reason.clone());
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
        self.drain(cx);
    }

    /// Commit, push and reply for the next finished job, unless one is
    /// being finished.
    fn drain(&mut self, cx: &mut Context<Self>) {
        if self.finishing.is_some() || self.held {
            return;
        }
        let Some(ix) = self.queue.pop_front() else { return };
        let Some(session) = self.session.upgrade() else { return };
        let job = self.jobs[ix].clone();
        let (edited, result) = {
            let session = session.read(cx);
            let edited: Vec<String> = session
                .worker_edits()
                .iter()
                .filter(|edit| *edit.agent == *job.worker)
                .flat_map(|edit| edit.call.locations.iter())
                .filter_map(|path| jobs::relative(&self.tree, path))
                .collect();
            let result = session
                .messages()
                .iter()
                .rev()
                .find(|message| message.kind == MessageKind::Result && *message.from == *job.worker)
                .map(|message| plain_line(&message.body));
            (edited, result)
        };
        // A worker's status can say it finished before its result (what
        // the reply says) has arrived: give it a moment, once.
        if result.is_none() && self.waited.insert(ix) {
            self.queue.push_front(ix);
            self.finishing = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RESULT_GRACE).await;
                let _ = this.update(cx, |this, cx| {
                    this.finishing = None;
                    this.drain(cx);
                });
            }));
            return;
        }
        let summary = result.unwrap_or_default();
        let alone = jobs::alone(&self.jobs, ix);
        let mut remote =
            GitRemote { tree: self.tree.clone(), root: self.root.clone(), remote: self.remote.clone(), head: self.pr.head.clone() };
        let work = cx.background_executor().spawn(async move { jobs::finish(&mut remote, &job, &edited, alone, &summary) });
        self.finishing = Some(cx.spawn(async move |this, cx| {
            let state = work.await;
            let _ = this.update(cx, |this, cx| {
                if let JobState::Failed(reason) = &state {
                    log::warn!("review job {} of #{}: {reason}", ix + 1, this.pr.number);
                }
                this.jobs[ix].state = state;
                this.finishing = None;
                cx.notify();
                this.drain(cx);
            });
        }));
        cx.notify();
    }
}
