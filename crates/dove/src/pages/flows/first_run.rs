//! "First run of Ghidra to Rust" (the sheet's "First run of someone else's
//! flow"): a flow someone else made (it was added from a link, a file or
//! pasted, so it has an `origin`) asks once before it first runs, whether a
//! task starts on it or one of its triggers fires, and says what it will do:
//! the commands it runs, that it edits files, about what a run costs. Run it
//! remembers the answer (`<agent dir>/flows/trusted.json`, by flow id);
//! Cancel, ×, Esc or Look at the graph leave it unanswered: the task isn't
//! started, the firing is skipped.

use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use dove_flow::{
    Flow, FlowId,
    model::{Builtin, NodeKind},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::{
    Look, button,
    data::{self, FlowRef},
    dialog,
};
use crate::theme::tokens;

/// The flows the user said may run (their ids).
fn trusted_file(agent_dir: &Path) -> PathBuf {
    agent_dir.join("flows").join("trusted.json")
}

fn read_trusted(agent_dir: &Path) -> BTreeSet<String> {
    std::fs::read(trusted_file(agent_dir)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Whether the user let flow `id` run.
pub fn trusted(agent_dir: &Path, id: &FlowId) -> bool {
    read_trusted(agent_dir).contains(id.as_str())
}

/// Remember that flow `id` may run.
pub fn trust(agent_dir: &Path, id: &FlowId) -> std::io::Result<()> {
    let mut ids = read_trusted(agent_dir);
    if ids.insert(id.as_str().to_owned()) {
        let path = trusted_file(agent_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        dove_flow::store::write_atomic(&path, serde_json::to_string_pretty(&ids).unwrap_or_default().as_bytes())?;
    }
    Ok(())
}

/// Whether `flow` asks before it runs: someone else made it and the user
/// hasn't said yes yet.
pub fn asks(flow: &Flow) -> bool {
    flow.origin.is_some() && dove_agents::native::agent_dir().is_some_and(|dir| !trusted(&dir, &flow.id))
}

/// The flow a task in `cwd` will run (`choice`, else the project's), when
/// it [`asks`] first.
pub fn of_task(choice: Option<&dove_agents::FlowChoice>, cwd: &Path, cx: &App) -> Option<(Arc<Flow>, FlowRef)> {
    use dove_agents::FlowChoice;
    let library = crate::flow_triggers::FlowLibrary::global(cx)?;
    let library = library.read(cx);
    let saved = |id: &str| Some((library.flow(id)?.flow.clone()?, FlowRef::User(FlowId::new(id))));
    let file = |path: PathBuf| Some((Arc::new(dove_flow::project::read(&path).ok()?), FlowRef::Project(path)));
    let found = match choice {
        Some(FlowChoice::Saved(id)) => saved(id),
        Some(FlowChoice::File(path)) => file(path.clone()),
        Some(FlowChoice::Off | FlowChoice::Builtin | FlowChoice::TestRun { .. }) => None,
        None => {
            let id = library.resolved(cwd)?;
            match dove_flow::project::referenced(id) {
                Some(_) => file(dove_flow::project::mapped_file(cwd, id)?),
                None => saved(id.as_str()),
            }
        }
    };
    found.filter(|(flow, _)| asks(flow))
}

/// "sam-re on GitHub", "example.com", "ghidra-to-rust.json"; `None` for
/// pasted text.
pub fn came_from(origin: &str) -> Option<String> {
    let origin = origin.trim();
    if origin.is_empty() || origin == "pasted" {
        return None;
    }
    if let Some(rest) = origin.strip_prefix("https://").or_else(|| origin.strip_prefix("http://")) {
        let mut parts = rest.split('/');
        let host = parts.next().unwrap_or_default().trim_start_matches("www.");
        return Some(match (host, parts.next().filter(|owner| !owner.is_empty())) {
            ("github.com" | "raw.githubusercontent.com" | "gist.github.com", Some(owner)) => format!("{owner} on GitHub"),
            _ => host.to_owned(),
        });
    }
    Path::new(origin).file_name().map(|name| name.to_string_lossy().into_owned())
}

/// "This flow came from sam-re on GitHub. Before it runs for the first
/// time, here's what it will do:"
pub fn intro(origin: &str) -> String {
    let from = match came_from(origin) {
        Some(from) => format!("This flow came from {from}."),
        None => "This flow was pasted in.".to_owned(),
    };
    format!("{from} Before it runs for the first time, here's what it will do:")
}

/// What the flow will do, a line each: the commands it runs, the tool
/// servers it uses, whether it edits files.
pub fn does(flow: &Flow) -> Vec<(IconName, String)> {
    let mut out = Vec::new();
    let commands = super::add::commands(flow);
    if !commands.is_empty() {
        out.push((IconName::Terminal, format!("Run commands: {}", commands.join(", "))));
    }
    let servers: Vec<String> = super::add::servers(flow).into_keys().map(|server| dove_agent::mcp::server_title(&server)).collect();
    if !servers.is_empty() {
        out.push((IconName::Plug, format!("Use tools from {}", servers.join(", "))));
    }
    let edits = data::agents(flow).any(|agent| agent.tools.builtin.contains(&Builtin::EditFiles))
        || std::iter::once(&flow.graph)
            .chain(flow.swarms.values().map(|swarm| &swarm.graph))
            .flat_map(|graph| &graph.nodes)
            .any(|node| matches!(node.kind, NodeKind::Commit { .. } | NodeKind::OpenPullRequest { .. }));
    if edits {
        out.push((IconName::Pencil, "Edit files in dove (you keep or undo them)".to_owned()));
    }
    out
}

/// A run waiting on the answer, and what to do if there's none.
struct Waiting {
    run: Box<dyn FnOnce(&mut App)>,
    cancel: Option<Box<dyn FnOnce(&mut App)>>,
}

type Pending = Rc<RefCell<Vec<Waiting>>>;

/// The question on screen: its flow and the runs waiting on it.
struct Asking {
    id: FlowId,
    pending: Pending,
}

#[derive(Default)]
struct Open(Option<Asking>);

impl Global for Open {}

/// Ask before `flow` (at `at`) first runs: `run` once the user says Run it;
/// `cancel` if they don't. Asked again for the same flow while it's on
/// screen, the run joins the waiting ones.
pub fn ask(flow: Arc<Flow>, at: FlowRef, run: Box<dyn FnOnce(&mut App)>, cancel: Option<Box<dyn FnOnce(&mut App)>>, cx: &mut App) {
    // Deferred: a task is started from inside its window's update, and the
    // dialog needs that window.
    cx.defer(move |cx| ask_now(flow, at, Waiting { run, cancel }, cx));
}

fn ask_now(flow: Arc<Flow>, at: FlowRef, waiting: Waiting, cx: &mut App) {
    if let Some(asking) = cx.default_global::<Open>().0.as_ref().filter(|asking| asking.id == flow.id) {
        asking.pending.borrow_mut().push(waiting);
        return;
    }
    let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
        if let Some(cancel) = waiting.cancel {
            cancel(cx);
        }
        return;
    };
    let pending: Pending = Rc::new(RefCell::new(vec![waiting]));
    let cost = data::money(crate::flow_editor::models::run_cost(&flow));
    let shown = handle.update(cx, |_, window, cx| {
        cx.set_global(Open(Some(Asking { id: flow.id.clone(), pending: pending.clone() })));
        let view = cx.new(|_| FirstRun { flow, at, cost, pending: pending.clone() });
        let on_close = pending.clone();
        dialog::show_closing(
            view.into(),
            480.,
            150.,
            Some(Box::new(move |cx: &mut App| {
                cx.set_global(Open::default());
                let left: Vec<Waiting> = on_close.borrow_mut().drain(..).collect();
                for waiting in left {
                    if let Some(cancel) = waiting.cancel {
                        cancel(cx);
                    }
                }
            })),
            window,
            cx,
        );
    });
    if shown.is_err() {
        // No window to ask in: nothing runs unasked.
        cx.set_global(Open::default());
        let left: Vec<Waiting> = pending.borrow_mut().drain(..).collect();
        for waiting in left {
            if let Some(cancel) = waiting.cancel {
                cancel(cx);
            }
        }
    }
}

struct FirstRun {
    flow: Arc<Flow>,
    at: FlowRef,
    cost: String,
    pending: Pending,
}

impl FirstRun {
    fn run(&mut self, cx: &mut App) {
        if let Some(dir) = dove_agents::native::agent_dir()
            && let Err(error) = trust(&dir, &self.flow.id)
        {
            log::warn!("flow {} not remembered as trusted: {error}", self.flow.id);
        }
        let ready: Vec<Waiting> = self.pending.borrow_mut().drain(..).collect();
        dialog::close(cx);
        for waiting in ready {
            (waiting.run)(cx);
        }
    }
}

impl Render for FirstRun {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let line = |icon: IconName, size: f32, words: String| {
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
                .child(div().text_size(px(12.5)).text_color(t.text).child(words))
        };
        let mut does: Vec<AnyElement> =
            does(&self.flow).into_iter().map(|(icon, words)| line(icon, 13., words).into_any_element()).collect();
        does.push(line(IconName::Wallet, 15., format!("About {} a run with your models", self.cost)).into_any_element());
        div()
            .flex()
            .flex_col()
            .child(dialog::head_with(IconName::ShieldCheck, 15., Some(t.yellow), format!("First run of {}", self.flow.name), 15., cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .pt(px(18.))
                    .px(px(20.))
                    .pb(px(20.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text_secondary)
                            .child(intro(self.flow.origin.as_deref().unwrap_or_default())),
                    )
                    .child(div().flex().flex_col().gap(px(5.)).children(does))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(Icon::new(IconName::Lock).size(px(15.)).text_color(t.text_muted))
                            .child(
                                div().text_size(px(12.)).text_color(t.text_muted).child("Commands still ask you first, as your rules say."),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(12.))
                    .pb(px(12.))
                    .pl(px(20.))
                    .pr(px(16.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(button("first-run-graph", "Look at the graph", Look::Outline, &t).on_click(cx.listener(
                        |this, _, window, cx| {
                            let at = this.at.clone();
                            dialog::close(cx);
                            super::FlowsPage::edit(&at, window, cx);
                        },
                    )))
                    .child(div().flex_1())
                    .child(button("first-run-cancel", "Cancel", Look::Outline, &t).on_click(|_, _, cx| dialog::close(cx)))
                    .child(button("first-run-run", "Run it", Look::Light, &t).on_click(cx.listener(|this, _, _, cx| this.run(cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn where_a_flow_came_from_reads_as_the_design() {
        assert_eq!(came_from("https://github.com/sam-re/ghidra-flows/blob/main/ghidra-to-rust.json").as_deref(), Some("sam-re on GitHub"));
        assert_eq!(came_from("https://raw.githubusercontent.com/lena-k/notes/main/flow.json").as_deref(), Some("lena-k on GitHub"));
        assert_eq!(came_from("https://www.example.com/flows/a.json").as_deref(), Some("example.com"));
        assert_eq!(
            came_from(r"C:\Users\me\Downloads\ghidra-to-rust.json").as_deref().map(|name| name.ends_with("ghidra-to-rust.json")),
            Some(true)
        );
        assert_eq!(came_from("pasted"), None);
        assert_eq!(intro("pasted"), "This flow was pasted in. Before it runs for the first time, here's what it will do:");
        assert_eq!(
            intro("https://github.com/sam-re/x"),
            "This flow came from sam-re on GitHub. Before it runs for the first time, here's what it will do:"
        );
    }

    #[test]
    fn a_trusted_flow_stops_asking() {
        let dir = std::env::temp_dir().join(format!("dove-first-run-{}", std::process::id()));
        let id = FlowId::new("ghidra-to-rust");
        assert!(!trusted(&dir, &id));
        trust(&dir, &id).unwrap();
        trust(&dir, &id).unwrap();
        assert!(trusted(&dir, &id));
        assert!(!trusted(&dir, &FlowId::new("other")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_it_will_do_names_its_commands_and_edits() {
        let flow = dove_flow::gallery::gallery("triage-new-issues").unwrap();
        let lines: Vec<String> = does(&flow).into_iter().map(|(_, words)| words).collect();
        assert_eq!(lines.first().map(String::as_str), Some("Run commands: gh issue"));
    }
}
