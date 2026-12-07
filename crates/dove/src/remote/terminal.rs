//! Terminals on any host, kept by the persistence daemon.
//!
//! A terminal's host is its folder's: this PC runs the default shell, an
//! SSH host `ssh -tt <alias>` (the system OpenSSH, so keys, agents and the
//! user's config just work), a WSL distro `wsl.exe -d <distro>`. The daemon
//! owns the PTY; the view attaches to it, and reattaches with scrollback
//! when the layout is restored. Without the daemon the view runs a PTY of
//! its own, as dove always did.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_remote::{
    daemon::{AttachEvent, AttachLink, Attachment, SpawnSpec},
    host::{self, HostKey},
    wsl,
};
use dove_terminal::{StreamEvent, StreamLink, TerminalStyle, TerminalView};
use gpui_kit::*;

use super::{daemon, hosts, note_resumed, same_root, short_label};
use crate::panes::PaneDeps;

/// Grid size a new block starts with, before its pane lays out.
const DEFAULT_SIZE: (u16, u16) = (80, 24);

/// A terminal view and the daemon block behind it, if any.
pub(crate) struct Opened {
    pub view: Entity<TerminalView>,
    pub session: Option<u64>,
    /// The build of the daemon that owns the block.
    pub daemon: Option<String>,
    /// The block's program and when it started (Unix ms).
    pub shell: Option<(String, u64)>,
}

/// The program, arguments and local working directory of a terminal in
/// `cwd`, on whichever host `cwd` is.
fn command_for(key: &HostKey, cwd: &Path) -> (String, Vec<String>, Option<PathBuf>) {
    match key {
        HostKey::Local => {
            // The shell chosen in Settings › Terminal, else the system's.
            let (program, args) = crate::panes::terminal::default_command();
            (program, args, cwd.is_dir().then(|| cwd.to_path_buf()))
        }
        HostKey::Ssh(alias) => {
            // `dove-ssh:<alias>` alone is the host itself: the login folder.
            let dir = (cwd.components().count() > 1)
                .then(|| host::split_ssh_path(cwd).map(|(_, posix)| posix))
                .flatten();
            let (program, args) = host::ssh_terminal_command(alias, dir.as_deref());
            (program, args, None)
        }
        HostKey::Wsl(distro) => {
            let dir = wsl::split_unc(cwd).map(|(_, linux)| linux);
            let (program, args) = host::wsl_terminal_command(distro, dir.as_deref());
            (program, args, None)
        }
    }
}

/// What the tab calls the terminal: the shell on this PC ("pwsh"), else
/// the host ("build-box", "Ubuntu").
fn terminal_name(key: &HostKey, program: &str) -> SharedString {
    short_label(key).unwrap_or_else(|| {
        Path::new(program)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.to_string())
            .into()
    })
}

/// Open a terminal in `cwd` for the folder `group`: reattach block `resume`
/// of the daemon of build `daemon` (this build's when `None`) when it still
/// runs, else start a fresh shell in the same place (in the daemon when
/// it's up, else in a PTY of the view's own). A restored terminal always
/// comes back, with or without its old block. `size` is the grid the pane
/// last had.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open(
    cwd: &Path,
    group: &Path,
    resume: Option<u64>,
    daemon: Option<&str>,
    size: Option<(u16, u16)>,
    style: TerminalStyle,
    window: &mut Window,
    cx: &mut App,
) -> anyhow::Result<Opened> {
    let key = HostKey::of_path(cwd);
    let (program, args, local_cwd) = command_for(&key, cwd);
    let name = terminal_name(&key, &program);
    let (cols, rows) = size.filter(|(cols, rows)| *cols > 1 && *rows > 0).unwrap_or(DEFAULT_SIZE);

    if let Some(id) = resume {
        match self::daemon::attach(daemon, id, cols, rows) {
            Some(Ok(attachment)) => {
                let offline = attachment.offline;
                let resumed = attachment.info.exit_code.is_none() || attachment.replay_len > 0;
                let build = daemon.map(str::to_string).or_else(self::daemon::build);
                match attached(attachment, build, true, (cols, rows), name.clone(), cwd, style.clone(), cx) {
                    Ok(opened) => {
                        if resumed {
                            note_resumed(key.clone(), offline, window, cx);
                        }
                        return Ok(opened);
                    }
                    Err(err) => log::warn!("reattaching block {id} failed ({err:#}); starting a fresh shell"),
                }
            }
            Some(Err(err)) => log::info!("block {id} is gone ({err}); starting a fresh shell"),
            None => log::info!("no daemon for block {id}; starting a fresh shell"),
        }
    }

    let spec = SpawnSpec {
        program,
        args,
        cwd: local_cwd,
        // The daemon outlives this process; give the block this launch's
        // environment, as a PTY of dove's own would have, and Settings ›
        // Terminal's extra environment. Not its TERM or COLORTERM: the
        // daemon sets the ones its PTYs speak, and dove's own came from
        // wherever dove started (`dumb` from a Dock launch's login shell, or
        // the terminal `dove .` ran in).
        env: std::env::vars()
            .filter(|(name, _)| name != "TERM" && name != "COLORTERM")
            .chain(crate::panes::terminal::prefs::env())
            .collect(),
        cols,
        rows,
        host: key.id(),
        group: group.to_string_lossy().into_owned(),
        title: name.to_string(),
    };
    match self::daemon::create(&spec) {
        Some(Ok((build, id))) => match self::daemon::attach(Some(&build), id, cols, rows) {
            Some(Ok(attachment)) => {
                match attached(attachment, Some(build.clone()), false, (cols, rows), name, cwd, style.clone(), cx) {
                    Ok(opened) => return Ok(opened),
                    Err(err) => {
                        log::warn!("showing new block {id} failed: {err:#}");
                        let _ = self::daemon::kill(Some(&build), id);
                    }
                }
            }
            Some(Err(err)) => {
                log::warn!("attaching new block {id} failed: {err}");
                let _ = self::daemon::kill(Some(&build), id);
            }
            None => {}
        },
        // The PTY of the view's own reports it again if it can't start either.
        Some(Err(err)) => log::warn!("the daemon couldn't start {}: {err}", spec.program),
        None => {}
    }

    // Without the daemon: a PTY of the view's own, ending with the window.
    let view = TerminalView::spawn_program_with_env(spec.program, spec.args, spec.cwd, crate::panes::terminal::prefs::env(), style, cx)?;
    Ok(Opened { view, session: None, daemon: None, shell: None })
}

/// A daemon block's input side; dropping it (with its view) detaches,
/// leaving the block running.
struct DaemonLink(AttachLink);

impl StreamLink for DaemonLink {
    fn write(&self, bytes: &[u8]) {
        if let Err(err) = self.0.write(bytes) {
            log::debug!("terminal input lost: {err}");
        }
    }

    fn resize(&self, columns: u16, lines: u16) {
        let _ = self.0.resize(columns, lines);
    }
}

impl Drop for DaemonLink {
    fn drop(&mut self) {
        self.0.detach();
    }
}

/// A view on a daemon block. `resumed`: the block ran before this view,
/// so the first output is scrollback whose queries were answered back
/// then. A block just started has had nobody to answer it yet (ConPTY
/// waits for its cursor-position query), so its first output is live.
#[allow(clippy::too_many_arguments)]
fn attached(
    attachment: Attachment,
    build: Option<String>,
    resumed: bool,
    size: (u16, u16),
    name: SharedString,
    cwd: &Path,
    style: TerminalStyle,
    cx: &mut App,
) -> anyhow::Result<Opened> {
    let Attachment { info, replay_len, events, link, .. } = attachment;
    let mut replay_pending = resumed && replay_len > 0;
    let events = events.into_iter().map_while(move |event| match event {
        AttachEvent::Output(bytes) if std::mem::take(&mut replay_pending) => Some(StreamEvent::Replay(bytes)),
        AttachEvent::Output(bytes) => Some(StreamEvent::Output(bytes)),
        AttachEvent::Exited(code) => Some(StreamEvent::Exited(code)),
        AttachEvent::Closed => None,
    });
    let view = TerminalView::attach_stream(
        Arc::new(DaemonLink(link)),
        events,
        size,
        name,
        Some(cwd.to_path_buf()),
        style,
        cx,
    )?;
    if let Some(hosts) = hosts(cx) {
        let owner = build.clone().unwrap_or_default();
        hosts.update(cx, |hosts, _| hosts.own(&owner, info.id));
    }
    Ok(Opened { view, session: Some(info.id), daemon: build, shell: Some((info.program.clone(), info.started_ms)) })
}

/// A terminal pane left the dock. Closing its tab closes its block; a
/// folder switch, which also empties the dock, leaves the folder's blocks
/// running with its saved layout, and so does a pane whose block another
/// pane has since taken over (a layout replaced by its restored self).
pub(crate) fn removed(session: Option<u64>, daemon: Option<String>, group: &Path, cx: &mut App) {
    let Some(id) = session else { return };
    let current = cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf());
    if !current.is_some_and(|root| same_root(&root, group)) {
        return;
    }
    if let Some(hosts) = hosts(cx) {
        let owner = daemon.clone().unwrap_or_default();
        let held = hosts.update(cx, |hosts, cx| {
            cx.notify();
            hosts.disown(&owner, id)
        });
        if held {
            return;
        }
    }
    cx.background_executor()
        .spawn(async move {
            if let Some(Err(err)) = self::daemon::kill(daemon.as_deref(), id) {
                log::warn!("closing block {id}: {err}");
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn commands_follow_the_folder_host() {
        let (program, args, cwd) = command_for(
            &HostKey::Ssh("build-box".into()),
            &host::ssh_path("build-box", "/home/can/kestrel"),
        );
        assert_eq!(program, "ssh");
        assert_eq!(args[..2], ["-tt", "build-box"]);
        assert!(args[2].starts_with("cd /home/can/kestrel "));
        assert_eq!(cwd, None);

        // The bare host: its login folder.
        let (_, args, _) = command_for(&HostKey::Ssh("b".into()), &host::ssh_path("b", "/"));
        assert_eq!(args, ["-tt", "b"]);

        let (program, args, _) =
            command_for(&HostKey::Wsl("Ubuntu".into()), Path::new(r"\\wsl.localhost\Ubuntu\home\can"));
        assert_eq!(program, "wsl.exe");
        assert_eq!(args, ["-d", "Ubuntu", "--cd", "/home/can"]);
    }

    #[test]
    fn names_are_hosts_or_shells() {
        assert_eq!(terminal_name(&HostKey::Local, "/usr/bin/bash"), "bash");
        // A Windows program path only names the local shell on Windows.
        #[cfg(windows)]
        assert_eq!(terminal_name(&HostKey::Local, r"C:\Program Files\PowerShell\7\pwsh.exe"), "pwsh");
    }
}
