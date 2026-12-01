//! Address a PR's review with Flock (`design/app/pr-3-flock.png`, left):
//! each unresolved review thread becomes one job for a worker on the PR's
//! branch. When a worker finishes, dove commits what it edited, pushes the
//! commit to the PR's branch and only then replies on the thread with what
//! changed and the commit; a rejected push leaves the thread unanswered and
//! the job failed. Threads are never resolved here: the reviewer (or the
//! user, after looking) does that.
//!
//! The texts (the lead's brief, a worker's task, the commit message, the
//! reply) and the order of a job's finish are plain functions over a
//! [`Remote`], so they are tested without git or GitHub.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};

use crate::{github::Thread, panes::flow::run::{git, git_checked}};

/// What one job is at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Waiting for Flock to start its worker.
    Queued,
    /// Its worker is at it.
    Working,
    /// Its worker finished: committing, pushing, replying.
    Finishing,
    /// Committed and pushed; `reply` is the comment posted on the thread,
    /// or why it could not be.
    Pushed { sha: String, files: Vec<FileStat>, reply: Result<String, String> },
    Failed(String),
}

impl JobState {
    pub fn done(&self) -> bool {
        matches!(self, Self::Pushed { .. } | Self::Failed(_))
    }
}

/// A file a job's commit changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub path: String,
    pub added: u32,
    pub removed: u32,
}

/// One unresolved thread and the worker that addresses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// 1-based: the job's marker in its task ([`marker`]).
    pub number: usize,
    /// The worker's name, as the brief asks Flock to start it.
    pub worker: String,
    pub thread: Thread,
    pub state: JobState,
}

impl Job {
    /// Who started the thread.
    pub fn author(&self) -> &str {
        self.thread.comments.first().map_or("someone", |comment| comment.author.as_str())
    }

    /// `gutter.rs:38`: the file's name and the line the thread is on.
    pub fn place(&self) -> String {
        let name = self.thread.path.rsplit('/').next().unwrap_or(&self.thread.path);
        match self.thread.line.or(self.thread.original_line) {
            Some(line) => format!("{name}:{line}"),
            None => name.to_owned(),
        }
    }

    /// The thread's first comment, its first line in quotes:
    /// `“Read the setting once, not on every edit.”`.
    pub fn quote(&self) -> String {
        let first = self.thread.comments.first().map_or("", |comment| comment.body.as_str());
        let line = first.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
        format!("\u{201c}{}\u{201d}", clip(line, 90))
    }
}

/// `text` cut to `max` characters, with an ellipsis.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// A worker's name for a thread on `path`: the file's stem in title case
/// (`gutter.rs` → `Gutter`), its folder's for a `mod.rs`, `lib.rs`,
/// `index.js` and the like.
pub fn worker_name(path: &str) -> String {
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let generic = matches!(stem.to_ascii_lowercase().as_str(), "mod" | "lib" | "main" | "index" | "__init__" | "init" | "");
    let base = if generic { parts.next().unwrap_or(stem) } else { stem };
    let mut name = String::new();
    let mut upper = true;
    for c in base.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(if upper { c.to_ascii_uppercase() } else { c });
            upper = false;
        } else {
            upper = true;
        }
    }
    name.truncate(16);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) { format!("Fix{name}") } else { name }
}

/// Every unresolved thread as a job, in the order GitHub lists them, each
/// worker named for its file (`Gutter`, `Gutter2` for a second thread on it).
pub fn jobs_of(threads: &[Thread]) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    for thread in threads.iter().filter(|thread| !thread.resolved && !thread.comments.is_empty()) {
        let base = worker_name(&thread.path);
        let mut worker = base.clone();
        let mut n = 2;
        while jobs.iter().any(|job| job.worker.eq_ignore_ascii_case(&worker)) {
            worker = format!("{base}{n}");
            n += 1;
        }
        jobs.push(Job { number: jobs.len() + 1, worker, thread: thread.clone(), state: JobState::Queued });
    }
    jobs
}

/// The tag a job's task starts with, which ties the worker Flock starts to
/// the job whatever it is called.
pub fn marker(number: usize) -> String {
    format!("[review-job:{number}]")
}

/// The job a worker named `name` with `task` works on: by the marker in
/// its task, else by its name.
pub fn job_of(jobs: &[Job], name: &str, task: &str) -> Option<usize> {
    jobs.iter()
        .position(|job| task.contains(&marker(job.number)))
        .or_else(|| jobs.iter().position(|job| job.worker.eq_ignore_ascii_case(name)))
}

/// The PR a run addresses, as the texts name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRef {
    pub number: u64,
    pub title: String,
    /// The PR's branch, where the fixes are pushed.
    pub head: String,
}

/// What the user's message says (the brief goes with it as a file).
pub fn prompt(pr: &PrRef) -> String {
    format!("Address the unresolved review on #{}", pr.number)
}

/// A worker's task: the thread in full and what to leave to dove.
pub fn task(job: &Job, pr: &PrRef) -> String {
    let mut text = format!(
        "{} Address this review thread on PR #{} (branch `{}`), in this checkout of it.\n\n{}",
        marker(job.number),
        pr.number,
        pr.head,
        job.thread.path
    );
    if let Some(line) = job.thread.line.or(job.thread.original_line) {
        text.push_str(&format!(", line {line}"));
    }
    if job.thread.outdated {
        text.push_str(" (the code has moved since)");
    }
    text.push_str(":\n");
    for comment in &job.thread.comments {
        let body = comment.body.trim().replace('\n', "\n  ");
        text.push_str(&format!("- {}: {body}\n", comment.author));
    }
    text.push_str(
        "\nChange only what the thread asks for. Don't commit, push or reply on GitHub: when you finish, dove commits \
         the files you edited, pushes them to the PR's branch and answers the thread. End with one sentence saying \
         what you changed; it becomes the reply.",
    );
    text
}

/// The lead's brief, attached to the user's message: the jobs, the worker
/// names and tasks to start them with, and what dove does after.
pub fn brief(pr: &PrRef, jobs: &[Job]) -> String {
    let threads = if jobs.len() == 1 { "1 unresolved review thread".to_string() } else { format!("{} unresolved review threads", jobs.len()) };
    let mut text = format!(
        "# Address the review on #{} \u{201c}{}\u{201d}\n\n\
         This checkout is the PR's branch `{}` (a worktree dove made for this run; the user's own checkout is not touched). \
         It has {threads}; each is one job.\n\n\
         Start one worker per job, all in one `task` call, with exactly the names and task texts below (not isolated: \
         they work in this checkout). Don't commit, push or reply on GitHub yourself, and never resolve a thread: when \
         a worker finishes, dove commits the files it edited, pushes the commit to `{}` and replies on its thread with \
         what changed and the commit. When the workers are done, say in a line or two what was addressed.\n",
        pr.number, pr.title, pr.head, pr.head
    );
    for job in jobs {
        text.push_str(&format!("\n## Job {}: worker `{}`\n\n```text\n{}\n```\n", job.number, job.worker, task(job, pr)));
    }
    text
}

/// The commit for a job: the thread's place, then its first comment.
pub fn commit_message(job: &Job) -> String {
    let first = job.thread.comments.first().map_or("", |comment| comment.body.trim());
    format!("Address review on {}\n\n{} wrote: {}\n\nMade with dove", job.place(), job.author(), clip(first, 400))
}

/// The reply on a job's thread: what the worker said it changed, then the
/// commit (GitHub links a short sha of the repository).
pub fn reply_text(summary: &str, sha: &str) -> String {
    let short = &sha[..sha.len().min(7)];
    let summary = summary.trim();
    if summary.is_empty() || summary == "done" {
        return format!("Addressed in {short}.");
    }
    let end = if summary.ends_with(['.', '!', '?', ')']) { "" } else { "." };
    format!("{summary}{end} {short}")
}

/// What finishing a job needs of git and GitHub.
pub trait Remote {
    /// The files that differ from the commit checked out (untracked ones
    /// too), relative to the checkout.
    fn dirty(&mut self) -> Result<Vec<String>>;
    /// Commit exactly `paths`; the commit and what it changed.
    fn commit(&mut self, paths: &[String], message: &str) -> Result<(String, Vec<FileStat>)>;
    /// Push the checkout's commit to the PR's branch.
    fn push(&mut self) -> Result<()>;
    /// Take back the commit just made (its changes stay in the files).
    fn uncommit(&mut self) -> Result<()>;
    /// Answer thread `thread_id`.
    fn reply(&mut self, thread_id: &str, body: &str) -> Result<()>;
}

/// Whether job `ix` is the only one still to finish: every other job is
/// pushed or failed. A job whose worker finished but whose commit hasn't
/// been made yet (`Finishing`) is not done: its files are still in the
/// worktree, uncommitted, and must not go into this job's commit.
pub fn alone(jobs: &[Job], ix: usize) -> bool {
    jobs.iter().enumerate().all(|(other, job)| other == ix || job.state.done())
}

/// Finish `job`: commit the files its worker `edited` (when none of the
/// changed files are attributed to it and no other job is still to finish,
/// `alone`, every changed file), push, then reply with `summary` and the
/// commit. Nothing is replied unless the push went through; a rejected
/// push takes its commit back so a later job doesn't push it.
pub fn finish(remote: &mut dyn Remote, job: &Job, edited: &[String], alone: bool, summary: &str) -> JobState {
    let dirty = match remote.dirty() {
        Ok(dirty) => dirty,
        Err(err) => return JobState::Failed(format!("git status failed: {err:#}")),
    };
    let own: Vec<String> = dirty.iter().filter(|path| edited.contains(path)).cloned().collect();
    let paths = if own.is_empty() && alone { dirty } else { own };
    if paths.is_empty() {
        return JobState::Failed("The worker changed nothing".into());
    }
    let (sha, files) = match remote.commit(&paths, &commit_message(job)) {
        Ok(made) => made,
        Err(err) => return JobState::Failed(format!("Commit failed: {err:#}")),
    };
    if let Err(err) = remote.push() {
        if let Err(undo) = remote.uncommit() {
            log::warn!("review job {}: taking back {sha} failed: {undo:#}", job.number);
        }
        return JobState::Failed(format!("Push rejected: {err:#}"));
    }
    let body = reply_text(summary, &sha);
    let reply = remote.reply(&job.thread.id, &body).map(|()| body).map_err(|err| format!("{err:#}"));
    JobState::Pushed { sha, files, reply }
}

/// [`Remote`] for real: git in the run's worktree, `gh` in the project.
pub struct GitRemote {
    /// The run's worktree of the PR's branch.
    pub tree: PathBuf,
    /// The project, where `gh` finds the repository.
    pub root: PathBuf,
    /// The remote the PR's branch is on.
    pub remote: String,
    pub head: String,
}

/// `git status --porcelain -z` output: the changed paths (a rename's new one).
pub fn parse_status(out: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut fields = out.split('\0').filter(|field| !field.is_empty());
    while let Some(field) = fields.next() {
        let Some((status, path)) = field.split_at_checked(3) else { continue };
        if status.starts_with('R') || status.starts_with('C') {
            // The old path follows.
            fields.next();
        }
        paths.push(path.to_owned());
    }
    paths
}

/// `git show --numstat --format=` output.
pub fn parse_numstat(out: &str) -> Vec<FileStat> {
    out.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let added = parts.next()?.parse().unwrap_or(0);
            let removed = parts.next()?.parse().unwrap_or(0);
            let path = parts.next()?.trim();
            (!path.is_empty()).then(|| FileStat { path: path.to_owned(), added, removed })
        })
        .collect()
}

impl Remote for GitRemote {
    fn dirty(&mut self) -> Result<Vec<String>> {
        Ok(parse_status(&git(&self.tree, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?))
    }

    fn commit(&mut self, paths: &[String], message: &str) -> Result<(String, Vec<FileStat>)> {
        let mut add = vec!["add", "-A", "--"];
        add.extend(paths.iter().map(String::as_str));
        git_checked(&self.tree, &add)?;
        let mut commit = vec!["commit", "-q", "-m", message, "--"];
        commit.extend(paths.iter().map(String::as_str));
        git_checked(&self.tree, &commit)?;
        let sha = git(&self.tree, &["rev-parse", "HEAD"])?.trim().to_owned();
        let files = parse_numstat(&git(&self.tree, &["show", "--numstat", "--format=", "HEAD"])?);
        Ok((sha, files))
    }

    fn push(&mut self) -> Result<()> {
        let target = format!("HEAD:refs/heads/{}", self.head);
        git_checked(&self.tree, &["push", "--quiet", &self.remote, &target]).map(drop)
    }

    fn uncommit(&mut self) -> Result<()> {
        git_checked(&self.tree, &["reset", "-q", "HEAD~1"]).map(drop)
    }

    fn reply(&mut self, thread_id: &str, body: &str) -> Result<()> {
        crate::github::reply(&self.root, thread_id, body).map(drop).map_err(|err| anyhow!("{err}"))
    }
}

/// The path of `file` inside `tree`, with forward slashes; `None` outside it.
/// A relative `file` is taken as relative to `tree` already.
pub fn relative(tree: &Path, file: &Path) -> Option<String> {
    if file.is_relative() {
        let rest = file.to_string_lossy().replace('\\', "/");
        let rest = rest.trim_start_matches("./");
        return (!rest.is_empty() && !rest.starts_with("../")).then(|| rest.to_owned());
    }
    let plain = |path: &Path| {
        let text = path.to_string_lossy().replace('\\', "/");
        text.strip_prefix("//?/").map(str::to_owned).unwrap_or(text)
    };
    let (tree, file) = (plain(tree), plain(file));
    let tree = tree.trim_end_matches('/');
    // Windows paths may differ in case.
    let head = file.get(..tree.len())?;
    let same = if cfg!(windows) { head.eq_ignore_ascii_case(tree) } else { head == tree };
    let rest = file[tree.len()..].strip_prefix('/')?;
    (same && !rest.is_empty()).then(|| rest.to_owned())
}

/// Make (or reset) the run's detached worktree of `sha` at `tree`, in the
/// repository at `root`. The user's checkout and branches stay as they are.
pub fn checkout(root: &Path, tree: &Path, sha: &str) -> Result<()> {
    let tree_str = tree.to_string_lossy().into_owned();
    if tree.join(".git").is_file() && git(tree, &["rev-parse", "--is-inside-work-tree"]).is_ok() {
        git_checked(tree, &["checkout", "-q", "--detach", "--force", sha]).context("resetting the worktree")?;
        git_checked(tree, &["clean", "-q", "-fd"]).context("cleaning the worktree")?;
        return Ok(());
    }
    if tree.exists() {
        std::fs::remove_dir_all(tree).with_context(|| format!("removing the stale {tree_str}"))?;
    }
    let _ = git_checked(root, &["worktree", "prune"]);
    if let Some(parent) = tree.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git_checked(root, &["worktree", "add", "-q", "--detach", "--force", &tree_str, sha]).context("adding the worktree")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{Comment, Side};
    use chrono::{TimeZone as _, Utc};
    use core::prelude::v1::test;

    fn thread(id: &str, path: &str, line: u32, comments: &[(&str, &str)], resolved: bool) -> Thread {
        Thread {
            id: id.into(),
            path: path.into(),
            line: Some(line),
            original_line: Some(line),
            side: Side::Right,
            resolved,
            outdated: false,
            comments: comments
                .iter()
                .enumerate()
                .map(|(ix, (author, body))| Comment {
                    id: format!("{id}-c{ix}"),
                    author: (*author).into(),
                    body: (*body).into(),
                    created: Utc.with_ymd_and_hms(2026, 11, 12, 9, ix as u32, 0).unwrap(),
                })
                .collect(),
        }
    }

    fn review() -> Vec<Thread> {
        vec![
            thread("T1", "crates/dove/src/gutter.rs", 38, &[("jonas", "Read the setting once, not on every edit.")], false),
            thread("T2", "crates/dove/src/settings.rs", 118, &[("mira", "The project file should win over the user setting.\nSee #12."), ("whosstyler", "Agreed")], false),
            thread("T3", "crates/dove/src/gutter.rs", 90, &[("jonas", "Nit: typo")], true),
            thread("T4", "crates/dove/src/gutter.rs", 12, &[("jonas", "And a doc comment here?")], false),
            thread("T5", "web/index.js", 3, &[("mira", "Unused import")], false),
        ]
    }

    fn pr() -> PrRef {
        PrRef { number: 137, title: "Gutter debounce per project".into(), head: "feat/gutter-debounce".into() }
    }

    #[test]
    fn each_unresolved_thread_is_one_job_with_its_own_worker() {
        let jobs = jobs_of(&review());
        let summary: Vec<(usize, &str, &str)> = jobs.iter().map(|job| (job.number, job.worker.as_str(), job.thread.id.as_str())).collect();
        assert_eq!(summary, [(1, "Gutter", "T1"), (2, "Settings", "T2"), (3, "Gutter2", "T4"), (4, "Web", "T5")]);
        assert!(jobs.iter().all(|job| job.state == JobState::Queued));
        assert_eq!(jobs[0].place(), "gutter.rs:38");
        assert_eq!(jobs[0].author(), "jonas");
        assert_eq!(jobs[1].quote(), "\u{201c}The project file should win over the user setting.\u{201d}");
    }

    #[test]
    fn workers_are_named_for_their_files() {
        assert_eq!(worker_name("src/gutter.rs"), "Gutter");
        assert_eq!(worker_name("server/discount_codes.js"), "DiscountCodes");
        assert_eq!(worker_name("crates/dove-git/src/lib.rs"), "Src");
        assert_eq!(worker_name("crates/review/mod.rs"), "Review");
        assert_eq!(worker_name("2024.md"), "Fix2024");
        assert_eq!(worker_name("index.js"), "Index");
    }

    #[test]
    fn a_worker_is_tied_to_its_job_by_marker_then_name() {
        let jobs = jobs_of(&review());
        assert_eq!(job_of(&jobs, "Anything", &format!("{} Address this", marker(2))), Some(1));
        assert_eq!(job_of(&jobs, "gutter2", "no marker"), Some(2));
        assert_eq!(job_of(&jobs, "Stranger", "no marker"), None);
    }

    #[test]
    fn the_brief_names_every_job_and_leaves_pushing_to_dove() {
        let jobs = jobs_of(&review());
        let brief = brief(&pr(), &jobs);
        assert!(brief.starts_with("# Address the review on #137 \u{201c}Gutter debounce per project\u{201d}"));
        assert!(brief.contains("It has 4 unresolved review threads"));
        assert!(brief.contains("never resolve a thread"));
        for job in &jobs {
            assert!(brief.contains(&format!("## Job {}: worker `{}`", job.number, job.worker)));
            assert!(brief.contains(&task(job, &pr())));
        }
        let task = task(&jobs[1], &pr());
        assert_eq!(
            task,
            "[review-job:2] Address this review thread on PR #137 (branch `feat/gutter-debounce`), in this checkout of it.\n\n\
             crates/dove/src/settings.rs, line 118:\n\
             - mira: The project file should win over the user setting.\n  See #12.\n\
             - whosstyler: Agreed\n\n\
             Change only what the thread asks for. Don't commit, push or reply on GitHub: when you finish, dove commits \
             the files you edited, pushes them to the PR's branch and answers the thread. End with one sentence saying \
             what you changed; it becomes the reply."
        );
        assert_eq!(prompt(&pr()), "Address the unresolved review on #137");
    }

    #[test]
    fn replies_say_what_changed_and_link_the_commit() {
        let sha = "a91c2f4e0b9d8c7a6f5e4d3c2b1a09f8e7d6c5b4";
        assert_eq!(
            reply_text("Reads the debounce once when the watcher starts and again only when settings change", sha),
            "Reads the debounce once when the watcher starts and again only when settings change. a91c2f4"
        );
        assert_eq!(reply_text("Fixed the typo.", sha), "Fixed the typo. a91c2f4");
        assert_eq!(reply_text("  ", sha), "Addressed in a91c2f4.");
        assert_eq!(reply_text("done", sha), "Addressed in a91c2f4.");
        let job = &jobs_of(&review())[0];
        assert_eq!(commit_message(job), "Address review on gutter.rs:38\n\njonas wrote: Read the setting once, not on every edit.\n\nMade with dove");
    }

    /// Records what was asked of git and GitHub, in order.
    #[derive(Default)]
    struct Fake {
        dirty: Vec<String>,
        calls: Vec<String>,
        reject_push: bool,
        fail_reply: bool,
    }

    impl Remote for Fake {
        fn dirty(&mut self) -> Result<Vec<String>> {
            Ok(self.dirty.clone())
        }
        fn commit(&mut self, paths: &[String], message: &str) -> Result<(String, Vec<FileStat>)> {
            self.calls.push(format!("commit {} {}", paths.join(","), message.lines().next().unwrap_or_default()));
            // Committed files are no longer dirty.
            self.dirty.retain(|path| !paths.contains(path));
            Ok(("a91c2f4e0b9d".into(), paths.iter().map(|path| FileStat { path: path.clone(), added: 4, removed: 2 }).collect()))
        }
        fn push(&mut self) -> Result<()> {
            self.calls.push("push".into());
            if self.reject_push { Err(anyhow!("! [rejected] HEAD -> feat/gutter-debounce (fetch first)")) } else { Ok(()) }
        }
        fn uncommit(&mut self) -> Result<()> {
            self.calls.push("uncommit".into());
            Ok(())
        }
        fn reply(&mut self, thread_id: &str, body: &str) -> Result<()> {
            self.calls.push(format!("reply {thread_id}: {body}"));
            if self.fail_reply { Err(anyhow!("HTTP 502")) } else { Ok(()) }
        }
    }

    #[test]
    fn a_finished_job_commits_its_files_pushes_then_replies() {
        let job = &jobs_of(&review())[0];
        let mut fake = Fake { dirty: vec!["crates/dove/src/gutter.rs".into(), "crates/dove/src/settings.rs".into()], ..Fake::default() };
        let state = finish(&mut fake, job, &["crates/dove/src/gutter.rs".into()], false, "Reads the setting once");
        assert_eq!(
            fake.calls,
            [
                "commit crates/dove/src/gutter.rs Address review on gutter.rs:38",
                "push",
                "reply T1: Reads the setting once. a91c2f4",
            ]
        );
        assert_eq!(
            state,
            JobState::Pushed {
                sha: "a91c2f4e0b9d".into(),
                files: vec![FileStat { path: "crates/dove/src/gutter.rs".into(), added: 4, removed: 2 }],
                reply: Ok("Reads the setting once. a91c2f4".into()),
            }
        );
    }

    #[test]
    fn a_rejected_push_takes_the_commit_back_and_never_replies() {
        let job = &jobs_of(&review())[0];
        let mut fake = Fake { dirty: vec!["crates/dove/src/gutter.rs".into()], reject_push: true, ..Fake::default() };
        let state = finish(&mut fake, job, &["crates/dove/src/gutter.rs".into()], false, "Reads the setting once");
        assert_eq!(fake.calls, ["commit crates/dove/src/gutter.rs Address review on gutter.rs:38", "push", "uncommit"]);
        assert_eq!(state, JobState::Failed("Push rejected: ! [rejected] HEAD -> feat/gutter-debounce (fetch first)".into()));
        assert!(!fake.calls.iter().any(|call| call.starts_with("reply")));
    }

    #[test]
    fn a_failed_reply_keeps_the_push() {
        let job = &jobs_of(&review())[0];
        let mut fake = Fake { dirty: vec!["crates/dove/src/gutter.rs".into()], fail_reply: true, ..Fake::default() };
        let state = finish(&mut fake, job, &[], true, "");
        assert!(matches!(&state, JobState::Pushed { reply: Err(err), .. } if err == "HTTP 502"), "{state:?}");
    }

    #[test]
    fn a_job_commits_only_its_own_files_unless_alone() {
        let job = &jobs_of(&review())[0];
        let dirty = vec!["a.rs".to_string(), "b.rs".to_string()];
        let mut fake = Fake { dirty: dirty.clone(), ..Fake::default() };
        assert_eq!(finish(&mut fake, job, &["c.rs".into()], false, "x"), JobState::Failed("The worker changed nothing".into()));
        assert!(fake.calls.is_empty(), "nothing committed, pushed or replied");
        let mut fake = Fake { dirty, ..Fake::default() };
        finish(&mut fake, job, &[], true, "x");
        assert_eq!(fake.calls[0], "commit a.rs,b.rs Address review on gutter.rs:38");
    }

    #[test]
    fn a_job_alone_with_its_own_edits_commits_only_those() {
        let job = &jobs_of(&review())[0];
        let mut fake = Fake { dirty: vec!["a.rs".to_string(), "b.rs".to_string()], ..Fake::default() };
        finish(&mut fake, job, &["b.rs".into()], true, "x");
        assert_eq!(fake.calls[0], "commit b.rs Address review on gutter.rs:38");
    }

    /// The live check's run: two threads, two workers finishing together.
    /// The second job's worker had finished (its job `Finishing`, its file
    /// still uncommitted) when the first job was committed: that one must
    /// not count as alone and sweep the second job's file into its commit,
    /// leaving the second job "changed nothing", unpushed and unanswered.
    #[test]
    fn two_jobs_finishing_together_each_commit_their_own_file() {
        let threads = vec![
            thread("T1", "server/discount.js", 1, &[("whosstyler", "Cap it at half off.")], false),
            thread("T2", "web/checkout.js", 2, &[("whosstyler", "Turn autofill off.")], false),
        ];
        let mut jobs = jobs_of(&threads);
        jobs[0].state = JobState::Finishing;
        jobs[1].state = JobState::Finishing;
        assert!(!alone(&jobs, 0), "the other job's commit is still to come");
        let mut fake = Fake { dirty: vec!["server/discount.js".into(), "web/checkout.js".into()], ..Fake::default() };
        jobs[0].state = finish(&mut fake, &jobs[0].clone(), &["server/discount.js".into()], alone(&jobs, 0), "Caps every code at half off");
        assert!(alone(&jobs, 1));
        jobs[1].state = finish(&mut fake, &jobs[1].clone(), &["web/checkout.js".into()], alone(&jobs, 1), "Autofill is off");
        assert_eq!(
            fake.calls,
            [
                "commit server/discount.js Address review on discount.js:1",
                "push",
                "reply T1: Caps every code at half off. a91c2f4",
                "commit web/checkout.js Address review on checkout.js:2",
                "push",
                "reply T2: Autofill is off. a91c2f4",
            ]
        );
        assert!(jobs.iter().all(|job| matches!(job.state, JobState::Pushed { .. })));
        // A job whose worker's edits weren't attributed still takes what
        // is left once it is the last one.
        let mut fake = Fake { dirty: vec!["web/checkout.js".into()], ..Fake::default() };
        jobs[1].state = JobState::Finishing;
        assert!(matches!(finish(&mut fake, &jobs[1].clone(), &[], alone(&jobs, 1), "x"), JobState::Pushed { .. }));
    }

    #[test]
    fn git_output_is_read() {
        assert_eq!(parse_status(" M src/a.rs\0?? new.rs\0R  moved.rs\0old.rs\0 D gone.rs\0"), ["src/a.rs", "new.rs", "moved.rs", "gone.rs"]);
        assert_eq!(
            parse_numstat("4\t2\tsrc/gutter.rs\n-\t-\tlogo.png\n"),
            [FileStat { path: "src/gutter.rs".into(), added: 4, removed: 2 }, FileStat { path: "logo.png".into(), added: 0, removed: 0 }]
        );
    }

    #[test]
    fn paths_inside_the_tree_are_made_relative() {
        let tree = std::env::temp_dir().join("worktrees").join("pr-137");
        assert_eq!(relative(&tree, &tree.join("src").join("a.rs")).as_deref(), Some("src/a.rs"));
        assert_eq!(relative(&tree, &std::env::temp_dir().join("elsewhere").join("a.rs")), None);
        assert_eq!(relative(&tree, Path::new("./server/discount.js")).as_deref(), Some("server/discount.js"));
        assert_eq!(relative(&tree, Path::new("../outside.rs")), None);
    }
}
