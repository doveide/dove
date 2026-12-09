//! Remote hosts in the UI (frame 13047, "Sessions & remote hosts").
//!
//! A project lives on a host, and its root path says which (see
//! [`dove_remote::host`]): an ordinary path is this PC, a
//! `\\wsl.localhost\<distro>\…` path a WSL distro, a `dove-ssh:<alias>/…` path an
//! SSH host. Everything follows from the root:
//!
//! - the host item in the status bar (on a remote host) and the host
//!   switcher it opens (Ctrl+Shift+J anywhere): this PC with its sessions,
//!   the SSH hosts in `~/.ssh/config`, the WSL distros, "Add a host…";
//! - terminals run `ssh -tt <alias>` / `wsl.exe -d <distro>` through the
//!   persistence daemon ([`daemon`]), which keeps them, with scrollback,
//!   while the window is closed; reattaching says so ([`resumed_words`]);
//! - files on SSH hosts are listed, read and written over SFTP ([`fs`]);
//!   WSL files are ordinary `\\wsl.localhost` paths;
//! - file panes and their breadcrumbs show the host.
//!
//! A "session" in the switcher is a project folder with blocks in the
//! daemon on that host: the daemon groups its PTYs by host and folder.

mod daemon;
pub(crate) mod fs;
mod switcher;
pub(crate) mod terminal;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dove_remote::{
    daemon::SessionInfo,
    host::{self, HostKey, Probe},
    ssh_config::{SshConfig, SshHost},
    wsl,
};
use dove_os::shells::{WslDistro, WslState};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, WindowExt as _, h_flex,
    notification::{Notification, NotificationType},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    panes::PaneDeps,
    project::NoticeLevel,
    settings,
    theme::{Tokens, tokens},
};

pub(crate) use switcher::HostSwitcher;

actions!(
    dove,
    [
        /// The host switcher: this PC, SSH hosts and WSL distros, and the
        /// sessions on each.
        SwitchHost,
    ]
);

/// How often hosts are re-read and probed while the switcher is open, and
/// the current SSH host's latency while it is the project's host.
const REFRESH: Duration = Duration::from_secs(10);
/// How often the daemon's sessions are listed while the switcher is open.
const SESSIONS_REFRESH: Duration = Duration::from_secs(3);
/// A TCP connect slower than this counts as unreachable.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
/// Blocks of a folder no pane claimed this long after it opened are
/// leftovers (a crash before the layout was saved) and are closed.
const ORPHAN_GRACE: Duration = Duration::from_secs(20);
/// A block with no output for this long reads "idle".
const IDLE_AFTER: Duration = Duration::from_secs(10 * 60);
/// Reattached blocks arriving within this window make one toast.
const RESUME_BATCH: Duration = Duration::from_millis(700);

/// Run as the persistence daemon when started with `--daemon` (and
/// `--daemon-dir <dir>`, the build's daemon dir); returns whether it did
/// (and the process should exit).
pub fn run_daemon_if_asked() -> bool {
    let mut args = std::env::args_os().skip(1);
    if !args.any(|arg| arg == "--daemon") {
        return false;
    }
    let mut args = std::env::args_os().skip(1);
    let dir = args
        .by_ref()
        .find(|arg| arg == "--daemon-dir")
        .and_then(|_| args.next())
        .map(PathBuf::from)
        .unwrap_or_else(dove_remote::daemon::default_state_dir);
    if let Err(err) = dove_remote::daemon::run(&dir) {
        eprintln!("dove daemon: {err}");
        std::process::exit(1);
    }
    true
}

/// An SSH host and how it answered the last probe.
#[derive(Clone, Debug)]
pub(crate) struct SshEntry {
    pub host: SshHost,
    pub probe: Option<Result<Probe, String>>,
}

impl SshEntry {
    fn transport(&self) -> String {
        let probe = self.probe.as_ref().map(|probe| probe.clone().map_err(std::io::Error::other));
        host::ssh_transport_label(&self.host, probe.as_ref())
    }
}

/// What dove knows about hosts, shared by the status bar item, the switcher and the
/// terminals.
pub(crate) struct Hosts {
    local_name: SharedString,
    ssh: Vec<SshEntry>,
    wsl: Vec<WslDistro>,
    sessions: Vec<SessionInfo>,
    switcher: Option<(Entity<HostSwitcher>, Subscription)>,
    /// The folder last open on each host (by [`HostKey::id`]).
    last_roots: HashMap<String, PathBuf>,
    /// Blocks attached by this window, as (daemon build, session id):
    /// everything else of the current folder is a leftover once
    /// [`ORPHAN_GRACE`] passed.
    owned: Vec<(String, u64)>,
    /// The folder open now and since when, and whether its leftovers were
    /// closed.
    current: Option<(PathBuf, Instant, bool)>,
    last_hosts_refresh: Option<Instant>,
    last_sessions_refresh: Option<Instant>,
    /// Blocks reattached in the last moments, for the "Back on" toast.
    resumed: Option<Resumed>,
    /// Hosts the switcher is resolving a folder on ("connecting…").
    pub(crate) connecting: Option<HostKey>,
}

struct Resumed {
    host: HostKey,
    count: usize,
    offline: Duration,
    /// Every block of it was detached before this dove started.
    relaunched: bool,
    _flush: Task<()>,
}

struct HostsGlobal(Entity<Hosts>);

impl Global for HostsGlobal {}

/// When this dove started ([`init`]): set then, not on first use, as it
/// tells blocks its last run left from ones a closed window left.
static LAUNCHED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// The folders last open on each host, kept across launches.
#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    last_roots: HashMap<String, PathBuf>,
}

fn stored_path() -> PathBuf {
    settings::config_dir().join("remote.json")
}

/// Start the daemon connection and host discovery.
pub fn init(cx: &mut App) {
    daemon::start();
    LAUNCHED.get_or_init(Instant::now);
    let stored: Stored = std::fs::read_to_string(stored_path())
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let hosts = cx.new(|_| Hosts {
        local_name: host::local_name().into(),
        ssh: Vec::new(),
        wsl: Vec::new(),
        sessions: Vec::new(),
        switcher: None,
        last_roots: stored.last_roots,
        owned: Vec::new(),
        current: None,
        last_hosts_refresh: None,
        last_sessions_refresh: None,
        resumed: None,
        connecting: None,
    });
    cx.set_global(HostsGlobal(hosts.clone()));
    // The status bar's host item shows what's here (latency, reachability).
    cx.observe(&hosts, |_, cx| cx.refresh_windows()).detach();
    refresh_hosts(&hosts, cx);
    refresh_sessions(&hosts, cx);
    let weak = hosts.downgrade();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let Some(hosts) = weak.upgrade() else { break };
            cx.update(|cx| tick(&hosts, cx));
        }
    })
    .detach();
}

pub(crate) fn hosts(cx: &App) -> Option<Entity<Hosts>> {
    cx.try_global::<HostsGlobal>().map(|global| global.0.clone())
}

/// The root of the folder open in the workspace.
fn current_root(cx: &App) -> Option<PathBuf> {
    cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_millis() as u64).unwrap_or(0)
}

/// Once a second: follow the open folder (its host's last folder, leftover
/// blocks) and keep what's on screen fresh.
fn tick(hosts: &Entity<Hosts>, cx: &mut App) {
    let root = current_root(cx);
    let switcher_open = hosts.read(cx).switcher.is_some();
    let mut collect = None;
    hosts.update(cx, |this, cx| {
        if let Some(root) = &root {
            let changed = this.current.as_ref().is_none_or(|(current, ..)| !same_root(current, root));
            if changed {
                this.current = Some((root.clone(), Instant::now(), false));
                this.remember_root(root);
                cx.notify();
            }
            if let Some((root, since, collected)) = &mut this.current
                && !*collected
                && since.elapsed() >= ORPHAN_GRACE
            {
                *collected = true;
                collect = Some((root.clone(), this.owned.clone()));
            }
        }
    });
    if let Some((root, owned)) = collect {
        close_leftovers(root, owned, cx);
    }
    let (hosts_due, sessions_due) = {
        let this = hosts.read(cx);
        let due = |last: Option<Instant>, every: Duration| last.is_none_or(|last| last.elapsed() >= every);
        let on_ssh = root.as_deref().is_some_and(|root| matches!(HostKey::of_path(root), HostKey::Ssh(_)));
        (
            (switcher_open || on_ssh) && due(this.last_hosts_refresh, REFRESH),
            switcher_open && due(this.last_sessions_refresh, SESSIONS_REFRESH),
        )
    };
    if hosts_due {
        refresh_hosts(hosts, cx);
    }
    if sessions_due {
        refresh_sessions(hosts, cx);
    }
}

/// Close the blocks of `root` that no pane of this window attached.
fn close_leftovers(root: PathBuf, owned: Vec<(String, u64)>, cx: &mut App) {
    cx.background_executor()
        .spawn(async move {
            let Some(Ok(sessions)) = daemon::list() else { return };
            for (build, session) in sessions {
                let ours = same_root(Path::new(&session.group), &root);
                if ours && !session.attached && !owned.iter().any(|(b, id)| *b == build && *id == session.id) {
                    log::info!("closing leftover block {} ({}) of {}", session.id, session.title, root.display());
                    let _ = daemon::kill(Some(&build), session.id);
                }
            }
        })
        .detach();
}

/// Re-read `~/.ssh/config` and `wsl -l -v`, and probe the SSH hosts.
fn refresh_hosts(hosts: &Entity<Hosts>, cx: &mut App) {
    hosts.update(cx, |this, _| this.last_hosts_refresh = Some(Instant::now()));
    let weak = hosts.downgrade();
    cx.spawn(async move |cx| {
        let (ssh, wsl) = cx
            .background_executor()
            .spawn(async move {
                let ssh: Vec<SshEntry> = SshConfig::load_default()
                    .hosts()
                    .into_iter()
                    .filter(is_shell_host)
                    .map(|host| {
                        let probe = host.is_direct().then(|| host::probe(&host, PROBE_TIMEOUT).map_err(|err| err.to_string()));
                        SshEntry { host, probe }
                    })
                    .collect();
                (ssh, dove_os::shells::wsl_distros())
            })
            .await;
        let _ = weak.update(cx, |this, cx| {
            this.ssh = ssh;
            this.wsl = wsl;
            cx.notify();
        });
    })
    .detach();
}

/// Git forges (`User git`, as for github.com) take no shell sessions.
fn is_shell_host(host: &SshHost) -> bool {
    host.user.as_deref() != Some("git")
}

fn refresh_sessions(hosts: &Entity<Hosts>, cx: &mut App) {
    hosts.update(cx, |this, _| this.last_sessions_refresh = Some(Instant::now()));
    let weak = hosts.downgrade();
    cx.spawn(async move |cx| {
        let listed = cx.background_executor().spawn(async move { daemon::list() }).await;
        if let Some(Ok(sessions)) = listed {
            let _ = weak.update(cx, |this, cx| {
                this.sessions = sessions.into_iter().map(|(_, session)| session).collect();
                cx.notify();
            });
        }
    })
    .detach();
}

pub(crate) fn same_root(a: &Path, b: &Path) -> bool {
    settings::project_key(&normal_root(a)) == settings::project_key(&normal_root(b))
}

/// `\\?\UNC\wsl.localhost\…` as `\\wsl.localhost\…`, so both spellings of
/// a WSL folder group together.
fn normal_root(path: &Path) -> PathBuf {
    match wsl::split_unc(path) {
        Some((distro, linux)) => wsl::unc_path(&distro, &linux),
        None => path.to_path_buf(),
    }
}

impl Hosts {
    fn remember_root(&mut self, root: &Path) {
        let key = HostKey::of_path(root).id();
        if self.last_roots.get(&key).is_some_and(|last| same_root(last, root)) {
            return;
        }
        self.last_roots.insert(key, normal_root(root));
        let stored = Stored { last_roots: self.last_roots.clone() };
        if let Err(err) = settings::write_json(&stored_path(), &stored) {
            log::warn!("could not save remote hosts: {err:#}");
        }
    }

    /// A view attached block `id` of daemon `build` (several may, one at a
    /// time: a newer attach takes the block over).
    pub(crate) fn own(&mut self, build: &str, id: u64) {
        self.owned.push((build.to_string(), id));
    }

    /// A view of block `id` went away; whether another view still holds it.
    fn disown(&mut self, build: &str, id: u64) -> bool {
        if let Some(ix) = self.owned.iter().position(|(b, owned)| b == build && *owned == id) {
            self.owned.remove(ix);
        }
        let held = self.owned.iter().any(|(b, owned)| b == build && *owned == id);
        if !held {
            self.sessions.retain(|session| session.id != id);
        }
        held
    }

    /// The name a host is listed by: "studio", "build-box", "wsl: Ubuntu".
    pub(crate) fn label(&self, key: &HostKey) -> SharedString {
        match key {
            HostKey::Local => self.local_name.clone(),
            HostKey::Ssh(alias) => alias.clone().into(),
            HostKey::Wsl(distro) => format!("wsl: {distro}").into(),
        }
    }

    fn ssh_entry(&self, alias: &str) -> Option<&SshEntry> {
        self.ssh.iter().find(|entry| entry.host.alias == alias)
    }

    /// The sessions on `key`: each folder with blocks there, most recently
    /// active first.
    pub(crate) fn sessions_on(&self, key: &HostKey) -> Vec<SessionGroup> {
        let id = key.id();
        let mut groups: Vec<SessionGroup> = Vec::new();
        for session in self.sessions.iter().filter(|session| session.host == id) {
            let root = PathBuf::from(&session.group);
            match groups.iter_mut().find(|group| same_root(&group.root, &root)) {
                Some(group) => {
                    group.blocks += 1;
                    group.started_ms = group.started_ms.min(session.started_ms);
                    group.last_output_ms = group.last_output_ms.max(session.last_output_ms);
                }
                None => groups.push(SessionGroup {
                    root,
                    blocks: 1,
                    started_ms: session.started_ms,
                    last_output_ms: session.last_output_ms,
                }),
            }
        }
        groups.sort_by_key(|group| std::cmp::Reverse(group.last_output_ms));
        groups
    }

    /// Every host to list: this PC, the SSH hosts, the WSL distros, plus
    /// hosts with sessions that are no longer configured.
    pub(crate) fn keys(&self) -> Vec<HostKey> {
        let mut keys = vec![HostKey::Local];
        keys.extend(self.ssh.iter().map(|entry| HostKey::Ssh(entry.host.alias.clone())));
        keys.extend(self.wsl.iter().map(|distro| HostKey::Wsl(distro.name.clone())));
        for session in &self.sessions {
            if let Some(key) = HostKey::parse(&session.host)
                && !keys.contains(&key)
            {
                keys.push(key);
            }
        }
        keys
    }

    /// The host's second line: "this PC · 2 sessions", "ssh · 18 ms ·
    /// Tailscale", "local VM · 1 session".
    pub(crate) fn detail(&self, key: &HostKey, with_sessions: bool) -> SharedString {
        let mut parts: Vec<String> = Vec::new();
        match key {
            HostKey::Local => parts.push("this PC".into()),
            HostKey::Ssh(alias) => parts.push(match self.ssh_entry(alias) {
                Some(entry) => entry.transport(),
                None => "ssh · not in ~/.ssh/config".into(),
            }),
            HostKey::Wsl(name) => {
                parts.push("local VM".into());
                match self.wsl.iter().find(|distro| &distro.name == name).map(|distro| &distro.state) {
                    Some(WslState::Stopped) => parts.push("stopped".into()),
                    Some(WslState::Other(state)) => parts.push(state.to_lowercase()),
                    _ => {}
                }
            }
        }
        if self.connecting.as_ref() == Some(key) {
            parts.push("connecting…".into());
        } else if with_sessions {
            let count = self.sessions_on(key).len();
            if count > 0 {
                parts.push(format!("{count} session{}", if count == 1 { "" } else { "s" }));
            }
        }
        parts.join(" · ").into()
    }

    /// The status bar item's status: reachable, and the latency text when
    /// known.
    fn host_status(&self, key: &HostKey) -> (bool, Option<SharedString>) {
        match key {
            HostKey::Local => (true, None),
            HostKey::Ssh(alias) => match self.ssh_entry(alias).and_then(|entry| entry.probe.clone()) {
                Some(Ok(probe)) => (true, Some(host::format_latency(probe.latency).into())),
                Some(Err(_)) => (false, Some("offline".into())),
                // Through a jump host, or not probed yet.
                None => (true, None),
            },
            HostKey::Wsl(name) => {
                let running = self.wsl.iter().any(|distro| &distro.name == name && distro.state == WslState::Running);
                (running, Some(if running { "VM" } else { "stopped" }.into()))
            }
        }
    }
}

/// One session in the switcher: a folder with blocks on a host.
#[derive(Clone, Debug)]
pub(crate) struct SessionGroup {
    pub root: PathBuf,
    pub blocks: usize,
    pub started_ms: u64,
    pub last_output_ms: u64,
}

impl SessionGroup {
    pub(crate) fn name(&self) -> SharedString {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .or_else(|| host::split_ssh_path(&self.root).map(|(_, posix)| posix))
            .unwrap_or_else(|| self.root.to_string_lossy().into_owned())
            .into()
    }

    /// "4 blocks · up 3 d", "1 block · idle".
    pub(crate) fn detail(&self, now_ms: u64) -> SharedString {
        let blocks = format!("{} block{}", self.blocks, if self.blocks == 1 { "" } else { "s" });
        let quiet = Duration::from_millis(now_ms.saturating_sub(self.last_output_ms));
        if quiet >= IDLE_AFTER {
            return format!("{blocks} · idle").into();
        }
        let up = Duration::from_millis(now_ms.saturating_sub(self.started_ms));
        format!("{blocks} · up {}", format_age(up)).into()
    }
}

/// "45 s", "12 min", "5 h", "3 d".
pub(crate) fn format_age(age: Duration) -> String {
    let secs = age.as_secs();
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else if secs < 86_400 {
        format!("{} h", secs / 3600)
    } else {
        format!("{} d", secs / 86_400)
    }
}

/// "2.1 s", "48 s", "3 min", "2 h", "4 d".
pub(crate) fn format_offline(offline: Duration) -> String {
    if offline < Duration::from_secs(10) {
        format!("{:.1} s", offline.as_secs_f64())
    } else {
        format_age(offline)
    }
}

/// The icon a host is drawn with.
pub(crate) fn host_icon(key: &HostKey) -> IconName {
    match key {
        HostKey::Local => IconName::Laptop,
        HostKey::Ssh(_) => IconName::Server,
        HostKey::Wsl(_) => IconName::HardDrive,
    }
}

/// The short name on crumbs, badges and terminal tabs: "build-box",
/// "Ubuntu".
pub(crate) fn short_label(key: &HostKey) -> Option<SharedString> {
    match key {
        HostKey::Local => None,
        HostKey::Ssh(alias) => Some(alias.clone().into()),
        HostKey::Wsl(distro) => Some(distro.clone().into()),
    }
}

/// A file pane header's host badge (the design's "remote" chip), for a
/// file on a remote host.
pub(crate) fn host_badge(path: &Path, t: &Tokens) -> Option<AnyElement> {
    let key = HostKey::of_path(path);
    let label = short_label(&key)?;
    Some(
        h_flex()
            .flex_none()
            .gap(px(5.))
            .px(px(8.))
            .py(px(2.))
            .rounded(px(20.))
            .bg(t.raised_bg)
            .text_size(px(11.5))
            .text_color(t.text_secondary)
            .child(Icon::new(host_icon(&key)).size(px(12.)).text_color(t.text_secondary))
            .child(label)
            .into_any_element(),
    )
}

/// The start of a file pane's breadcrumb for a file on a remote host:
/// the host and the file's folder in one (`build-box: ~/kestrel/src`),
/// standing in for the folder crumbs.
pub(crate) fn file_crumb_lead(path: &Path, t: &Tokens) -> Option<AnyElement> {
    let key = HostKey::of_path(path);
    let label = short_label(&key)?;
    let dir = match &key {
        HostKey::Ssh(alias) => host::split_ssh_path(path.parent()?).map(|(_, posix)| fs::home_relative(alias, &posix)),
        HostKey::Wsl(_) => wsl::split_unc(path.parent()?).map(|(_, linux)| linux),
        HostKey::Local => None,
    }?;
    Some(
        h_flex()
            .flex_none()
            .gap(px(6.))
            .child(Icon::new(host_icon(&key)).size(px(12.)).text_color(t.text_muted))
            .child(format!("{label}:"))
            .child(div().font_family(t.mono_font.clone()).child(dir))
            .into_any_element(),
    )
}

/// Whether `path` is on a remote host.
pub(crate) fn is_remote(path: &Path) -> bool {
    !HostKey::of_path(path).is_local()
}

/// The status bar's item for a project on a remote host: the host, a
/// status dot and its latency. It opens the host switcher, and stays
/// pressed while the switcher is open.
pub(crate) fn status_item(root: &Path, cx: &App) -> Option<AnyElement> {
    let key = HostKey::of_path(root);
    let label = short_label(&key)?;
    let hosts = hosts(cx)?;
    let hosts = hosts.read(cx);
    let (reachable, status) = hosts.host_status(&key);
    let t = tokens(cx);
    Some(
        crate::kit::status_item("status-host", &t)
            .when(hosts.switcher.is_some(), |this| this.bg(t.veil(0x1a)))
            .when(hosts.switcher.is_none(), |this| {
                this.tooltip(|window, cx| Tooltip::new("Switch host").action(&SwitchHost, None).build(window, cx))
            })
            .child(Icon::new(host_icon(&key)).size(px(14.)).text_color(t.text_secondary))
            .child(label)
            .child(crate::kit::dot(if reachable { t.green } else { t.red }))
            .when_some(status, |this, status| this.child(div().text_color(t.text_muted).child(status)))
            .on_click(|_, window, cx| toggle_switcher(window, cx))
            .into_any_element(),
    )
}

/// Open the host switcher, or close it when open.
pub fn toggle_switcher(window: &mut Window, cx: &mut App) {
    let Some(hosts) = hosts(cx) else { return };
    if hosts.read(cx).switcher.is_some() {
        close_switcher(cx);
        return;
    }
    let switcher = cx.new(|cx| HostSwitcher::new(hosts.clone(), window, cx));
    let subscription = cx.subscribe(&switcher, |_, _: &switcher::Dismissed, cx| close_switcher(cx));
    hosts.update(cx, |this, cx| {
        this.switcher = Some((switcher.clone(), subscription));
        this.last_sessions_refresh = None;
        this.last_hosts_refresh = None;
        cx.notify();
    });
    refresh_hosts(&hosts, cx);
    refresh_sessions(&hosts, cx);
    switcher.update(cx, |switcher, cx| switcher.focus(window, cx));
    window.refresh();
}

fn close_switcher(cx: &mut App) {
    let Some(hosts) = hosts(cx) else { return };
    hosts.update(cx, |this, cx| {
        this.switcher = None;
        this.connecting = None;
        cx.notify();
    });
    cx.refresh_windows();
}

/// The open switcher, drawn over the workspace.
pub(crate) fn overlay(cx: &App) -> Option<AnyElement> {
    let hosts = hosts(cx)?;
    let (switcher, _) = hosts.read(cx).switcher.as_ref()?;
    Some(switcher.clone().into_any_element())
}

/// A terminal attached to a block that was already running: counted
/// towards the toast shown once the restore settles ([`resumed_words`]).
pub(crate) fn note_resumed(key: HostKey, offline: Option<Duration>, window: &mut Window, cx: &mut App) {
    let Some(hosts) = hosts(cx) else { return };
    let offline = offline.unwrap_or_default();
    // Detached before this dove started: its last run left it (a quit and
    // relaunch), not a window closed since.
    let relaunched = LAUNCHED.get().is_some_and(|launched| offline >= launched.elapsed());
    let flush = window.spawn(cx, {
        let hosts = hosts.downgrade();
        async move |cx| {
            cx.background_executor().timer(RESUME_BATCH).await;
            let _ = cx.update(|window, cx| {
                let Some(hosts) = hosts.upgrade() else { return };
                let resumed = hosts.update(cx, |this, _| this.resumed.take());
                if let Some(resumed) = resumed {
                    let label = (resumed.host != HostKey::Local).then(|| hosts.read(cx).label(&resumed.host));
                    if let Some((title, detail)) = resumed_words(label.as_deref(), resumed.count, resumed.offline, resumed.relaunched) {
                        show_resumed(title.into(), detail.into(), window, cx);
                    }
                }
            });
        }
    });
    hosts.update(cx, |this, _| {
        let (count, longest, host, all_relaunched) = match this.resumed.take() {
            Some(previous) => (previous.count + 1, previous.offline.max(offline), previous.host, previous.relaunched && relaunched),
            None => (1, offline, key, relaunched),
        };
        this.resumed = Some(Resumed { host, count, offline: longest, relaunched: all_relaunched, _flush: flush });
    });
}

/// What the toast says of `count` terminals reattached on the host named
/// `remote` (`None`: this PC), detached for `offline`; `None` when it says
/// nothing. Their blocks kept running in the daemon either way: after a
/// quit and relaunch (`relaunched`), which on this PC is how terminals
/// always come back and needs no word, or while their window was closed.
/// Nothing went offline.
fn resumed_words(remote: Option<&str>, count: usize, offline: Duration, relaunched: bool) -> Option<(String, String)> {
    let terminals = if count == 1 { "1 terminal".to_owned() } else { format!("{count} terminals") };
    let they = if count == 1 { "It" } else { "They" };
    match (remote, relaunched) {
        (None, true) => None,
        (None, false) => Some((
            format!("Reattached {terminals}"),
            format!("{they} kept running while the window was closed ({}), scrollback kept", format_offline(offline)),
        )),
        (Some(host), true) => Some((format!("Back on {host}"), format!("{terminals} kept running while dove was closed, scrollback kept"))),
        (Some(host), false) => Some((
            format!("Back on {host}"),
            format!("{terminals} kept running while the window was closed ({}), scrollback kept", format_offline(offline)),
        )),
    }
}

/// The reattach toast ([`resumed_words`]), also listed under the bell.
fn show_resumed(title: SharedString, detail: SharedString, window: &mut Window, cx: &mut App) {
    let t = tokens(cx);
    let (toast_title, toast_detail) = (title.clone(), detail.clone());
    let notification = Notification::new()
        .w(px(370.))
        .py(px(12.))
        .px(px(14.))
        .rounded(px(14.))
        .bg(t.popover_bg)
        .border_color(t.glass_border)
        .content(move |_, _, cx| {
            let t = tokens(cx);
            h_flex()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(30.))
                        .rounded_full()
                        .bg(t.status_done.opacity(0.133))
                        .child(Icon::new(IconName::SquareTerminal).size(px(15.)).text_color(t.status_done)),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(toast_title.clone()),
                        )
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(toast_detail.clone())),
                )
                .into_any_element()
        });
    window.push_notification(notification, cx);
    if let Some(deps) = cx.try_global::<PaneDeps>() {
        let project = deps.project.clone();
        project.update(cx, |project, cx| project.push_notice(NoticeLevel::Success, format!("{title} · {detail}"), cx));
    }
}

/// An error toast that's also listed under the bell.
fn notify_error(text: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::new().message(text.clone()).with_type(NotificationType::Error), cx);
    if let Some(deps) = cx.try_global::<PaneDeps>() {
        let project = deps.project.clone();
        project.update(cx, |project, cx| project.push_notice(NoticeLevel::Error, text, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn session_details() {
        let now = 10 * 86_400_000;
        let group = SessionGroup { root: "x".into(), blocks: 4, started_ms: now - 3 * 86_400_000, last_output_ms: now - 1000 };
        assert_eq!(group.detail(now), "4 blocks · up 3 d");
        let idle = SessionGroup { blocks: 1, last_output_ms: now - 11 * 60_000, ..group };
        assert_eq!(idle.detail(now), "1 block · idle");
    }

    #[test]
    fn reattached_terminals_say_what_kept_them() {
        let offline = Duration::from_millis(7_300);
        assert_eq!(resumed_words(None, 1, offline, true), None, "a relaunch brings this PC's terminals back unannounced");
        assert_eq!(
            resumed_words(None, 1, offline, false),
            Some(("Reattached 1 terminal".into(), "It kept running while the window was closed (7.3 s), scrollback kept".into()))
        );
        assert_eq!(
            resumed_words(None, 3, offline, false),
            Some(("Reattached 3 terminals".into(), "They kept running while the window was closed (7.3 s), scrollback kept".into()))
        );
        assert_eq!(
            resumed_words(Some("build-box"), 2, Duration::from_secs(90), true),
            Some(("Back on build-box".into(), "2 terminals kept running while dove was closed, scrollback kept".into()))
        );
        for (remote, count, relaunched) in [(None, 1, false), (Some("build-box"), 1, true), (Some("build-box"), 1, false)] {
            let (title, detail) = resumed_words(remote, count, offline, relaunched).unwrap();
            assert!(!title.contains("offline") && !detail.contains("offline") && !detail.contains("block"), "{title} · {detail}");
        }
    }

    #[test]
    fn offline_and_age_formatting() {
        assert_eq!(format_offline(Duration::from_millis(2_100)), "2.1 s");
        assert_eq!(format_offline(Duration::from_secs(48)), "48 s");
        assert_eq!(format_offline(Duration::from_secs(185)), "3 min");
        assert_eq!(format_age(Duration::from_secs(7_300)), "2 h");
    }

    #[test]
    fn sessions_group_by_folder_on_their_host() {
        let session = |id: u64, host: &str, group: &str, last: u64| SessionInfo {
            id,
            host: host.into(),
            group: group.into(),
            title: "pwsh".into(),
            program: "pwsh".into(),
            args: Vec::new(),
            cwd: None,
            started_ms: 100 * id,
            last_output_ms: last,
            attached: false,
            detached_ms: None,
            exit_code: None,
            scrollback_bytes: 0,
        };
        let hosts = Hosts {
            local_name: "studio".into(),
            ssh: Vec::new(),
            wsl: Vec::new(),
            sessions: vec![
                session(1, "ssh:build-box", "dove-ssh:build-box/home/can/kestrel", 50),
                session(2, "ssh:build-box", "dove-ssh:build-box/home/can/kestrel", 900),
                session(3, "ssh:build-box", "dove-ssh:build-box/home/can/scratch", 10),
                session(4, "local", r"C:\code\dove", 5),
            ],
            switcher: None,
            last_roots: HashMap::new(),
            owned: Vec::new(),
            current: None,
            last_hosts_refresh: None,
            last_sessions_refresh: None,
            resumed: None,
            connecting: None,
        };
        let groups = hosts.sessions_on(&HostKey::Ssh("build-box".into()));
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name(), "kestrel");
        assert_eq!(groups[0].blocks, 2);
        assert_eq!(groups[0].started_ms, 100);
        assert_eq!(groups[1].name(), "scratch");
        assert_eq!(hosts.detail(&HostKey::Local, true), "this PC · 1 session");
        assert_eq!(hosts.keys(), [HostKey::Local, HostKey::Ssh("build-box".into())]);
    }

    #[test]
    fn wsl_roots_group_across_spellings() {
        assert!(same_root(Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\root"), Path::new(r"\\wsl.localhost\Ubuntu\root")));
        assert!(!same_root(Path::new(r"C:\a"), Path::new(r"C:\b")));
    }
}
