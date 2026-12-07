//! Cloning a repository as a new project: `git clone --progress` in the
//! background, its progress read from git's stderr, and the clone opened
//! when it is done.

use std::{
    io::Read as _,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use gpui_kit::*;

use super::{ProjectShell, model};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A clone in progress, as the sheet and the toasts show it.
#[derive(Clone, Debug, PartialEq)]
pub struct CloneView {
    pub name: SharedString,
    /// git's current phase ("Receiving objects").
    pub phase: SharedString,
    pub progress: f32,
}

pub struct CloneJob {
    pub id: u64,
    name: SharedString,
    phase: SharedString,
    progress: f32,
    _task: Task<()>,
}

/// What the git thread reports.
enum Report {
    Progress(String, f32),
    Done(Result<(), String>),
}

impl CloneJob {
    pub fn view(&self) -> CloneView {
        CloneView {
            name: self.name.clone(),
            phase: self.phase.clone(),
            progress: self.progress,
        }
    }

    /// Start `git clone --progress url dest`; the shell hears of its
    /// progress and its end.
    pub fn start(url: String, dest: PathBuf, window: &mut Window, cx: &mut Context<ProjectShell>) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name: SharedString = dest
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| url.clone())
            .into();
        let (sender, reports) = smol::channel::unbounded::<Report>();
        let thread_dest = dest.clone();
        let spawned = std::thread::Builder::new()
            .name("dove-git-clone".into())
            .spawn(move || run(&url, &thread_dest, &sender));
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Err(err) = spawned {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.clone_finished(id, Err(format!("Could not start git: {err}")), window, cx)
                });
                return;
            }
            while let Ok(report) = reports.recv().await {
                let done = match report {
                    Report::Progress(phase, progress) => {
                        let _ = this.update(cx, |this, cx| {
                            if let Some(job) = this.clones.iter_mut().find(|job| job.id == id) {
                                job.phase = phase.into();
                                job.progress = progress;
                            }
                            this.shown_workspace().update(cx, |_, cx| cx.notify());
                            cx.notify();
                        });
                        None
                    }
                    Report::Done(result) => Some(result),
                };
                if let Some(result) = done {
                    let dest = dest.clone();
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.clone_finished(id, result.map(|()| dest), window, cx)
                    });
                    return;
                }
            }
        });
        Self {
            id,
            name,
            phase: "Starting git".into(),
            progress: 0.,
            _task: task,
        }
    }
}

/// Run the clone, reporting each progress line, then how it ended.
fn run(url: &str, dest: &std::path::Path, reports: &smol::channel::Sender<Report>) {
    let mut command = Command::new("git");
    command
        .args(["clone", "--progress", "--", url])
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // Never wait on a terminal prompt for credentials.
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: no console flashes from the IDE.
        command.creation_flags(0x0800_0000);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = reports.send_blocking(Report::Done(Err("git isn't installed (or not on PATH)".into())));
            return;
        }
        Err(err) => {
            let _ = reports.send_blocking(Report::Done(Err(format!("Could not run git: {err}"))));
            return;
        }
    };
    // git rewrites its progress line with `\r`; errors end with `\n`.
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut line = Vec::new();
    let mut last_lines: Vec<String> = Vec::new();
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
                    if let Some((phase, progress)) = model::clone_progress(&text) {
                        let _ = reports.send_blocking(Report::Progress(phase, progress));
                    } else if byte == b'\n' {
                        last_lines.push(text);
                        if last_lines.len() > 4 {
                            last_lines.remove(0);
                        }
                    }
                    line.clear();
                }
            } else {
                line.push(byte);
            }
        }
    }
    let result = match child.wait() {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => {
            let reason = last_lines
                .iter()
                .rev()
                .find(|line| line.starts_with("fatal:") || line.starts_with("error:"))
                .or(last_lines.last())
                .cloned()
                .unwrap_or_else(|| "git clone failed".into());
            Err(format!("Clone failed: {reason}"))
        }
        Err(err) => Err(format!("Clone failed: {err}")),
    };
    let _ = reports.send_blocking(Report::Done(result));
}
