//! Settings › Tools and MCP servers (frame "Dove IDE · Settings · Tools and
//! MCP servers", 114753's "Add a tool server"): the configured servers with
//! what each offers, on or off for every project, Sign in when a remote one
//! needs it, Allow for a project's own command, and Manage (its tools, its
//! own "only read" / "change things" answers, sign out, its config file);
//! Browse servers; Add a server, tested before it is added.
//!
//! Servers are read off the UI thread into [`Servers`]: their configs
//! (`mcp.json` files), sign-in state, and the tools each lists (that may
//! connect them, so it comes second).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dove_agent::{McpHub, McpServerConfig, McpStatus, McpTransport, Policy, mcp::config::NewServer};
use dove_agents::native;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    sheet::login::{self, Bridge, LoginEvent, LoginView, PanelButtons, Step},
    ui,
};
use crate::{
    pages::settings::kit,
    settings::store::RowCx,
    theme::{Tokens, tokens, with_alpha},
};

/// How long Test waits for a new server to connect and list its tools.
const TEST_WAIT: Duration = Duration::from_secs(15);

/// One configured server.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub name: String,
    /// A remote server's URL.
    pub url: Option<String>,
    /// A local server's command line.
    pub command: Option<String>,
    pub enabled: bool,
    pub signed_in: bool,
    pub status: Option<McpStatus>,
    /// A project's command the user hasn't allowed yet.
    pub needs_approval: Option<String>,
}

/// The servers as last read.
#[derive(Default)]
pub struct Servers {
    pub list: Vec<Server>,
    /// Each server's tools, once listed; why not, when it has none.
    pub tools: Vec<(String, Vec<String>, Option<String>)>,
    /// What each server may do without asking (its own answers).
    pub rules: Vec<(String, Option<Policy>, Option<Policy>)>,
    /// Why the last change to the servers wasn't made (`mcp.json` couldn't
    /// be read or written, …), shown above the rows until one works.
    pub error: Option<SharedString>,
    /// The server whose last sign-in failed, and why.
    pub sign_in_failed: Option<(String, SharedString)>,
    read: bool,
    _loading: Option<Task<()>>,
    _tools: Option<Task<()>>,
}

impl Global for Servers {}

fn project_root(cx: &App) -> Option<PathBuf> {
    super::sheet::project_root(cx)
}

/// The folder whose servers show: the open project's, else dove's own.
fn cwd(cx: &App) -> Option<PathBuf> {
    project_root(cx).or_else(native::agent_dir)
}

fn command_of(transport: &McpTransport) -> Option<String> {
    match transport {
        McpTransport::Stdio { command, args, .. } => {
            Some(std::iter::once(command.as_str()).chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join(" "))
        }
        _ => None,
    }
}

fn load(cwd: &Path, dir: &Path) -> (Vec<Server>, Vec<(String, Option<Policy>, Option<Policy>)>) {
    let configs = dove_agent::load_mcp_configs(cwd, dir);
    let auths = native::mcp_servers(cwd).unwrap_or_default();
    let list = configs
        .iter()
        .map(|config: &McpServerConfig| {
            let auth = auths.iter().find(|auth| auth.name == config.name);
            Server {
                name: config.name.clone(),
                url: config.url().map(str::to_owned),
                command: command_of(&config.transport),
                enabled: config.enabled,
                signed_in: auth.is_some_and(|auth| auth.signed_in),
                status: auth.and_then(|auth| auth.status.clone()),
                needs_approval: auth.and_then(|auth| auth.needs_approval.clone()),
            }
        })
        .collect();
    let rules =
        dove_agent::permissions::load_rules(dir).mcp_servers.into_iter().map(|(name, rules)| (name, rules.read, rules.change)).collect();
    (list, rules)
}

/// The servers, read first when they weren't yet.
pub fn servers(cx: &mut App) -> Vec<Server> {
    if !cx.try_global::<Servers>().is_some_and(|servers| servers.read) {
        cx.default_global::<Servers>().read = true;
        reload(cx);
    }
    cx.global::<Servers>().list.clone()
}

/// The names of the servers as last read; `None` while they are being read.
pub fn names(cx: &App) -> Option<Vec<String>> {
    let servers = cx.try_global::<Servers>().filter(|servers| servers.read && servers._loading.is_none())?;
    Some(servers.list.iter().map(|server| server.name.clone()).collect())
}

/// Read the servers again, then their tools.
pub fn reload(cx: &mut App) {
    let (Some(cwd), Some(dir)) = (cwd(cx), native::agent_dir()) else { return };
    let root = project_root(cx).map(|root| Arc::from(root.as_path()));
    super::count_tool_servers(root, cx);
    super::mcp_share::rescan(cx);
    let read = cx.background_executor().spawn({
        let (cwd, dir) = (cwd.clone(), dir.clone());
        async move { load(&cwd, &dir) }
    });
    let task = cx.spawn(async move |cx| {
        let (list, rules) = read.await;
        cx.update(|cx| {
            let servers = cx.default_global::<Servers>();
            servers.list = list;
            servers.rules = rules;
            servers._loading = None;
            cx.refresh_windows();
            list_tools(cwd, cx);
        });
    });
    cx.default_global::<Servers>()._loading = Some(task);
}

fn list_tools(cwd: PathBuf, cx: &mut App) {
    let listed = cx.background_executor().spawn(async move { native::mcp_tools(&cwd).unwrap_or_default() });
    let task = cx.spawn(async move |cx| {
        let listed = listed.await;
        cx.update(|cx| {
            let servers = cx.default_global::<Servers>();
            servers.tools = listed
                .into_iter()
                .map(|server| (server.server, server.tools.into_iter().map(|tool| tool.name).collect(), server.error))
                .collect();
            servers._tools = None;
            cx.refresh_windows();
        });
    });
    cx.default_global::<Servers>()._tools = Some(task);
}

pub(crate) fn tools_of(name: &str, cx: &App) -> Option<(Vec<String>, Option<String>)> {
    cx.try_global::<Servers>()?.tools.iter().find(|(server, ..)| server == name).map(|(_, tools, error)| (tools.clone(), error.clone()))
}

fn rules_of(name: &str, cx: &App) -> (Option<Policy>, Option<Policy>) {
    cx.try_global::<Servers>()
        .and_then(|servers| servers.rules.iter().find(|(server, ..)| server == name).map(|(_, read, change)| (*read, *change)))
        .unwrap_or_default()
}

/// Run `work` with dove's agent folder off the UI thread, then read the
/// servers again. Why it failed shows above the rows.
fn change(work: impl FnOnce(&Path) -> anyhow::Result<()> + Send + 'static, cx: &mut App) {
    let Some(dir) = native::agent_dir() else { return };
    let done = cx.background_executor().spawn(async move { work(&dir) });
    cx.spawn(async move |cx| {
        let result = done.await;
        cx.update(|cx| {
            changed(&result, cx);
            reload(cx);
        });
    })
    .detach();
}

/// Keep why a change failed (or forget the last failure).
fn changed(result: &anyhow::Result<()>, cx: &mut App) {
    if let Err(error) = result {
        log::warn!("changing the tool servers: {error:#}");
    }
    cx.default_global::<Servers>().error = result.as_ref().err().map(|error| format!("{error:#}").into());
}

/// Whether a server's row offers Sign in: a remote server that asked for
/// it, or one with no login that isn't connected (in a running task, or
/// when its tools were listed). `listing` is true while the tools are
/// being listed: a server not heard from yet isn't offered one.
fn offers_sign_in(server: &Server, tools: Option<&(Vec<String>, Option<String>)>, listing: bool) -> bool {
    if server.url.is_none() {
        return false;
    }
    if server.status == Some(McpStatus::NeedsSignIn) {
        return true;
    }
    let connected = server.status == Some(McpStatus::Connected) || matches!(tools, Some((_, None)));
    !server.signed_in && !connected && !(listing && tools.is_none())
}

/// "localhost:5432" for a URL or a command naming one.
fn host_in(server: &Server) -> Option<String> {
    let text = server.url.clone().or_else(|| server.command.clone())?;
    let at = text.find("://")?;
    let rest = &text[at + 3..];
    let host = rest.split(['/', ' ']).next()?;
    let host = host.rsplit('@').next().unwrap_or(host);
    (!host.is_empty()).then(|| host.to_string())
}

/// The line under a server's name.
pub fn describe(server: &Server, tools: Option<&(Vec<String>, Option<String>)>, read_only: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    match tools {
        Some((tools, _)) if !tools.is_empty() => {
            parts.push(if tools.len() == 1 { "1 tool".into() } else { format!("{} tools", tools.len()) });
            if !read_only && server.url.is_some() {
                parts.push(tools.iter().take(3).map(|tool| tool.replace('_', " ")).collect::<Vec<_>>().join(", "));
            }
        }
        Some((_, Some(error))) => parts.push(error.clone()),
        _ if !server.enabled => parts.push("Off".into()),
        _ => parts.push("Connecting…".into()),
    }
    if read_only {
        parts.push("read only".into());
    }
    if let Some(host) = host_in(server) {
        parts.push(host);
    }
    parts.join(" · ")
}

fn server_icon(name: &str) -> IconName {
    let name = name.to_lowercase();
    if name.contains("github") || name.contains("gitlab") || name.contains("git") {
        IconName::GitPullRequest
    } else if ["postgres", "sql", "database", "db", "mongo", "redis"].iter().any(|word| name.contains(word)) {
        IconName::Braces
    } else if ["linear", "jira", "todo", "task"].iter().any(|word| name.contains(word)) {
        IconName::ListChecks
    } else {
        IconName::Plug
    }
}

// ----- Signing in -----

struct SignIn {
    server: String,
    bridge: Arc<Bridge>,
    view: LoginView,
    answer: Entity<InputState>,
    _events: Task<()>,
    _subscription: Subscription,
}

impl Global for SignIn {}

/// Sign in to `server`: its steps show on Settings › MCP.
pub(crate) fn sign_in(server: String, window: &mut Window, cx: &mut App) {
    let Some(cwd) = cwd(cx) else { return };
    let name = server.clone();
    let Ok((bridge, rx)) = login::spawn("mcp-login", move |ui| native::mcp_login(&cwd, &name, ui)) else { return };
    let answer = cx.new(|cx| InputState::new(window, cx).placeholder("Paste the URL the browser ended on, or the code"));
    let subscription = window.subscribe(&answer, cx, |_, event: &InputEvent, window, cx| {
        if let InputEvent::PressEnter { .. } = event {
            submit_answer(window, cx);
        }
    });
    let events = cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            let finished = matches!(event, LoginEvent::Finished(_));
            cx.update(|cx| on_login(event, cx));
            if finished {
                break;
            }
        }
    });
    cx.default_global::<Servers>().sign_in_failed = None;
    cx.set_global(SignIn { server, bridge, view: LoginView::default(), answer, _events: events, _subscription: subscription });
    cx.refresh_windows();
}

fn on_login(event: LoginEvent, cx: &mut App) {
    if cx.try_global::<SignIn>().is_none() {
        return;
    }
    let step = cx.global_mut::<SignIn>().view.apply(event);
    match step {
        Step::Nothing | Step::Ask(_) => {}
        Step::OpenBrowser(url) => crate::automation::open_url(&url, cx),
        Step::Finished(result) => {
            let server = cx.remove_global::<SignIn>().server;
            if let Err(error) = result {
                log::warn!("signing in to a tool server: {error}");
                cx.default_global::<Servers>().sign_in_failed = Some((server, format!("Signing in didn't work: {error}").into()));
            }
            reload(cx);
        }
    }
    cx.refresh_windows();
}

fn submit_answer(window: &mut Window, cx: &mut App) {
    let Some(sign_in) = cx.try_global::<SignIn>() else { return };
    let text = sign_in.answer.read(cx).value().trim().to_string();
    let answer = sign_in.answer.clone();
    let Some(prompt) = sign_in.view.field() else { return };
    if text.is_empty() && !prompt.allow_empty {
        return;
    }
    let sign_in = cx.global_mut::<SignIn>();
    sign_in.bridge.answer(text);
    sign_in.view.answered();
    answer.update(cx, |field, cx| field.set_value("", window, cx));
    cx.refresh_windows();
}

/// Stop a sign-in in progress.
pub fn cancel_sign_in(cx: &mut App) -> bool {
    let Some(sign_in) = cx.try_global::<SignIn>() else { return false };
    sign_in.bridge.close();
    cx.remove_global::<SignIn>();
    cx.refresh_windows();
    true
}

// ----- The page -----

/// "Connected" with Browse servers and Add a server.
pub fn header(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    ui::section_header(
        "Connected",
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(kit::link("browse-servers", "Browse servers", 12., &t, |_, cx| {
                cx.open_url("https://github.com/modelcontextprotocol/servers")
            }))
            .child(
                ui::small_button("add-server", Some(IconName::Plus), "Add a server", &t)
                    .on_click(|_, window, cx| open(ServerStep::Add, window, cx)),
            ),
        &t,
    )
    .h(px(23.))
    .into_any_element()
}

/// A row per configured server (the Browser row follows, the kit's).
pub fn rows(_: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let list = servers(cx);
    let signing = cx.try_global::<SignIn>().map(|sign_in| sign_in.server.clone());
    let count = list.len();
    let (error, sign_in_failed, listing) = cx
        .try_global::<Servers>()
        .map(|servers| (servers.error.clone(), servers.sign_in_failed.clone(), servers._tools.is_some()))
        .unwrap_or_default();
    let cells: Vec<AnyElement> =
        list.into_iter()
            .map(|server| {
                let tools = tools_of(&server.name, cx);
                let (_, change_rule) = rules_of(&server.name, cx);
                let read_only = change_rule == Some(Policy::Deny);
                let needs_sign_in = server.url.is_some() && matches!(server.status, Some(McpStatus::NeedsSignIn));
                let offers_sign_in = offers_sign_in(&server, tools.as_ref(), listing);
                let sign_in_failed = sign_in_failed.as_ref().filter(|(who, _)| *who == server.name).map(|(_, why)| why.clone());
                let failed = match &server.status {
                    Some(McpStatus::Failed(why)) | Some(McpStatus::Disconnected(why)) if server.enabled => Some(why.clone()),
                    _ => None,
                };
                let name = server.name.clone();
                let line: AnyElement = if needs_sign_in {
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(t.yellow)
                        .child(if server.signed_in { "Needs you to sign in again" } else { "Needs you to sign in" })
                        .into_any_element()
                } else if let Some(command) = &server.needs_approval {
                    // The whole line, wrapped: Allow trusts exactly it.
                    div()
                        .min_w_0()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(t.yellow)
                        .child(format!("Wants to run {command}"))
                        .into_any_element()
                } else if let Some(why) = &failed {
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(t.red)
                        .child(format!("Not connected: {why}"))
                        .into_any_element()
                } else {
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(t.text_muted)
                        .child(describe(&server, tools.as_ref(), read_only))
                        .into_any_element()
                };
                let action: AnyElement = if offers_sign_in {
                    let who = name.clone();
                    kit::primary_button(SharedString::from(format!("sign-in-{name}")), "Sign in", &t, move |window, cx| {
                        sign_in(who.clone(), window, cx)
                    })
                    .into_any_element()
                } else if let Some(command) = server.needs_approval.clone() {
                    let who = name.clone();
                    kit::primary_button(SharedString::from(format!("allow-{name}")), "Allow", &t, move |_, cx| {
                        let (Some(cwd), who, command) = (cwd(cx), who.clone(), command.clone()) else { return };
                        change(move |_| native::mcp_allow(&cwd, &who, &command), cx);
                    })
                    .into_any_element()
                } else if failed.is_some() {
                    let who = name.clone();
                    ui::small_button(SharedString::from(format!("retry-{name}")), None, "Try again", &t)
                        .on_click(move |_, _, cx| {
                            let who = who.clone();
                            change(move |_| native::mcp_retry(&who), cx);
                        })
                        .into_any_element()
                } else {
                    let who: Arc<str> = name.as_str().into();
                    ui::small_button(SharedString::from(format!("manage-{name}")), None, "Manage", &t)
                        .on_click(move |_, window, cx| open(ServerStep::Manage(who.clone()), window, cx))
                        .into_any_element()
                };
                let on = server.enabled;
                let who = name.clone();
                let toggle = kit::toggle(SharedString::from(format!("on-{name}")), on, &t, move |on, _, cx| {
                    let who = who.clone();
                    change(move |dir| dove_agent::mcp::config::set_server_enabled(dir, &who, on), cx);
                });
                let panel = (signing.as_deref() == Some(name.as_str())).then(|| sign_in_panel(window, &t, cx)).flatten();
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .w_full()
                            .px(px(14.))
                            .py(px(11.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(Icon::new(server_icon(&name)).size(px(15.)).text_color(t.text))
                                            .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child(name.clone())),
                                    )
                                    .child(line),
                            )
                            .child(div().flex().flex_none().items_center().gap(px(10.)).child(action).child(toggle)),
                    )
                    .children(panel)
                    .children(sign_in_failed.map(|why| {
                        div().w_full().px(px(14.)).pb(px(11.)).text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(why)
                    }))
                    .into_any_element()
            })
            .collect();
    let empty = (count == 0).then(|| {
        div()
            .w_full()
            .px(px(14.))
            .py(px(12.))
            .text_size(px(12.5))
            .text_color(t.text_muted)
            .child("No tool server yet. Add one, or browse the ones others made.")
    });
    div()
        .flex()
        .flex_col()
        .w_full()
        .children(error.map(|error| {
            div()
                .w_full()
                .px(px(14.))
                .py(px(9.))
                .text_size(px(12.))
                .line_height(px(15.))
                .text_color(t.red)
                .child(format!("That change wasn't saved: {error}"))
        }))
        .children(
            cells
                .into_iter()
                .enumerate()
                .map(|(ix, cell)| div().w_full().when(ix + 1 < count, |this| this.border_b_1().border_color(t.border_subtle)).child(cell)),
        )
        .children(empty)
        .into_any_element()
}

fn sign_in_panel(_: &mut Window, t: &Tokens, cx: &mut App) -> Option<AnyElement> {
    let sign_in = cx.try_global::<SignIn>()?;
    let cancel = ui::small_button("mcp-sign-in-cancel", None, "Cancel", t).on_click(|_, _, cx| {
        cancel_sign_in(cx);
    });
    let submit = kit::primary_button("mcp-sign-in-continue", "Continue", t, submit_answer);
    let copy = ui::small_button("mcp-sign-in-copy", None, if sign_in.view.copied { "Copied" } else { "Copy" }, t).on_click(|_, _, cx| {
        let Some(sign_in) = cx.try_global::<SignIn>() else { return };
        let Some(code) = sign_in.view.device.as_ref().map(|device| device.user_code.clone()) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        cx.global_mut::<SignIn>().view.copied = true;
        cx.refresh_windows();
    });
    Some(
        login::panel(
            &sign_in.view,
            &sign_in.answer,
            0.,
            PanelButtons { cancel: cancel.into_any_element(), submit: submit.into_any_element(), copy: copy.into_any_element() },
            t,
        )
        .px(px(14.))
        .pb(px(11.))
        .into_any_element(),
    )
}

// ----- Manage and Add a server -----

#[derive(Clone, Debug, PartialEq)]
pub enum ServerStep {
    Add,
    Manage(Arc<str>),
}

/// The open server dialog, the window it shows over and what had focus
/// there before.
#[derive(Default)]
struct OpenServer(Option<(AnyWindowHandle, Entity<ServerDialog>, Option<FocusHandle>)>);

impl Global for OpenServer {}

/// Open the server dialog on `step` over `window`. Made here, not while a
/// frame draws (its field takes focus: see [`super::dialog::open`]).
pub fn open(step: ServerStep, window: &mut Window, cx: &mut App) {
    let here = window.window_handle();
    // Opened again over itself: focus still goes back where it was before.
    let again = cx
        .try_global::<OpenServer>()
        .and_then(|open| open.0.as_ref())
        .filter(|(open, ..)| *open == here)
        .map(|(_, _, restore)| restore.clone());
    let restore = match again {
        Some(restore) => restore,
        None => {
            close(cx);
            window.focused(cx)
        }
    };
    let view = cx.new(|cx| ServerDialog::new(step, window, cx));
    cx.set_global(OpenServer(Some((here, view, restore))));
    cx.refresh_windows();
}

pub fn close(cx: &mut App) -> bool {
    let Some((window, _, restore)) = cx.try_global::<OpenServer>().and_then(|open| open.0.clone()) else { return false };
    cx.set_global(OpenServer::default());
    if let Some(restore) = restore {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| restore.focus(window, cx));
        });
    }
    cx.refresh_windows();
    true
}

/// The server dialog over `window`, when it is open there.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let (_, view, _) = cx.try_global::<OpenServer>()?.0.as_ref().filter(|(open, ..)| *open == window.window_handle())?;
    Some(super::dialog::window_modal(
        "server",
        px(65.),
        px(500.),
        view.clone().into(),
        |cx| {
            close(cx);
        },
        cx,
    ))
}

/// What Test found.
#[derive(Clone, Debug, PartialEq)]
enum Tested {
    None,
    Testing,
    Connected(Vec<String>),
    /// It answered "sign in first": it can be added, then signed in to.
    NeedsSignIn,
    Failed(SharedString),
}

impl Tested {
    /// Whether Add takes a server that tested like this.
    fn can_add(&self) -> bool {
        matches!(self, Tested::Connected(_) | Tested::NeedsSignIn)
    }
}

pub struct ServerDialog {
    step: ServerStep,
    name: Entity<InputState>,
    start: Entity<InputState>,
    by_url: bool,
    tested: Tested,
    test: Option<Task<()>>,
    saving: Option<Task<()>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl ServerDialog {
    fn new(step: ServerStep, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Postgres · dev database"));
        let start =
            cx.new(|cx| InputState::new(window, cx).placeholder("npx -y @modelcontextprotocol/server-postgres postgres://localhost/dev"));
        if step == ServerStep::Add {
            name.update(cx, |field, cx| field.focus(window, cx));
        }
        let subscriptions = vec![cx.subscribe(&start, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.tested = Tested::None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.run_test(cx),
            _ => {}
        })];
        Self {
            step,
            name,
            start,
            by_url: false,
            tested: Tested::None,
            test: None,
            saving: None,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn new_server(&self, cx: &App) -> NewServer {
        let text = self.start.read(cx).value().trim().to_string();
        if self.by_url { NewServer::Url(text) } else { NewServer::Command(text) }
    }

    /// Start the server on its own, list its tools, stop it.
    fn run_test(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        let name = if name.is_empty() { "test".to_string() } else { name };
        let Some(config) = dove_agent::mcp::config::new_server_config(&name, &self.new_server(cx)) else {
            self.tested =
                Tested::Failed(if self.by_url { "Type the server's URL." } else { "Type the command that starts the server." }.into());
            cx.notify();
            return;
        };
        let Some(cwd) = cwd(cx) else { return };
        self.tested = Tested::Testing;
        let work = cx.background_executor().spawn(async move {
            let hub = McpHub::start(vec![config], vec![cwd], None);
            hub.wait_ready(TEST_WAIT);
            let status = hub.statuses().into_iter().next().map(|(_, status)| status);
            let tools: Vec<String> = hub.tool_list().into_iter().map(|tool| tool.name).collect();
            hub.shutdown(Duration::from_secs(2));
            match status {
                Some(McpStatus::Connected) => Tested::Connected(tools),
                Some(McpStatus::NeedsSignIn) => Tested::NeedsSignIn,
                Some(McpStatus::Failed(why)) | Some(McpStatus::Disconnected(why)) => Tested::Failed(why.into()),
                Some(McpStatus::Connecting) | None => Tested::Failed("It didn't answer in 15 seconds.".into()),
                Some(McpStatus::NeedsApproval) => Tested::Failed("It waits for approval.".into()),
                Some(McpStatus::Disabled) => Tested::Failed("It is turned off.".into()),
            }
        });
        self.test = Some(cx.spawn(async move |this, cx| {
            let tested = work.await;
            let _ = this.update(cx, |this, cx| {
                this.tested = tested;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Give the server a name.".into());
            cx.notify();
            return;
        }
        if !self.tested.can_add() || self.saving.is_some() {
            return;
        }
        let Some(dir) = native::agent_dir() else { return };
        let start = self.new_server(cx);
        let saved = cx.background_executor().spawn(async move { dove_agent::mcp::config::save_server(&dir, &name, &start) });
        // The dialog closes once the server is in `mcp.json`; when it
        // couldn't be written (or the name is taken) it stays and says why.
        self.saving = Some(cx.spawn(async move |this, cx| {
            let result = saved.await;
            let _ = this.update(cx, |this, cx| {
                this.saving = None;
                match result {
                    Ok(()) => {
                        changed(&Ok(()), cx);
                        reload(cx);
                        close(cx);
                    }
                    Err(error) => {
                        log::warn!("adding a tool server: {error:#}");
                        this.error = Some(format!("{error:#}").into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn render_add(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let field = |label: &'static str, input: &Entity<InputState>, mono: bool| {
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .w_full()
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(px(6.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(t.border_default)
                        .when(mono, |this| this.font_family(t.mono_font.clone()))
                        .child(Input::new(input).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
        };
        let seg = |label: &'static str, url: bool, cx: &mut Context<Self>| {
            let on = self.by_url == url;
            div()
                .id(label)
                .px(px(10.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.by_url = url;
                    this.tested = Tested::None;
                    let placeholder = if url {
                        "https://mcp.linear.app/mcp"
                    } else {
                        "npx -y @modelcontextprotocol/server-postgres postgres://localhost/dev"
                    };
                    this.start.update(cx, |field, cx| field.set_placeholder(placeholder, window, cx));
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary))
                        .child(label),
                )
        };
        let result: Option<AnyElement> = match &self.tested {
            Tested::None => None,
            Tested::Testing => {
                Some(div().text_size(px(12.)).text_color(t.text_muted).child("Starting it and asking for its tools…").into_any_element())
            }
            Tested::Connected(tools) => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .bg(with_alpha(t.green, 0x12))
                    .border_1()
                    .border_color(with_alpha(t.green, 0x4d))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                            .child(
                                div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(
                                    match tools.len() {
                                        1 => "Connected · 1 tool".to_string(),
                                        n => format!("Connected · {n} tools"),
                                    },
                                ),
                            ),
                    )
                    .when(!tools.is_empty(), |this| {
                        this.child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .line_height(px(15.))
                                .text_color(t.text_secondary)
                                .child(tools.join(" · ")),
                        )
                    })
                    .into_any_element(),
            ),
            Tested::NeedsSignIn => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow))
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .text_color(t.text)
                            .child("It answered, and needs you to sign in. Add it, then press Sign in on its row."),
                    )
                    .into_any_element(),
            ),
            Tested::Failed(why) => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(why.clone()))
                    .into_any_element(),
            ),
        };
        let ready = self.tested.can_add();
        let tested = !matches!(self.tested, Tested::None);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .pt(px(18.))
            .px(px(20.))
            .pb(px(16.))
            .child(
                div()
                    .text_size(px(15.))
                    .line_height(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Add a tool server"),
            )
            .child(field("Name", &self.name, false))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child("Starts with"))
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .child(seg("A command", false, cx))
                            .child(seg("A URL", true, cx)),
                    ),
            )
            .child(field(if self.by_url { "URL" } else { "Command" }, &self.start, true))
            .children(result)
            .children(self.error.clone().map(|error| div().text_size(px(12.)).text_color(t.red).child(error)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .child(
                        ui::small_button("server-test", None, if tested { "Test again" } else { "Test" }, t)
                            .on_click(cx.listener(|this, _, _, cx| this.run_test(cx))),
                    )
                    .child(div().flex_1())
                    .child(ui::small_button("server-cancel", None, "Cancel", t).on_click(|_, _, cx| {
                        close(cx);
                    }))
                    .child(
                        kit::primary_button("server-add", "Add", t, |_, _| {})
                            .when(!ready, |this| this.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                    ),
            )
    }

    fn render_manage(&self, name: &Arc<str>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let server = cx.try_global::<Servers>().and_then(|servers| servers.list.iter().find(|server| *server.name == **name).cloned());
        let tools = tools_of(name, cx);
        let (read, change_rule) = rules_of(name, cx);
        let policy_row = |label: &'static str, read_side: bool, current: Option<Policy>, cx: &mut Context<Self>| {
            let options: [(&'static str, Option<Policy>); 4] =
                [("As set for all", None), ("Allow", Some(Policy::Allow)), ("Ask", Some(Policy::Prompt)), ("Never", Some(Policy::Deny))];
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .w_full()
                .child(div().flex_1().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(label))
                .child(div().flex().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(options.into_iter().map(
                    |(text, policy)| {
                        let on = current == policy;
                        let server = name.to_string();
                        div()
                            .id(SharedString::from(format!("{label}-{text}")))
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(on, |this| this.bg(t.surface_active))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let server = server.clone();
                                change(move |dir| dove_agent::permissions::save_mcp_policy(dir, Some(&server), read_side, policy), cx);
                            }))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                                    .when(!on, |this| this.text_color(t.text_secondary))
                                    .child(text),
                            )
                    },
                )))
        };
        let how = server.as_ref().and_then(|server| server.url.clone().or_else(|| server.command.clone())).unwrap_or_default();
        let signed_in = server.as_ref().is_some_and(|server| server.url.is_some() && server.signed_in);
        let tool_list: AnyElement = match &tools {
            Some((list, _)) if !list.is_empty() => div()
                .id("server-tools")
                .flex()
                .flex_col()
                .gap(px(2.))
                .max_h(px(180.))
                .overflow_y_scroll()
                .children(list.iter().map(|tool| {
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(t.text_secondary)
                        .child(tool.clone())
                }))
                .into_any_element(),
            Some((_, Some(error))) => div().text_size(px(12.)).text_color(t.text_muted).child(error.clone()).into_any_element(),
            _ => div().text_size(px(12.)).text_color(t.text_muted).child("Listing its tools…").into_any_element(),
        };
        let config = native::agent_dir().map(|dir| dir.join("mcp.json"));
        let out = name.to_string();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .pt(px(18.))
            .px(px(20.))
            .pb(px(16.))
            .child(div().flex().items_center().gap(px(8.)).child(Icon::new(server_icon(name)).size(px(16.)).text_color(t.text)).child(
                div().text_size(px(15.)).line_height(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name.to_string()),
            ))
            .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).line_height(px(15.)).text_color(t.text_muted).child(how))
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_secondary)
                    .child("When AI uses its tools"),
            )
            .child(policy_row("Tools that only read", true, read, cx))
            .child(policy_row("Tools that change things", false, change_rule, cx))
            .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_secondary).child(
                match &tools {
                    Some((list, _)) if !list.is_empty() => format!("Its tools · {}", list.len()),
                    _ => "Its tools".to_string(),
                },
            ))
            .child(tool_list)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .pt(px(6.))
                    .when_some(config, |this, config| {
                        this.child(ui::small_button("server-config", Some(IconName::Braces), "Edit mcp.json", t).on_click(
                            move |_, window, cx| {
                                close(cx);
                                ui::open_file(config.clone(), window, cx);
                            },
                        ))
                    })
                    .when(signed_in, |this| {
                        this.child(ui::small_button("server-sign-out", None, "Sign out", t).on_click(move |_, _, cx| {
                            let (Some(cwd), out) = (cwd(cx), out.clone()) else { return };
                            change(move |_| native::mcp_logout(&cwd, &out), cx);
                        }))
                    })
                    .child(div().flex_1())
                    .child(kit::primary_button("server-done", "Done", t, |_, cx| {
                        close(cx);
                    })),
            )
    }
}

impl Render for ServerDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match self.step.clone() {
            ServerStep::Add => self.render_add(&t, cx),
            ServerStep::Manage(name) => self.render_manage(&name, &t, cx),
        };
        div().id("server-dialog-body").w_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn server(url: Option<&str>, command: Option<&str>) -> Server {
        Server {
            name: "x".into(),
            url: url.map(str::to_owned),
            command: command.map(str::to_owned),
            enabled: true,
            signed_in: false,
            status: None,
            needs_approval: None,
        }
    }

    #[test]
    fn a_servers_line_says_its_tools_and_where_it_runs() {
        let postgres = server(None, Some("npx -y @modelcontextprotocol/server-postgres postgres://localhost:5432/dev"));
        let tools = (vec!["query".to_string(), "list_tables".into(), "describe_table".into(), "explain".into()], None);
        assert_eq!(describe(&postgres, Some(&tools), true), "4 tools · read only · localhost:5432");
        let github = server(Some("https://api.githubcopilot.com/mcp/"), None);
        let tools = (vec!["create_issue".to_string(), "list_pull_requests".into()], None);
        assert_eq!(describe(&github, Some(&tools), false), "2 tools · create issue, list pull requests · api.githubcopilot.com");
        assert_eq!(describe(&server(None, Some("node x.js")), Some(&(Vec::new(), Some("Failed".into()))), false), "Failed");
    }

    #[test]
    fn a_server_that_answers_sign_in_first_can_be_added() {
        assert!(Tested::NeedsSignIn.can_add());
        assert!(Tested::Connected(Vec::new()).can_add());
        assert!(!Tested::None.can_add());
        assert!(!Tested::Testing.can_add());
        assert!(!Tested::Failed("no".into()).can_add());
    }

    #[test]
    fn sign_in_is_offered_for_a_remote_server_with_no_login_that_is_not_connected() {
        let remote = server(Some("https://mcp.linear.app/mcp"), None);
        let needs = (Vec::new(), Some("linear needs sign-in (Settings › MCP)".to_string()));
        let listed = (vec!["search".to_string()], None);
        // No task runs it (no status): what listing its tools found decides.
        assert!(offers_sign_in(&remote, Some(&needs), false));
        assert!(offers_sign_in(&remote, None, false));
        assert!(!offers_sign_in(&remote, None, true), "not before it was heard from");
        assert!(!offers_sign_in(&remote, Some(&listed), false), "it connects without a login");
        assert!(!offers_sign_in(&Server { status: Some(McpStatus::Connected), ..remote.clone() }, None, false));
        assert!(!offers_sign_in(&Server { signed_in: true, ..remote.clone() }, Some(&needs), false));
        // A running task's connection asked for it: also when a login is stored (it ran out).
        assert!(offers_sign_in(&Server { signed_in: true, status: Some(McpStatus::NeedsSignIn), ..remote.clone() }, Some(&listed), true));
        // A local server never signs in.
        assert!(!offers_sign_in(&server(None, Some("node x.js")), Some(&needs), false));
    }
}
