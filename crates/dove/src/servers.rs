//! The servers agents started and left running (`service start`: a dev
//! server a task checks its page with). They run on after the task is
//! done, for the user to open, until its chat closes or dove quits; so
//! they show where the user looks: a finished task's card ("1 server still
//! running · localhost:8731 · Stop") and the status bar's "2 servers
//! running", whose popover lists them by project and agent, each with Stop.
//!
//! A dove that closes unexpectedly can't stop them: they are written down
//! as they start ([`record`]), and the next dove lists the ones still
//! running as "Left from before dove closed", to stop (one or all). It
//! stops none by itself.

mod record;

use std::{path::Path, time::Duration};

use dove_os::process::Identity;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::record::{Member, Server};
use crate::{
    kit::Btn,
    pages::run::background::{self, Background, Origin, Process, ServersChanged, TaskKey},
    theme::tokens,
};

/// The status bar popover's width.
pub const WIDTH: f32 = 400.;

/// How often the record is brought up to date while agents' servers run:
/// a shell starts its server a moment after the service starts.
const REFRESH: Duration = Duration::from_secs(15);

/// "1 server still running" and "· localhost:8731", for a task whose
/// agents left `count` servers running at `addresses` (those known): the
/// card cuts the first short, never the addresses.
pub fn still_running(count: usize, addresses: &[SharedString]) -> (String, Option<String>) {
    let servers = if count == 1 { "1 server".to_owned() } else { format!("{count} servers") };
    (format!("{servers} still running"), (!addresses.is_empty()).then(|| format!("· {}", addresses.join(", "))))
}

/// "2 servers running", for the status bar.
pub fn running(count: usize) -> String {
    if count == 1 { "1 server running".to_owned() } else { format!("{count} servers running") }
}

/// The name of the project work in `cwd` is on: an open project's (a task
/// worktree is its project's), else the folder's.
pub fn project_label(cwd: &Path, cx: &App) -> SharedString {
    let projects = crate::chrome::agents_manager::open_projects(cx);
    crate::chrome::agents_manager::project_of(cwd, &projects)
        .unwrap_or_else(|| crate::spending::project_name(&cwd.to_string_lossy()).into())
}

/// The agent a service names (a Flock worker's name; `None`: the task's
/// own) as a row says it.
fn agent_label(agent: Option<&str>) -> String {
    agent.unwrap_or("Lead").to_owned()
}

/// The names of the projects open in `window`.
fn window_projects(window: &Window, cx: &App) -> Vec<SharedString> {
    crate::projects::window_roots(window, cx).into_iter().map(|root| crate::pages::settings::rows::project_name(&root)).collect()
}

/// Whether a server belonging to `project` should be shown in a window whose
/// open projects are `open`.
fn belongs_to_window(project: &str, open: &[SharedString]) -> bool {
    open.iter().any(|name| name.as_ref() == project)
}

/// The status bar's item, while agents' servers run in any project open in
/// `window`, or ones left from before dove closed for those projects.
pub fn status_text(window: &Window, cx: &App) -> Option<SharedString> {
    let open = window_projects(window, cx);
    let count = background::existing(cx)
        .map_or(0, |background| background.read(cx).agents_running().filter(|process| belongs_to_window(&process.project, &open)).count())
        + existing_ledger(cx)
            .map_or(0, |ledger| ledger.read(cx).left().iter().filter(|server| belongs_to_window(&server.project, &open)).count());
    (count > 0).then(|| running(count).into())
}

/// What a row names a server by: the name its agent gave it, else its
/// command.
fn name_of(process: &Process) -> SharedString {
    match &process.origin {
        Origin::Agent(feed) => feed.name().to_owned().into(),
        Origin::Own { .. } => process.command.clone(),
    }
}

/// A task's line on its card (a done one's too), while servers its
/// agents started still run, before a resume or after: how many, where,
/// and Stop (them all).
pub fn card_line(session: &Entity<crate::agents::AgentSession>, cx: &App) -> Option<AnyElement> {
    let background = background::existing(cx)?;
    let task = TaskKey::of(session, cx);
    let processes: Vec<(u64, Option<SharedString>)> =
        background.read(cx).of_task(&task).map(|process| (process.key, process.address())).collect();
    if processes.is_empty() {
        return None;
    }
    let addresses: Vec<SharedString> = processes.iter().filter_map(|(_, address)| address.clone()).collect();
    let keys: Vec<u64> = processes.iter().map(|(key, _)| *key).collect();
    let t = tokens(cx);
    let (label, at) = still_running(keys.len(), &addresses);
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(crate::kit::dot(t.green))
            // A narrow card cuts "1 server still running", not the address
            // to open, nor Stop.
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(div().min_w_0().truncate().child(label))
                    .children(at.map(|at| div().flex_none().whitespace_nowrap().child(at))),
            )
            .child(
                div().flex_none().child(
                    Btn::new(SharedString::from(format!("task-servers-stop-{}", task.entity.as_u64())), "Stop")
                        .small()
                        // Not a press on the card it is on (a done card opens its task).
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            stop(&background, &keys, cx);
                        }),
                ),
            )
            .into_any_element(),
    )
}

fn stop(background: &Entity<Background>, keys: &[u64], cx: &mut App) {
    background.update(cx, |background, cx| {
        for key in keys {
            background.stop(*key, cx);
        }
    });
}

fn identity(pid: u32) -> Option<Identity> {
    dove_os::process::identity(pid)
}

/// The record of this dove's agents' servers, and those a dove that
/// closed unexpectedly left running.
pub struct Ledger {
    background: Entity<Background>,
    /// This dove, as the record names it; `None` until read (or when it
    /// can't be).
    me: Option<Member>,
    /// Left from before dove closed; `None` until the record was read.
    /// Nothing is written before then: what a crashed dove left would be
    /// written over.
    left: Option<Vec<Server>>,
    writing: Task<()>,
    _changes: Subscription,
    _life: Task<()>,
}

struct LedgerGlobal(Entity<Ledger>);

impl Global for LedgerGlobal {}

/// The ledger (made on first use, by the first workspace: it reads what
/// was left from before then).
pub fn ledger(cx: &mut App) -> Entity<Ledger> {
    if let Some(global) = cx.try_global::<LedgerGlobal>() {
        return global.0.clone();
    }
    let background = background::background(cx);
    let ledger = cx.new(|cx| {
        let changes = cx.subscribe(&background, |this: &mut Ledger, _, _: &ServersChanged, cx| this.write(cx));
        let life = cx.spawn(async move |this, cx| {
            let (me, left) = cx
                .background_executor()
                .spawn(async {
                    let me = Member::of(std::process::id(), &identity);
                    let left = me.as_ref().map(|me| record::survivors(record::load(&record::path()), me, &identity)).unwrap_or_default();
                    (me, left)
                })
                .await;
            let read = this.update(cx, |this, cx| {
                this.me = me;
                this.left = Some(left);
                this.changed(cx);
            });
            if read.is_err() {
                return;
            }
            loop {
                cx.background_executor().timer(REFRESH).await;
                let running = this.update(cx, |this, cx| {
                    if this.background.read(cx).agents_running().next().is_some() {
                        this.write(cx);
                    }
                });
                if running.is_err() {
                    return;
                }
            }
        });
        Ledger { background: background.clone(), me: None, left: None, writing: Task::ready(()), _changes: changes, _life: life }
    });
    cx.set_global(LedgerGlobal(ledger.clone()));
    ledger
}

/// The ledger, once [`ledger`] made it.
pub fn existing_ledger(cx: &App) -> Option<Entity<Ledger>> {
    cx.try_global::<LedgerGlobal>().map(|global| global.0.clone())
}

impl Ledger {
    /// The servers left from before dove closed that still run.
    pub fn left(&self) -> &[Server] {
        self.left.as_deref().unwrap_or_default()
    }

    /// Stop `server` of [`Self::left`], or (`None`) all of them.
    pub fn stop_left(&mut self, server: Option<&Server>, cx: &mut Context<Self>) {
        let Some(left) = self.left.as_mut() else { return };
        let stopped: Vec<Server> = match server {
            Some(server) => match left.iter().position(|listed| listed == server) {
                Some(ix) => vec![left.remove(ix)],
                None => return,
            },
            None => std::mem::take(left),
        };
        cx.background_executor()
            .spawn(async move {
                for server in &stopped {
                    record::stop(server, &identity);
                }
            })
            .detach();
        self.changed(cx);
    }

    /// Stop every server of [`Self::left`] that belongs to one of `projects`.
    pub fn stop_left_for(&mut self, projects: &[SharedString], cx: &mut Context<Self>) {
        let Some(left) = self.left.as_mut() else { return };
        let mut stopped = Vec::new();
        let mut kept = Vec::new();
        for server in std::mem::take(left) {
            if belongs_to_window(&server.project, projects) {
                stopped.push(server);
            } else {
                kept.push(server);
            }
        }
        *left = kept;
        if stopped.is_empty() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                for server in &stopped {
                    record::stop(server, &identity);
                }
            })
            .detach();
        self.changed(cx);
    }

    /// The servers listed changed: tell the bars, and through them the
    /// ledger itself, which writes them down ([`ServersChanged`]).
    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.background.update(cx, |_, cx| cx.emit(ServersChanged));
    }

    /// Write down this dove's agents' servers as they run now (each
    /// process of each, as it is), and those left from before, after the
    /// write before it: the last one asked for is the one that stays.
    fn write(&mut self, cx: &mut Context<Self>) {
        let (Some(me), Some(left)) = (self.me.clone(), self.left.clone()) else { return };
        let running: Vec<(Server, dove_agent::tools::service::ServiceFeed)> = self
            .background
            .read(cx)
            .agents_running()
            .filter_map(|process| match &process.origin {
                Origin::Agent(feed) => Some((
                    Server {
                        dove: me.clone(),
                        name: feed.name().to_owned(),
                        command: process.command.to_string(),
                        project: process.project.to_string(),
                        agent: agent_label(feed.agent()),
                        port: process.port,
                        members: Vec::new(),
                    },
                    feed.clone(),
                )),
                Origin::Own { .. } => None,
            })
            .collect();
        let previous = std::mem::replace(&mut self.writing, Task::ready(()));
        self.writing = cx.background_executor().spawn(async move {
            previous.await;
            let ours: Vec<Server> = running
                .into_iter()
                .map(|(server, feed)| Server {
                    members: feed.pids().into_iter().filter_map(|pid| Member::of(pid, &identity)).collect(),
                    ..server
                })
                .chain(left)
                .collect();
            if let Err(error) = record::save(&record::path(), &me, &ours, &identity) {
                log::warn!("could not write down the agents' servers: {error}");
            }
        });
    }
}

/// A row of the popover: a dot, what it is and where (and, under it, who
/// started it and its command), and Stop.
fn row(id: ElementId, title: String, detail: String, on_stop: impl Fn(&mut App) + 'static, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id.clone())
        .flex()
        .items_center()
        .gap(px(8.))
        .py(px(4.))
        .child(crate::kit::dot(t.green))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_size(px(12.5)).text_color(t.text).child(title))
                .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail)),
        )
        .child(Btn::new(id, "Stop").small().on_click(move |_, _, cx| on_stop(cx)))
}

/// A project's (or the section's) heading.
fn heading(text: String, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .items_center()
        .pt(px(6.))
        .pb(px(2.))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text_secondary)
        .child(text)
}

/// "viz · localhost:8731".
fn title(name: &str, port: Option<u16>) -> String {
    match port {
        Some(port) => format!("{name} · localhost:{port}"),
        None => name.to_owned(),
    }
}

/// The status bar's popover: each server agents left running in projects open
/// in `window`, by project, with where it serves, who started it and Stop;
/// then the ones left from before dove closed for those projects, with Stop
/// and Stop all.
pub fn render_list(window: &Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let open = window_projects(window, cx);
    let background = background::background(cx);
    let ledger = ledger(cx);
    let mut rows: Vec<(SharedString, String, String, u64)> = background
        .read(cx)
        .agents_running()
        .filter(|process| belongs_to_window(&process.project, &open))
        .map(|process| {
            let agent = match &process.origin {
                Origin::Agent(feed) => agent_label(feed.agent()),
                Origin::Own { .. } => String::new(),
            };
            (process.project.clone(), title(&name_of(process), process.port), format!("{agent} · {}", process.command), process.key)
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let left: Vec<Server> = ledger.read(cx).left().iter().filter(|server| belongs_to_window(&server.project, &open)).cloned().collect();
    let count = rows.len() + left.len();
    let mut list = div().flex().flex_col().py(px(6.)).px(px(14.));
    let mut last_project: Option<SharedString> = None;
    for (project, title, detail, key) in rows {
        if last_project.as_ref() != Some(&project) {
            list = list.child(heading(project.to_string(), cx));
            last_project = Some(project);
        }
        let stopper = background.clone();
        list = list.child(row(("server-stop", key).into(), title, detail, move |cx| stop(&stopper, &[key], cx), cx));
    }
    if !left.is_empty() {
        let all = ledger.clone();
        let projects = open.clone();
        list = list.child(
            heading("Left from before dove closed".to_owned(), cx).child(div().flex_1()).child(
                Btn::new("servers-left-stop-all", "Stop all")
                    .small()
                    .on_click(move |_, _, cx| all.update(cx, |ledger, cx| ledger.stop_left_for(&projects, cx))),
            ),
        );
        for server in left {
            let ledger = ledger.clone();
            let what = format!("{} · {}", server.project, title(&server.name, server.port));
            let who = format!("{} · {}", server.agent, server.command);
            let id: ElementId = ("server-left-stop", server.members.first().map_or(0, |member| member.pid as usize)).into();
            list = list.child(row(id, what, who, move |cx| ledger.update(cx, |ledger, cx| ledger.stop_left(Some(&server), cx)), cx));
        }
    }
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(12.))
        .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
        .overflow_hidden()
        .child(
            div()
                .py(px(12.))
                .px(px(14.))
                .border_b_1()
                .border_color(t.border_subtle)
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(running(count)),
        )
        // The last one stopped while the popover was open.
        .child(list.when(count == 0, |list| list.child(div().py(px(4.)).text_size(px(12.5)).text_color(t.text_muted).child("None left"))))
        .child(
            div()
                .py(px(10.))
                .px(px(14.))
                .border_t_1()
                .border_color(t.border_subtle)
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(FOOTER),
        )
        .into_any_element()
}

/// What the popover says of when they stop: true of a quit and of a crash.
const FOOTER: &str = "Agents started these for you to open. They stop when their chat closes or you quit dove; \
                      if dove closes unexpectedly, the ones still running are listed here next time.";

#[cfg(test)]
mod tests {
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_lines_say_how_many_and_where() {
        let at = |text: &str| Some(text.to_owned());
        assert_eq!(still_running(1, &["localhost:8731".into()]), ("1 server still running".into(), at("· localhost:8731")));
        assert_eq!(
            still_running(2, &["localhost:8731".into(), "localhost:5173".into()]),
            ("2 servers still running".into(), at("· localhost:8731, localhost:5173"))
        );
        assert_eq!(still_running(1, &[]), ("1 server still running".into(), None));
        assert_eq!(running(1), "1 server running");
        assert_eq!(running(3), "3 servers running");
        assert_eq!(title("viz", Some(8731)), "viz · localhost:8731");
        assert_eq!(agent_label(None), "Lead");
        assert_eq!(agent_label(Some("worker-2")), "worker-2");
    }

    #[test]
    fn servers_are_scoped_to_projects_open_in_this_window() {
        let open: Vec<SharedString> = vec!["bodycam-cpp".into()];
        assert!(belongs_to_window("bodycam-cpp", &open));
        assert!(!belongs_to_window("minecraft-clone", &open));
        assert!(!belongs_to_window("minecraft-clone", &[]));
    }
}
