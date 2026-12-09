//! Cloning a repository as a new project: `git clone --progress` in the
//! background, its progress (phase, sizes, speed) read from git's stderr,
//! what git said when it fails, and Cancel (the clone stops and what it
//! wrote goes; a folder that was there before stays).

use std::{
    io::Read as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use gpui_kit::*;

use super::{ProjectShell, model};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A clone in progress, as the picker and the toasts show it.
#[derive(Clone, Debug, PartialEq)]
pub struct CloneView {
    pub name: SharedString,
    /// git's current phase ("Receiving objects").
    pub phase: SharedString,
    pub progress: f32,
}

/// How a clone ended badly: git's own words.
#[derive(Clone, Debug, PartialEq)]
pub struct CloneError {
    /// The last lines git wrote (its `remote:`, `error:` and `fatal:` lines).
    pub said: String,
}

pub struct CloneJob {
    pub id: u64,
    pub url: String,
    pub name: SharedString,
    /// What the dialog calls it: `owner/repo` on GitHub, else the folder name.
    pub title: SharedString,
    pub stats: model::CloneStats,
    /// Open the clone as a project when it is done (off while the first
    /// launch keeps it for its own "Open").
    pub open_when_done: bool,
    child: Arc<Mutex<Option<Child>>>,
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

/// What the git thread reports.
enum Report {
    Progress(model::CloneStats),
    Done(Result<(), CloneError>),
}

impl CloneJob {
    pub fn view(&self) -> CloneView {
        CloneView { name: self.name.clone(), phase: model::phase_label(&self.stats.phase).into(), progress: self.stats.progress }
    }

    /// Start `git clone --progress url dest` (`full`: the whole history,
    /// else a partial clone whose older contents git fetches when they are
    /// first looked at); the shell hears of its progress and its end.
    pub fn start(url: String, dest: PathBuf, full: bool, window: &mut Window, cx: &mut Context<ProjectShell>) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name: SharedString = dest.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| url.clone()).into();
        let title: SharedString = model::github_slug(&url).map_or_else(|| name.clone(), SharedString::from);
        let (sender, reports) = smol::channel::unbounded::<Report>();
        let child: Arc<Mutex<Option<Child>>> = Arc::default();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (thread_url, thread_dest, thread_child, thread_cancelled) = (url.clone(), dest.clone(), child.clone(), cancelled.clone());
        let spawned = std::thread::Builder::new()
            .name("dove-git-clone".into())
            .spawn(move || run(&thread_url, &thread_dest, full, &thread_child, &thread_cancelled, &sender));
        let finished_dest = dest.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Err(err) = spawned {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.clone_finished(id, Err(CloneError { said: format!("Could not start git: {err}") }), window, cx)
                });
                return;
            }
            while let Ok(report) = reports.recv().await {
                let done = match report {
                    Report::Progress(stats) => {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(job) = this.clones.iter_mut().find(|job| job.id == id) {
                                job.stats = stats;
                            }
                            this.redraw_clone(cx);
                        });
                        None
                    }
                    Report::Done(result) => Some(result),
                };
                if let Some(result) = done {
                    let dest = finished_dest.clone();
                    let _ = this.update_in(cx, |this, window, cx| this.clone_finished(id, result.map(|()| dest), window, cx));
                    return;
                }
            }
        });
        Self {
            id,
            url,
            name,
            title,
            stats: model::CloneStats { phase: "Counting objects".into(), progress: 0., received: None, rate: None, receiving: None },
            open_when_done: true,
            child,
            cancelled,
            _task: task,
        }
    }

    /// Stop the clone; what it wrote is removed once git has exited.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut child) = self.child.lock()
            && let Some(child) = child.as_mut()
        {
            let _ = child.kill();
        }
    }

    /// "Getting files", "62%", "114 MB of 184 MB · 12 MB/s", "about 10 s left".
    pub fn lines(&self) -> (&'static str, u32, Option<String>, Option<String>) {
        let percent = (self.stats.progress * 100.).round() as u32;
        let (amounts, left) = match (self.stats.received, self.stats.receiving) {
            (Some(received), Some(receiving)) => {
                let (amounts, left) = model::clone_amounts(received, receiving, self.stats.rate);
                (Some(amounts), left)
            }
            _ => (None, None),
        };
        (model::phase_label(&self.stats.phase), percent, amounts, left)
    }
}

/// `git` with what every clone step needs: no console window, no prompt
/// for credentials, messages in English.
fn git_command(git: &Path) -> Command {
    let mut command = Command::new(git);
    command
        // Never wait on a terminal prompt for credentials.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        // Its progress and failures in English, as they are read here.
        .env("LC_ALL", "C");
    dove_os::spawn::quiet(&mut command);
    command
}

/// Run the clone, reporting each progress line, then how it ended.
fn run(url: &str, dest: &Path, full: bool, slot: &Mutex<Option<Child>>, cancelled: &AtomicBool, reports: &smol::channel::Sender<Report>) {
    let git = dove_os::paths::find_program("git").unwrap_or_else(|| PathBuf::from("git"));
    // Refuse a folder that holds something before git runs, so neither
    // Cancel nor a failed step can remove what was there.
    if taken(dest) {
        let name = dest.file_name().map_or_else(|| dest.display().to_string(), |name| name.to_string_lossy().into_owned());
        let said = format!("fatal: destination path '{name}' already exists and is not an empty directory.");
        let _ = reports.send_blocking(Report::Done(Err(CloneError { said })));
        return;
    }
    let created = !dest.exists();
    if let Some(parent) = dest.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        let _ = reports.send_blocking(Report::Done(Err(CloneError { said: format!("Could not make {}: {err}", parent.display()) })));
        return;
    }
    let result = if full {
        let mut clone = git_command(&git);
        clone.args(["clone", "--progress", "--"]).arg(url).arg(dest);
        step(clone, None, (0., 1.), slot, reports)
    } else {
        partial(&git, url, dest, created, slot, cancelled, reports)
    };
    if cancelled.load(Ordering::Relaxed) {
        discard(dest, created);
        let _ = reports.send_blocking(Report::Done(Err(CloneError { said: String::new() })));
        return;
    }
    let _ = reports.send_blocking(Report::Done(result));
}

/// `dest` is there and is not an empty folder: git would refuse it.
fn taken(dest: &Path) -> bool {
    match std::fs::read_dir(dest) {
        Ok(mut entries) => entries.next().is_some(),
        Err(_) => dest.exists(),
    }
}

/// Remove what the clone wrote in `dest`: the folder itself when the
/// clone `created` it, else only what is inside (it was empty before).
fn discard(dest: &Path, created: bool) {
    if created {
        let _ = std::fs::remove_dir_all(dest);
        return;
    }
    let Ok(entries) = std::fs::read_dir(dest) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let _ =
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
    }
}

/// A partial clone in three steps, so the files come with their sizes and
/// speed: the history without file contents, then the files of the
/// checked-out commit in one fetch (the fetch a plain checkout would run
/// reports nothing), then the checkout. Stops early once `cancelled`. When
/// a step after the first fails, what git wrote goes, as a failed
/// `git clone` leaves nothing behind.
fn partial(
    git: &Path,
    url: &str,
    dest: &Path,
    created: bool,
    slot: &Mutex<Option<Child>>,
    cancelled: &AtomicBool,
    reports: &smol::channel::Sender<Report>,
) -> Result<(), CloneError> {
    let mut clone = git_command(git);
    clone.args(["clone", "--progress", "--filter=blob:none", "--no-checkout", "--"]).arg(url).arg(dest);
    step(clone, None, (0., 0.3), slot, reports)?;
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }
    // An empty repository has no commit to check out.
    let Some(blobs) = head_blobs(git, dest) else { return Ok(()) };
    let result = files(git, dest, blobs, slot, cancelled, reports);
    if result.is_err() {
        discard(dest, created);
    }
    result
}

/// The partial clone's last steps: fetch `blobs` (HEAD's files), then
/// check HEAD out.
fn files(
    git: &Path,
    dest: &Path,
    blobs: Vec<u8>,
    slot: &Mutex<Option<Child>>,
    cancelled: &AtomicBool,
    reports: &smol::channel::Sender<Report>,
) -> Result<(), CloneError> {
    if !blobs.is_empty() {
        let mut fetch = git_command(git);
        fetch.arg("-C").arg(dest).args([
            "fetch",
            "--progress",
            "--no-tags",
            "--no-write-fetch-head",
            "--recurse-submodules=no",
            "--filter=blob:none",
            "--stdin",
            "origin",
        ]);
        step(fetch, Some(blobs), (0.3, 0.65), slot, reports)?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
    let mut checkout = git_command(git);
    checkout.arg("-C").arg(dest).args(["checkout", "--progress", "HEAD"]);
    step(checkout, None, (0., 1.), slot, reports)
}

/// The ids of the files in `dest`'s HEAD, one a line; `None` without a
/// HEAD.
fn head_blobs(git: &Path, dest: &Path) -> Option<Vec<u8>> {
    let mut list = git_command(git);
    list.arg("-C").arg(dest).args(["ls-tree", "-r", "HEAD"]).stdin(Stdio::null()).stderr(Stdio::null());
    let output = list.output().ok().filter(|output| output.status.success())?;
    Some(model::tree_blobs(&String::from_utf8_lossy(&output.stdout)).into_bytes())
}

/// Run one git command of the clone: its progress lines are reported with
/// the whole clone's progress put at `base + span * progress`; its stdin
/// is `input`. Its last lines when it fails.
fn step(
    mut command: Command,
    input: Option<Vec<u8>>,
    (base, span): (f32, f32),
    slot: &Mutex<Option<Child>>,
    reports: &smol::channel::Sender<Report>,
) -> Result<(), CloneError> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(CloneError { said: "git isn't installed (or not on PATH).".into() });
        }
        Err(err) => return Err(CloneError { said: format!("Could not run git: {err}") }),
    };
    let mut stderr = child.stderr.take().expect("piped stderr");
    let writer = child.stdin.take().zip(input).map(|(mut stdin, input)| {
        std::thread::spawn(move || {
            use std::io::Write as _;
            let _ = stdin.write_all(&input);
        })
    });
    if let Ok(mut slot) = slot.lock() {
        *slot = Some(child);
    }
    // git rewrites its progress line with `\r`; errors end with `\n`.
    let mut line = Vec::new();
    let mut said: Vec<String> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let read = match stderr.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for &byte in &buf[..read] {
            if byte == b'\r' || byte == b'\n' {
                if !line.is_empty() {
                    let text = String::from_utf8_lossy(&line).into_owned();
                    if let Some(mut stats) = model::clone_stats(&text) {
                        stats.progress = base + span * stats.progress;
                        let _ = reports.send_blocking(Report::Progress(stats));
                    } else if byte == b'\n' && !text.starts_with("Cloning into") {
                        said.push(text);
                        if said.len() > 6 {
                            said.remove(0);
                        }
                    }
                    line.clear();
                }
            } else {
                line.push(byte);
            }
        }
    }
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let status = slot.lock().ok().and_then(|mut slot| slot.take()).map(|mut child| child.wait());
    match status {
        Some(Ok(status)) if status.success() => Ok(()),
        Some(Ok(_)) | None => {
            let said = said.iter().filter(|line| !line.trim().is_empty()).cloned().collect::<Vec<_>>().join("\n");
            Err(CloneError { said: if said.is_empty() { "git clone failed".into() } else { said } })
        }
        Some(Err(err)) => Err(CloneError { said: format!("git clone failed: {err}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-clone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Run a clone of a folder that is not a repository, cancelled from the
    /// start, into `dest`; how it ended.
    fn cancelled_clone(dest: &Path, scratch: &Path) -> Result<(), CloneError> {
        let (sender, reports) = smol::channel::unbounded();
        let url = scratch.join("no-such-repo");
        run(&url.to_string_lossy(), dest, true, &Mutex::new(None), &AtomicBool::new(true), &sender);
        loop {
            match reports.recv_blocking().unwrap() {
                Report::Progress(_) => {}
                Report::Done(result) => return result,
            }
        }
    }

    #[test]
    fn cancel_keeps_a_folder_that_was_there() {
        let dir = scratch("kept");
        let dest = dir.join("dove");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("work.rs"), "mine").unwrap();
        let result = cancelled_clone(&dest, &dir);
        assert_eq!(std::fs::read_to_string(dest.join("work.rs")).unwrap(), "mine");
        assert_eq!(model::classify_failure(&result.unwrap_err().said), model::CloneFailure::Exists);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_keeps_an_empty_folder_and_removes_a_new_one() {
        let dir = scratch("empty");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(cancelled_clone(&empty, &dir).is_err());
        assert!(empty.is_dir());
        let new = dir.join("new");
        assert!(cancelled_clone(&new, &dir).is_err());
        assert!(!new.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
