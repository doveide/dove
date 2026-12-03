//! The host switcher (frame 13047): a search field, then each host (this
//! PC, the SSH hosts, the WSL distros) with its transport, latency and
//! sessions; the project's host is ticked and lists its sessions, the
//! current one marked. "Add a host…" adds an SSH host to `~/.ssh/config`.
//! A footer says whether the daemon keeps blocks running.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use dove_remote::{
    host::{self, HostKey},
    sftp,
    wsl,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Hosts, current_root, daemon, host_icon, notify_error, now_ms, same_root};
use crate::{
    motion,
    panes::{HOVER_EASE, PaneDeps, ease, ease_id},
    theme::{Tokens, tokens},
};

const WIDTH: Pixels = px(430.);
/// The card's distance from the window's right edge and the strip's bottom.
const RIGHT_INSET: Pixels = px(20.);
const TOP_GAP: Pixels = px(4.);
/// How long connecting to an SSH host may take before giving up.
const CONNECT_WAIT: Duration = Duration::from_secs(20);

/// The switcher asks to be closed.
pub(crate) struct Dismissed;

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Host(HostKey),
    Session { root: PathBuf },
    /// A folder typed into the search field (`~/kestrel`, `/srv/app`), to
    /// open on the project's remote host.
    Folder { key: HostKey, dir: String },
    Add,
}

pub(crate) struct HostSwitcher {
    hosts: Entity<Hosts>,
    query: Entity<InputState>,
    /// The keyboard's row.
    selected: usize,
    /// Whether the keyboard picked a row (typing or arrows): only then is
    /// the selected row lit.
    keyed: bool,
    hovered: Option<usize>,
    opened: Instant,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Dismissed> for HostSwitcher {}

impl HostSwitcher {
    pub(crate) fn new(hosts: Entity<Hosts>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find a host or session…"));
        let subscriptions = vec![
            cx.subscribe(&query, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.selected = 0;
                    this.keyed = true;
                    cx.notify();
                }
            }),
            cx.observe(&hosts, |_, _, cx| cx.notify()),
        ];
        Self {
            hosts,
            query,
            selected: 0,
            keyed: false,
            hovered: None,
            opened: Instant::now(),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| query.focus(window, cx));
    }

    /// The rows to show for the query: every host, the project host's
    /// sessions under it (or, searching, every matching session), then
    /// "Add a host…".
    fn rows(&self, current: &HostKey, cx: &App) -> Vec<Row> {
        let hosts = self.hosts.read(cx);
        let query = self.query.read(cx).value().trim().to_lowercase();
        let matches = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        let mut rows = Vec::new();
        let typed = self.query.read(cx).value().trim().to_string();
        if !current.is_local() && (typed.starts_with('/') || typed.starts_with('~')) {
            rows.push(Row::Folder { key: current.clone(), dir: typed });
        }
        for key in hosts.keys() {
            let label = hosts.label(&key);
            let host_matches = matches(&label) || matches(&hosts.detail(&key, false));
            let sessions: Vec<_> = hosts
                .sessions_on(&key)
                .into_iter()
                .filter(|group| {
                    if query.is_empty() {
                        &key == current
                    } else {
                        host_matches || matches(&group.name())
                    }
                })
                .collect();
            if host_matches || !sessions.is_empty() {
                rows.push(Row::Host(key.clone()));
                rows.extend(sessions.into_iter().map(|group| Row::Session { root: group.root }));
            }
        }
        rows.push(Row::Add);
        rows
    }

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.selected = self.selected.saturating_sub(1);
        self.keyed = true;
        cx.notify();
    }

    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.selected += 1;
        self.keyed = true;
        cx.notify();
    }

    fn confirm(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let current = current_key(cx);
        let rows = self.rows(&current, cx);
        if let Some(row) = rows.get(self.selected.min(rows.len().saturating_sub(1))).cloned() {
            self.activate(row, window, cx);
        }
    }

    fn dismiss(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(Dismissed);
    }

    fn activate(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        match row {
            Row::Host(key) => go_to_host(&self.hosts, key, window, cx),
            Row::Session { root } => {
                cx.emit(Dismissed);
                open_root(root, window, cx);
            }
            Row::Folder { key: HostKey::Ssh(alias), dir } => {
                let on = alias.clone();
                let pick = move |home: &str| host::ssh_path(&on, &expand_tilde(&dir, home));
                connect_then_open(&self.hosts, alias, Box::new(pick), window, cx)
            }
            Row::Folder { key: HostKey::Wsl(distro), dir } => open_in_wsl(&self.hosts, distro, dir, window, cx),
            Row::Folder { key: HostKey::Local, .. } => {}
            Row::Add => {
                let query = self.query.read(cx).value().trim().to_string();
                self.add_host(&query, window, cx);
            }
        }
    }

    /// "Add a host…": with `user@host[:port]` (or a name) typed, add it to
    /// `~/.ssh/config` and go there; with nothing typed, open the config to
    /// edit.
    fn add_host(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(home) = dove_home::home_dir() else { return };
        let config = home.join(".ssh").join("config");
        let Some(new) = NewHost::parse(query) else {
            cx.emit(Dismissed);
            if let Err(err) = ensure_config(&config) {
                notify_error(format!("Could not create {}: {err}", config.display()), window, cx);
                return;
            }
            if let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) {
                workspace.update(cx, |workspace, cx| workspace.open_file(config, window, cx));
            }
            return;
        };
        let known = dove_remote::ssh_config::SshConfig::load_default().aliases();
        if !known.iter().any(|alias| alias.eq_ignore_ascii_case(&new.alias))
            && let Err(err) = append_host(&config, &new)
        {
            notify_error(format!("Could not add {} to {}: {err}", new.alias, config.display()), window, cx);
            return;
        }
        super::refresh_hosts(&self.hosts, cx);
        go_to_host(&self.hosts, HostKey::Ssh(new.alias), window, cx);
    }
}

/// The project's host.
fn current_key(cx: &App) -> HostKey {
    current_root(cx).map(|root| HostKey::of_path(&root)).unwrap_or(HostKey::Local)
}

/// Make `root` the workspace's folder.
fn open_root(root: PathBuf, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else {
        return;
    };
    workspace.update(cx, |workspace, cx| workspace.switch_folder(root, window, cx));
}

/// Go to a host: its most recently active session, else the folder last
/// open there, else its home folder (connecting first, for SSH).
fn go_to_host(hosts: &Entity<Hosts>, key: HostKey, window: &mut Window, cx: &mut App) {
    let current = current_key(cx);
    let root = current_root(cx);
    if key == current {
        // The ticked host: nothing to switch; sessions are listed under it.
        close(cx);
        return;
    }
    let target = {
        let hosts = hosts.read(cx);
        hosts
            .sessions_on(&key)
            .into_iter()
            .map(|group| group.root)
            .find(|candidate| root.as_deref().is_none_or(|root| !same_root(root, candidate)))
            .or_else(|| hosts.last_roots.get(&key.id()).cloned())
    };
    match (&key, target) {
        // SSH: connect before switching, so the explorer's first listing
        // doesn't wait for the handshake.
        (HostKey::Ssh(alias), target) => {
            let home_of = alias.clone();
            let pick = move |home: &str| target.unwrap_or_else(|| host::ssh_path(&home_of, home));
            connect_then_open(hosts, alias.clone(), Box::new(pick), window, cx)
        }
        (_, Some(target)) => {
            close(cx);
            open_root(target, window, cx);
        }
        (HostKey::Local, None) => {
            close(cx);
            if let Some(home) = dove_home::home_dir() {
                open_root(home, window, cx);
            }
        }
        (HostKey::Wsl(distro), None) => open_in_wsl(hosts, distro.clone(), "~".into(), window, cx),
    }
}

/// `~` and `~/…` in `dir` with `home`.
fn expand_tilde(dir: &str, home: &str) -> String {
    match dir.strip_prefix('~') {
        Some("") => home.to_string(),
        Some(rest) if rest.starts_with('/') => format!("{}{rest}", home.trim_end_matches('/')),
        _ => dir.to_string(),
    }
}

/// Open folder `dir` (`~` for the home) of WSL distro `distro`, asking it
/// for the home folder first when needed.
fn open_in_wsl(hosts: &Entity<Hosts>, distro: String, dir: String, window: &mut Window, cx: &mut App) {
    hosts.update(cx, |hosts, cx| {
        hosts.connecting = Some(HostKey::Wsl(distro.clone()));
        cx.notify();
    });
    window
        .spawn(cx, async move |cx| {
            let home = cx.background_executor().spawn({
                let distro = distro.clone();
                let needs_home = dir.starts_with('~');
                async move { if needs_home { wsl_home(&distro) } else { None } }
            });
            let home = home.await.unwrap_or_else(|| "/".into());
            let _ = cx.update(|window, cx| {
                close(cx);
                open_root(wsl::unc_path(&distro, &expand_tilde(&dir, &home)), window, cx);
            });
        })
        .detach();
}

/// Close the switcher. It goes through the hosts model, not the switcher
/// entity, which is usually the one handling the click that got here.
fn close(cx: &mut App) {
    super::close_switcher(cx);
}

/// Connect to `alias` over SFTP, then open the folder `pick` makes of its
/// home. When files can't be reached the host is still usable in a
/// terminal, so one opens in the current project instead.
fn connect_then_open(
    hosts: &Entity<Hosts>,
    alias: String,
    pick: Box<dyn FnOnce(&str) -> PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    let key = HostKey::Ssh(alias.clone());
    hosts.update(cx, |hosts, cx| {
        hosts.connecting = Some(key.clone());
        cx.notify();
    });
    let weak = hosts.downgrade();
    window
        .spawn(cx, async move |cx| {
            let home = cx.background_executor().spawn({
                let alias = alias.clone();
                async move { sftp::pool().home(&alias, CONNECT_WAIT) }
            });
            let home = home.await;
            let _ = cx.update(|window, cx| {
                let Some(hosts) = weak.upgrade() else { return };
                if hosts.read(cx).connecting.as_ref() != Some(&key) {
                    // Closed or another host chosen meanwhile.
                    return;
                }
                close(cx);
                match home {
                    Ok(home) => open_root(pick(&home), window, cx),
                    Err(err) => {
                        notify_error(
                            format!("Files on {alias} can't be reached ({err}); opened a terminal there instead"),
                            window,
                            cx,
                        );
                        if let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) {
                            let cwd = PathBuf::from(format!("{}{alias}", host::SSH_PATH_SCHEME));
                            workspace.update(cx, |workspace, cx| workspace.new_terminal_in(cwd, window, cx));
                        }
                    }
                }
            });
        })
        .detach();
}

/// The Linux home of a WSL distro's default user.
fn wsl_home(distro: &str) -> Option<String> {
    let mut command = std::process::Command::new("wsl.exe");
    command.args(["-d", distro, "-e", "sh", "-c", "printf %s \"$HOME\""]);
    wsl::hide_console(&mut command);
    let output = command.output().ok().filter(|output| output.status.success())?;
    let home = String::from_utf8_lossy(&output.stdout).trim().to_string();
    home.starts_with('/').then_some(home)
}

/// An SSH host typed into the search field: `[user@]host[:port]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewHost {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: Option<u16>,
}

impl NewHost {
    pub(crate) fn parse(text: &str) -> Option<NewHost> {
        let text = text.trim().strip_prefix("ssh ").map(str::trim).unwrap_or(text.trim());
        if text.is_empty() || text.contains(char::is_whitespace) {
            return None;
        }
        let (user, rest) = match text.rsplit_once('@') {
            Some((user, rest)) if !user.is_empty() => (Some(user.to_string()), rest),
            Some(_) => return None,
            None => (None, text),
        };
        let (host_name, port) = match rest.rsplit_once(':') {
            Some((name, port)) if !name.contains(':') => (name, Some(port.parse::<u16>().ok()?)),
            _ => (rest, None),
        };
        let valid = |ch: char| ch.is_ascii_alphanumeric() || "-._".contains(ch);
        if host_name.is_empty() || !host_name.chars().all(valid) {
            return None;
        }
        // An address keeps its whole name; a DNS name is known by its
        // first label ("build-box.tailnet.ts.net" → "build-box").
        let numeric = host_name.chars().all(|ch| ch.is_ascii_digit() || ch == '.');
        let alias = if numeric { host_name } else { host_name.split('.').next().unwrap_or(host_name) };
        Some(NewHost { alias: alias.to_string(), host_name: host_name.to_string(), user, port })
    }

    /// The config block for this host.
    pub(crate) fn block(&self) -> String {
        let mut block = format!("\nHost {}\n    HostName {}\n", self.alias, self.host_name);
        if let Some(user) = &self.user {
            block.push_str(&format!("    User {user}\n"));
        }
        if let Some(port) = self.port {
            block.push_str(&format!("    Port {port}\n"));
        }
        block
    }
}

/// Create `~/.ssh/config` with a commented example when there is none.
fn ensure_config(config: &Path) -> std::io::Result<()> {
    if config.exists() {
        return Ok(());
    }
    if let Some(dir) = config.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        config,
        "# SSH hosts. dove lists every Host here in its host switcher (Ctrl+Shift+J).\n\
         #\n\
         # Host build-box\n\
         #     HostName build-box.example.ts.net\n\
         #     User me\n",
    )
}

fn append_host(config: &Path, host: &NewHost) -> std::io::Result<()> {
    ensure_config(config)?;
    let mut file = std::fs::OpenOptions::new().append(true).open(config)?;
    file.write_all(host.block().as_bytes())
}

/// A key chip.
fn kbd(label: &'static str, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .line_height(px(14.))
        .text_color(t.text_secondary)
        .child(label)
}

impl HostSwitcher {
    fn render_row(
        &self,
        ix: usize,
        row: &Row,
        current: &HostKey,
        root: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let lit = self.hovered == Some(ix) || (self.keyed && self.selected == ix);
        let lit = ease(ease_id("host-switcher-row", ix as u64), if lit { 1f32 } else { 0. }, HOVER_EASE, window, cx);
        let hosts = self.hosts.read(cx);
        let base = match row {
            Row::Host(key) if key == current => t.accent_tint,
            _ => t.hover_bg.opacity(0.),
        };
        let bg = if lit > 0. && !matches!(row, Row::Host(key) if key == current) {
            t.hover_bg.opacity(lit)
        } else {
            base
        };
        let tile = |icon: IconName, filled: bool| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(8.))
                .when(filled, |this| this.bg(t.accent))
                .when(!filled, |this| this.bg(t.raised_bg))
                .child(Icon::new(icon).size(px(15.)).text_color(if filled { t.on_primary } else { t.text_secondary }))
        };
        let element = match row {
            Row::Host(key) => {
                let is_current = key == current;
                h_flex()
                    .h(px(44.))
                    .px(px(10.))
                    .gap(px(10.))
                    .rounded(px(9.))
                    .child(tile(host_icon(key), is_current))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(hosts.label(key)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .truncate()
                                    .child(hosts.detail(key, !is_current)),
                            ),
                    )
                    .child(div().flex_1())
                    .when(is_current, |this| {
                        this.child(Icon::new(IconName::Check).size(px(15.)).text_color(t.accent))
                    })
            }
            Row::Session { root: session } => {
                let group = hosts
                    .sessions_on(&HostKey::of_path(session))
                    .into_iter()
                    .find(|group| same_root(&group.root, session));
                let is_current = root.is_some_and(|root| same_root(root, session));
                h_flex()
                    .h(px(32.))
                    .pl(px(48.))
                    .pr(px(10.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .child(
                        Icon::new(IconName::Layers)
                            .size(px(14.))
                            .text_color(if is_current { t.accent } else { t.text_muted }),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .child(group.as_ref().map(|group| group.name()).unwrap_or_default()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(group.map(|group| group.detail(now_ms())).unwrap_or_default()),
                    )
                    .child(div().flex_1())
                    .when(is_current, |this| {
                        this.child(div().text_size(px(11.5)).text_color(t.accent).child("current"))
                    })
            }
            Row::Folder { key, dir } => h_flex()
                .h(px(36.))
                .px(px(10.))
                .gap(px(10.))
                .rounded(px(9.))
                .child(tile(IconName::FolderOpen, false))
                .child(div().text_size(px(13.)).text_color(t.text).child(format!("Open {dir}")))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(format!("on {}", hosts.label(key))),
                ),
            Row::Add => h_flex()
                .h(px(36.))
                .px(px(10.))
                .gap(px(10.))
                .rounded(px(9.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(28.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.border_strong)
                        .child(Icon::new(IconName::Plus).size(px(14.)).text_color(t.text_secondary)),
                )
                .child(div().text_size(px(13.)).text_color(t.text).child("Add a host…"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(match NewHost::parse(&self.query.read(cx).value()) {
                            Some(new) => format!("add {} to ~/.ssh/config", new.alias),
                            None => "ssh host, user@host or a tailnet name".into(),
                        }),
                ),
        };
        let row = row.clone();
        element
            .id(("host-switcher-row", ix))
            .w_full()
            .flex_none()
            .bg(bg)
            .cursor_pointer()
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                if *over {
                    this.hovered = Some(ix);
                } else if this.hovered == Some(ix) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected = ix;
                this.activate(row.clone(), window, cx);
            }))
            .into_any_element()
    }
}

impl Render for HostSwitcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let current = current_key(cx);
        let root = current_root(cx);
        let rows = self.rows(&current, cx);
        self.selected = self.selected.min(rows.len().saturating_sub(1));

        let search = h_flex()
            .w_full()
            .h(px(34.))
            .px(px(10.))
            .gap(px(8.))
            .flex_none()
            .rounded(px(9.))
            .bg(t.raised_bg)
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.query)
                        .appearance(false)
                        .px_0()
                        .py_0()
                        .text_size(px(12.5)),
                ),
            )
            .child(kbd(crate::actions::secondary_name!(), &t))
            .child(kbd("Shift", &t))
            .child(kbd("J", &t));

        let host_label = self.hosts.read(cx).label(&HostKey::Local);
        let (running, footer): (bool, SharedString) = match daemon::status() {
            daemon::Status::Running { .. } => {
                (true, format!("dove daemon on {host_label} keeps blocks running with the window closed.").into())
            }
            daemon::Status::Starting => (false, "Starting the dove daemon…".into()),
            daemon::Status::Unavailable(err) => {
                (false, format!("The dove daemon isn't running ({err}); blocks end with the window.").into())
            }
        };
        let footer = h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .pt(px(8.))
            .px(px(10.))
            .pb(px(4.))
            .child(
                div()
                    .flex_none()
                    .size(px(7.))
                    .rounded_full()
                    .bg(if running { t.status_done } else { t.text_muted }),
            )
            .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(t.text_secondary).child(footer));

        let row_elements: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(ix, row)| self.render_row(ix, row, &current, root.as_deref(), window, cx))
            .collect();

        let viewport = window.viewport_size();
        let card = v_flex()
            .id("host-switcher")
            .w(WIDTH)
            .p(px(8.))
            .gap(px(2.))
            .rounded(px(14.))
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .occlude()
            .capture_action(cx.listener(Self::move_up))
            .capture_action(cx.listener(Self::move_down))
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                // The press that opened it lands outside too.
                if this.opened.elapsed() > Duration::from_millis(150) {
                    cx.emit(Dismissed);
                }
            }))
            .child(search)
            .child(div().h(px(4.)).flex_none())
            .children(row_elements)
            .child(div().w_full().h(px(1.)).flex_none().bg(t.border))
            .child(footer)
            // Drop from the strip with the path popover's spring.
            .with_spring(
                "host-switcher-in",
                SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                |card, p| card.opacity(p.clamp(0., 1.)).top(px((1. - p) * -8.)),
            );

        deferred(
            anchored()
                .anchor(Anchor::TopRight)
                .position(point(viewport.width - RIGHT_INSET, t.top_strip_height + TOP_GAP))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn parses_typed_hosts() {
        assert_eq!(
            NewHost::parse("can@build-box.tail1234.ts.net:2222"),
            Some(NewHost {
                alias: "build-box".into(),
                host_name: "build-box.tail1234.ts.net".into(),
                user: Some("can".into()),
                port: Some(2222),
            })
        );
        assert_eq!(NewHost::parse("ssh 10.0.0.7").map(|host| host.alias), Some("10.0.0.7".into()));
        assert_eq!(NewHost::parse("scratch").map(|host| host.host_name), Some("scratch".into()));
        assert_eq!(NewHost::parse(""), None);
        assert_eq!(NewHost::parse("two words"), None);
        assert_eq!(NewHost::parse("@host"), None);
        assert_eq!(NewHost::parse("host:notaport"), None);
    }

    #[test]
    fn typed_folders_expand_the_home() {
        assert_eq!(expand_tilde("~", "/home/can"), "/home/can");
        assert_eq!(expand_tilde("~/kestrel", "/home/can/"), "/home/can/kestrel");
        assert_eq!(expand_tilde("/srv/app", "/home/can"), "/srv/app");
        assert_eq!(expand_tilde("~other", "/home/can"), "~other");
    }

    #[test]
    fn config_blocks() {
        let host = NewHost { alias: "b".into(), host_name: "b.lan".into(), user: Some("me".into()), port: Some(22) };
        assert_eq!(host.block(), "\nHost b\n    HostName b.lan\n    User me\n    Port 22\n");
        let parsed = dove_remote::ssh_config::SshConfig::parse(&host.block(), Path::new("/h")).resolve("b");
        assert_eq!(parsed.host_name, "b.lan");
        assert_eq!(parsed.user.as_deref(), Some("me"));
    }
}
