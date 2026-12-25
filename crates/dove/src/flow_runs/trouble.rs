//! The column cards of a run that can't continue (sheet 151912): waiting on
//! a busy provider, a provider down, this run's spend limit, too much for
//! the model, a retired model, offline, a tool that stopped responding,
//! and an agent that looks stuck. A key that stopped working keeps
//! 151255's larger card ([`super::paused::card`]).
//!
//! The runtime raises each as an approval (`dove_agent::agent_loop`'s
//! pausing and stalling, `flow::budget`); its detail's last line holds the
//! card's facts (`kind=down;who=Reverser;…`).

use std::{collections::HashMap, sync::Arc, time::Duration};

use dove_agents::Approval;
use dove_flow::runs;
use dove_llm::FailureKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::paused::{Pause, respond};
use crate::{
    agents::AgentSession,
    ai::picker,
    kit::{Btn, Menu, MenuEvent, MenuItem, menu_overlay},
    theme::{Tokens, tokens, with_alpha},
};

/// The id of a run's spend-limit question (`dove_agent::flow::budget`).
pub const BUDGET_ID: &str = "flow-budget-";
const ALLOW_MORE: &str = "flow-budget-allow";
const RAISE_LIMIT: &str = "flow-budget-raise";
const STOP_RUN: &str = "flow-budget-stop";

pub fn is_budget(id: &str) -> bool {
    id.starts_with(BUDGET_ID)
}

/// The facts of an approval's card: its detail's last line, `key=value;…`.
pub fn facts(approval: &Approval) -> HashMap<String, String> {
    let detail = approval.detail.as_deref().unwrap_or_default();
    let Some(line) = detail.lines().last().filter(|line| line.starts_with("kind=")) else { return HashMap::new() };
    line.split(';').filter_map(|pair| pair.split_once('=')).map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
}

/// A pause that goes on by itself and needs nothing from you (a busy provider).
pub fn waits_by_itself(id: &str) -> bool {
    id.contains("pause-wait-")
}

/// Unix milliseconds now.
fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// "4 min", "just now".
fn minutes_since(since: Option<i64>) -> Option<String> {
    let mins = (now_ms() - since?).max(0) / 60_000;
    Some(if mins == 0 { "just now".to_owned() } else { format!("{mins} min") })
}

/// "$0.60", "$5".
fn money(text: &str) -> String {
    text.parse::<f64>().map_or_else(|_| format!("${text}"), dollars)
}

/// "$5", "$0.60", "$12.50".
fn dollars(usd: f64) -> String {
    if usd >= 1. && (usd - usd.round()).abs() < 1e-9 { format!("${}", usd.round() as i64) } else { format!("${usd:.2}") }
}

/// "240K", "1M".
fn tokens_short(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1e6;
        if (millions - millions.round()).abs() < 0.05 { format!("{}M", millions.round() as u64) } else { format!("{millions:.1}M") }
    } else {
        format!("{}K", (tokens as f64 / 1e3).round() as u64)
    }
}

/// How a card is coloured.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Red,
    Yellow,
    Grey,
}

impl Tone {
    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Tone::Red => t.red,
            Tone::Yellow => t.yellow,
            Tone::Grey => t.text_secondary,
        }
    }
}

/// The card: its tone's tint and border, the header (icon, what, whose)
/// and the headline.
fn frame(tone: Tone, icon: IconName, icon_size: f32, title: String, right: Option<String>, headline: String, t: &Tokens) -> Div {
    let color = tone.color(t);
    v_flex()
        .w_full()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(with_alpha(color, 0x0d))
        .border_1()
        .border_color(with_alpha(color, 0x66))
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(Icon::new(icon).size(px(icon_size)).text_color(color))
                .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(color).child(title))
                .child(div().flex_1())
                .children(
                    right.filter(|right| !right.is_empty()).map(|right| div().text_size(px(11.5)).text_color(t.text_muted).child(right)),
                ),
        )
        .child(div().w_full().text_size(px(13.5)).line_height(px(19.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(headline))
}

/// One way to go on: what it does, what it means, its button.
fn way(title: String, line: String, button: impl IntoElement, chosen: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(10.))
        .py(px(9.))
        .px(px(10.))
        .rounded(px(8.))
        .border_1()
        .when(chosen, |this| this.bg(with_alpha(t.blue, 0x12)).border_color(with_alpha(t.blue, 0x73)))
        .when(!chosen, |this| this.border_color(t.border_subtle))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .child(div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(line)),
        )
        .child(button)
}

/// A kept line: its mark and what it says.
fn kept(icon: IconName, size: f32, color: Hsla, line: String, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(7.))
        .child(Icon::new(icon).flex_none().size(px(size)).text_color(color))
        .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(16.)).text_color(t.text_secondary).child(line))
}

/// What failed, in mono ("test checksum_matches_c ... FAILED").
fn code(line: String, t: &Tokens) -> Div {
    div()
        .w_full()
        .py(px(5.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(t.well_bg)
        .text_size(px(11.5))
        .line_height(px(15.))
        .font_family(crate::theme::MONO_FONT)
        .text_color(t.error_text)
        .child(line)
}

/// A 4px bar `fraction` full.
fn bar(fraction: f32, color: Hsla, t: &Tokens) -> Div {
    div()
        .w_full()
        .h(px(4.))
        .rounded(px(2.))
        .bg(t.surface_active)
        .child(div().h_full().w(relative(fraction.clamp(0., 1.))).rounded(px(2.)).bg(color))
}

/// A small muted line under the card's body.
fn note(line: String, t: &Tokens) -> Div {
    div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(line)
}

/// "Stop and keep what's done".
fn stop_link(id: &str, session: &Entity<AgentSession>, approval: &Arc<str>, option: &'static str, t: &Tokens) -> impl IntoElement {
    let (session, approval) = (session.clone(), approval.clone());
    div()
        .id(SharedString::from(format!("{id}-stop")))
        .text_size(px(12.))
        .text_color(t.text_muted)
        .cursor_pointer()
        .hover(|this| this.text_color(t.text))
        .child("Stop and keep what's done")
        .on_click(move |_, _, cx| respond(&session, &approval, option, None, cx))
}

/// An answer button: `option` of `approval`.
fn answer(
    id: &str,
    label: impl Into<SharedString>,
    primary: bool,
    session: &Entity<AgentSession>,
    approval: &Arc<str>,
    option: Arc<str>,
    typed: Option<String>,
) -> Btn {
    let (session, approval) = (session.clone(), approval.clone());
    let btn = Btn::new(SharedString::from(format!("{id}-{option}")), label)
        .on_click(move |_, _, cx| respond(&session, &approval, &option, typed.as_deref(), cx));
    if primary { btn.primary() } else { btn }
}

/// Redraw the window in a second (a countdown).
fn tick(window: &mut Window, cx: &mut App) {
    #[derive(Default)]
    struct Ticking(std::collections::HashSet<EntityId>);
    impl Global for Ticking {}
    let view = window.current_view();
    if !cx.default_global::<Ticking>().0.insert(view) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        cx.update(|cx| {
            cx.default_global::<Ticking>().0.remove(&view);
            cx.notify(view);
        });
    })
    .detach();
}

/// Ways the user chose that need no answer (Keep waiting), by approval.
#[derive(Default)]
struct Chosen(std::collections::HashSet<Arc<str>>);

impl Global for Chosen {}

/// A menu open on a card (models to pick, limits to raise to).
#[derive(Default)]
struct OpenMenu(Option<(Entity<Menu>, Subscription)>);

impl Global for OpenMenu {}

fn open_menu(items: Vec<MenuItem>, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    if items.is_empty() {
        return;
    }
    let menu = cx.new(|cx| Menu::new(items, at, Anchor::TopRight, window, cx).width(240.));
    let subscription = cx.subscribe(&menu, |_, event: &MenuEvent, cx| {
        if matches!(event, MenuEvent::Dismissed) {
            cx.default_global::<OpenMenu>().0 = None;
            cx.refresh_windows();
        }
    });
    cx.default_global::<OpenMenu>().0 = Some((menu, subscription));
    cx.refresh_windows();
}

/// Pick another: a model for the paused agent, which goes on with it. A
/// retired model's (`retired`: it and the run) can replace it in the flow
/// too.
fn pick_model(
    session: &Entity<AgentSession>,
    approval: &Arc<str>,
    key: SharedString,
    retired: Option<(String, Arc<runs::RunRecord>)>,
    window: &mut Window,
    cx: &mut App,
) {
    let (session, approval) = (session.clone(), approval.clone());
    let request = picker::Request::new(key, None).tools();
    let request = if retired.is_some() { request.scopes("Use it", &["This run only", "In the flow"]) } else { request };
    request.open(window, cx, move |next, scope, window, cx| {
        if let (1, Some((model, run))) = (scope, &retired) {
            replace_in_flow(run, model, &next, window, cx);
        }
        respond(&session, &approval, "model", Some(&next), cx);
    });
}

/// A Pick button that opens the model picker under it.
fn pick_button(
    id: &'static str,
    label: &'static str,
    key: SharedString,
    open: impl Fn(SharedString, &mut Window, &mut App) + 'static,
) -> Div {
    let anchor = picker::anchor(key.clone());
    div().relative().child(Btn::new(id, label).on_click(move |_, window, cx| open(key.clone(), window, cx))).child(anchor)
}

/// Run every step of the flow on `model` (an effort kept) on `next` instead.
fn replace_in_flow(run: &runs::RunRecord, model: &str, next: &str, window: &mut Window, cx: &mut App) {
    let (model, next) = (model.to_owned(), next.to_owned());
    save_flow(
        run,
        move |flow| {
            // Teams' agents too.
            let graphs = std::iter::once(&mut flow.graph).chain(flow.swarms.values_mut().map(|swarm| &mut swarm.graph));
            for node in graphs.flat_map(|graph| graph.nodes.iter_mut()) {
                if let dove_flow::NodeKind::Agent(agent) | dove_flow::NodeKind::TeamLead(agent) = &mut node.kind
                    && let Some(rest) = agent.model.strip_prefix(model.as_str())
                    && (rest.is_empty() || rest.starts_with(':'))
                {
                    agent.model = format!("{next}{rest}");
                }
            }
        },
        window,
        cx,
    );
}

/// Settings › AI, where keys are.
fn open_keys(window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_settings_page(crate::settings::registry::Page::Ai, window, cx));
    });
}

/// The run of the session's flow task, when it has one.
fn run_of(session: &Entity<AgentSession>, cx: &mut App) -> Option<Arc<runs::RunRecord>> {
    let id = session.read(cx).flow().and_then(|flow| flow.run.as_ref()).map(|run| run.id.to_string())?;
    super::record(&id, cx)
}

/// How many files the agents of `node` changed in this task so far.
fn files_of(session: &Entity<AgentSession>, run: &runs::RunRecord, node: &str, cx: &App) -> usize {
    let session = session.read(cx);
    let cwd = session.cwd();
    let mut files: Vec<std::path::PathBuf> = session
        .worker_edits()
        .iter()
        .filter(|edit| run.node_of_agent(&edit.agent).as_deref() == Some(node))
        .filter_map(|edit| crate::changes::edits::edited_path(&edit.call, cwd))
        .collect();
    files.sort();
    files.dedup();
    files.len()
}

/// Save `edit` to the flow run `run` belongs to: one of yours, or the
/// project's file that has its id. `false` when it couldn't be (a notice
/// says why).
pub(super) fn save_flow(run: &runs::RunRecord, edit: impl FnOnce(&mut dove_flow::Flow), window: &mut Window, cx: &mut App) -> bool {
    let Some(dir) = super::agent_dir() else { return false };
    let store = dove_flow::FlowStore::open(&dir);
    let root = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf());
    let saved = match store.locate(root.as_deref(), &run.head.flow) {
        dove_flow::store::Whereabouts::Project(path) => {
            dove_flow::project::read(&path).map_err(|error| error.to_string()).and_then(|mut flow| {
                edit(&mut flow);
                flow.rev += 1;
                dove_flow::project::save(&path, &flow).map_err(|error| error.to_string())
            })
        }
        _ => store.load(&run.head.flow).map_err(|error| error.to_string()).and_then(|mut flow| {
            edit(&mut flow);
            store.save(&mut flow).map_err(|error| error.to_string())
        }),
    };
    if let Err(error) = &saved {
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Couldn't save the flow: {error}"));
    }
    saved.is_ok()
}

/// The card of `approval` in the task's column; `None` for a pause this
/// module doesn't draw (a key: [`super::paused::card`]).
pub fn card(session: &Entity<AgentSession>, approval: &Approval, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let facts = facts(approval);
    let kind = if is_budget(&approval.id) { "budget" } else { facts.get("kind").map(String::as_str).unwrap_or_default() };
    let t = tokens(cx);
    let card = match kind {
        "wait" => wait(session, approval, &facts, window, cx, &t),
        "down" => down(session, approval, &facts, cx, &t),
        "budget" => budget(session, approval, &facts, cx, &t),
        "toobig" => too_big(session, approval, &facts, cx, &t),
        "retired" => retired(session, approval, &facts, cx, &t),
        "offline" => offline(cx, &t),
        "tool" => tool(session, approval, &facts, &t),
        "stuck" => stuck(session, approval, &facts, window, cx, &t),
        _ => return None,
    };
    let menu = cx.try_global::<OpenMenu>().and_then(|menus| menus.0.as_ref().map(|(menu, _)| menu.clone()));
    Some(v_flex().w_full().child(card).children(menu.map(|menu| menu_overlay(&menu, cx).into_any_element())).into_any_element())
}

/// "Waiting on Anthropic": it tries again by itself; the same model through
/// another provider now.
fn wait(
    session: &Entity<AgentSession>,
    approval: &Approval,
    facts: &HashMap<String, String>,
    window: &mut Window,
    cx: &mut App,
    t: &Tokens,
) -> Div {
    tick(window, cx);
    let number = |key: &str| facts.get(key).and_then(|value| value.parse::<i64>().ok());
    let until = number("until").unwrap_or_default();
    let total = number("wait").unwrap_or(1).max(1);
    let left = (until - now_ms()).max(0);
    let fraction = 1. - left as f32 / total as f32;
    let provider = facts.get("provider").cloned().unwrap_or_default();
    let id = approval.id.clone();
    let now =
        approval.options.first().map(|option| answer("trouble-wait", option.label.clone(), false, session, &id, option.id.clone(), None));
    frame(Tone::Yellow, IconName::Clock, 15., format!("Waiting on {provider}"), facts.get("who").cloned(), approval.title.clone(), t)
        .child(
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(
                    h_flex()
                        .w_full()
                        .child(div().text_size(px(12.)).text_color(t.text).child(if left > 0 {
                            format!("Trying again in {} s", (left + 999) / 1000)
                        } else {
                            "Trying again now".to_owned()
                        }))
                        .child(div().flex_1())
                        .children(
                            number("try")
                                .zip(number("of"))
                                .map(|(n, of)| div().text_size(px(11.5)).text_color(t.text_muted).child(format!("try {n} of {of}"))),
                        ),
                )
                .child(bar(fraction, t.yellow, t)),
        )
        .child(note("Nothing to do: it continues by itself.".into(), t))
        .children(now.map(|now| h_flex().w_full().child(div().flex_1()).child(now)))
}

/// "Couldn't reach OpenRouter after 10 tries", "The answer from Venice
/// broke off 10 times": the same model elsewhere, or keep waiting.
fn down(session: &Entity<AgentSession>, approval: &Approval, facts: &HashMap<String, String>, cx: &mut App, t: &Tokens) -> Div {
    let since = facts.get("since").and_then(|since| since.parse().ok());
    let id = approval.id.clone();
    let status = facts.get("status").cloned().map(|host| {
        let url = format!("https://{host}");
        h_flex().gap(px(6.)).child(div().text_size(px(12.)).text_color(t.text_muted).child("Their status page:")).child(
            h_flex()
                .id("trouble-status-page")
                .gap(px(4.))
                .cursor_pointer()
                .child(Icon::new(IconName::ExternalLink).size(px(13.)).text_color(t.blue))
                .child(div().text_size(px(12.)).text_color(t.blue).child(host))
                .on_click(move |_, _, cx| cx.open_url(&url)),
        )
    });
    let pause = Pause::of(approval);
    let mut ways = v_flex().w_full().gap(px(6.));
    if let Some((option, label)) = pause.via.clone() {
        ways = ways.child(way(
            label,
            "Same model, already connected.".into(),
            answer("trouble-down", "Use it", true, session, &id, option, None),
            false,
            t,
        ));
    }
    if let Some(connect) = approval.options.iter().find(|option| option.id.starts_with("connect:")) {
        let other = connect.label.trim_start_matches("Use ").trim_end_matches(" directly").to_owned();
        let article = if other.starts_with(['A', 'E', 'I', 'O', 'U']) { "an" } else { "a" };
        ways = ways.child(way(
            connect.label.clone(),
            format!("Same model. Needs {article} {other} key."),
            Btn::new("trouble-down-connect", "Connect").on_click(|_, window, cx| open_keys(window, cx)),
            false,
            t,
        ));
    }
    if pause.can_wait {
        let waiting = cx.try_global::<Chosen>().is_some_and(|chosen| chosen.0.contains(&id));
        let chosen = id.clone();
        ways = ways.child(way(
            "Keep waiting".into(),
            "Dove tries every minute and resumes by itself.".into(),
            Btn::new("trouble-down-wait", if waiting { "Waiting" } else { "Wait" }).disabled(waiting).on_click(move |_, _, cx| {
                cx.default_global::<Chosen>().0.insert(chosen.clone());
                cx.refresh_windows();
            }),
            waiting,
            t,
        ));
    }
    // What every try ran into, as the agent said it: the WiFi mark only
    // when no connection opened.
    let what = facts.get("what").cloned().unwrap_or_default();
    let icon = if facts.get("cause").is_some_and(|cause| *cause == FailureKind::Connect.to_string()) {
        IconName::WifiOff
    } else {
        IconName::TriangleAlert
    };
    frame(Tone::Red, icon, 15., what, minutes_since(since), approval.title.clone(), t).children(status).child(ways)
}

/// "Reached this run's limit": a little more for this run, a new limit for
/// the flow, or stop.
fn budget(session: &Entity<AgentSession>, approval: &Approval, facts: &HashMap<String, String>, cx: &mut App, t: &Tokens) -> Div {
    let run = run_of(session, cx);
    let who = run.as_ref().zip(facts.get("node").filter(|node| !node.is_empty())).map(|(run, node)| run.name(&run.names(), node));
    let flow = facts.get("flow").cloned().unwrap_or_default();
    let limit_text = facts.get("limit").cloned().unwrap_or_default();
    let limit = money(&limit_text);
    let headline = match &who {
        Some(who) => format!("{flow} is capped at {limit} a run. This run got there while {who} was writing."),
        None => format!("{flow} is capped at {limit} a run. This run got there."),
    };
    let mut kept_lines = v_flex().w_full().gap(px(5.));
    if let Some(who) = &who {
        let files = run.as_ref().zip(facts.get("node")).map_or(0, |(run, node)| files_of(session, run, node, cx));
        let count = match files {
            0 => String::new(),
            1 => ": 1 file".to_owned(),
            n => format!(": {n} files"),
        };
        kept_lines = kept_lines.child(kept(IconName::Check, 14., t.green, format!("{who}'s draft so far is kept{count}"), t));
    }
    let spent = money(facts.get("spent").map_or("0", String::as_str));
    let needs = facts.get("need").map(|need| match &who {
        Some(who) => format!(" · {who} needs about {} more", money(need)),
        None => format!(" · the next step needs about {} more", money(need)),
    });
    kept_lines = kept_lines.child(kept(IconName::Wallet, 15., t.text_secondary, format!("{spent} spent{}", needs.unwrap_or_default()), t));
    let id = approval.id.clone();
    let allow = approval.options.iter().find(|option| &*option.id == ALLOW_MORE).map(|option| option.label.clone()).unwrap_or_default();
    let raise = {
        let (session, id, run) = (session.clone(), id.clone(), run.clone());
        let limit = limit_text.parse::<f64>().unwrap_or(1.);
        Btn::new("trouble-budget-change", "Change").on_click(move |event, window, cx| {
            let items = [1.5, 2., 3., 5.]
                .into_iter()
                .map(|times| {
                    let to = ((limit * times) * 100.).round() / 100.;
                    let (session, id, run) = (session.clone(), id.clone(), run.clone());
                    MenuItem::new(format!("{} a run", dollars(to))).on_select(move |window, cx| {
                        if let Some(run) = &run {
                            save_flow(run, |flow| flow.limits.budget = Some(to), window, cx);
                        }
                        respond(&session, &id, RAISE_LIMIT, Some(&format!("{to:.2}")), cx);
                    })
                })
                .collect();
            open_menu(items, event.position(), window, cx);
        })
    };
    frame(Tone::Yellow, IconName::Wallet, 15., "Reached this run's limit".into(), who.clone(), headline, t)
        .child(kept_lines)
        .child(
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(way(
                    allow,
                    format!("The flow's limit stays {limit}."),
                    answer("trouble-budget", "Allow", true, session, &id, ALLOW_MORE.into(), None),
                    false,
                    t,
                ))
                .child(way("Raise the flow's limit".into(), "For every run from now on.".into(), raise, false, t)),
        )
        .child(stop_link("trouble-budget", session, &id, STOP_RUN, t))
}

/// "Too much for Opus 5.5": a model that takes it, or the step before
/// sends less.
fn too_big(session: &Entity<AgentSession>, approval: &Approval, facts: &HashMap<String, String>, cx: &mut App, t: &Tokens) -> Div {
    let number = |key: &str| facts.get(key).and_then(|value| value.parse::<u64>().ok()).unwrap_or_default();
    let (tokens, window) = (number("tokens"), number("window").max(1));
    let name = facts.get("name").cloned().unwrap_or_default();
    let who = facts.get("who").cloned().filter(|who| !who.is_empty());
    // The input it was given: the largest that came into the step.
    let port = facts.get("input").cloned().or_else(|| {
        let run = run_of(session, cx)?;
        let node = run.marks().into_iter().rev().find_map(|(node, (mark, _))| (mark == runs::Mark::NeedsYou).then_some(node))?;
        run.inputs_by(&node, u64::MAX).into_iter().next().map(|(port, _)| port)
    });
    let id = approval.id.clone();
    let mut ways = v_flex().w_full().gap(px(6.));
    let bigger = approval.options.iter().find(|option| option.id.starts_with("bigger:"));
    if let Some(bigger) = bigger {
        let takes = number("bigger_window");
        let cost = facts.get("bigger_cost").map(|cost| format!(" About {} for this step.", money(cost))).unwrap_or_default();
        ways = ways.child(way(
            bigger.label.clone(),
            format!("Takes {}.{cost}", tokens_short(takes)),
            answer("trouble-toobig", "Use it", true, session, &id, bigger.id.clone(), None),
            false,
            t,
        ));
    } else {
        let (session, id) = (session.clone(), id.clone());
        ways = ways.child(way(
            "Use another model".into(),
            "Just for this step.".into(),
            pick_button("trouble-toobig-pick", "Pick", format!("trouble-toobig-pick-{id}").into(), move |key, window, cx| {
                pick_model(&session, &id, key, None, window, cx)
            }),
            false,
            t,
        ));
    }
    if let Some(less) = approval.options.iter().find(|option| option.id.starts_with("less:")) {
        let from = facts.get("from").cloned().unwrap_or_default();
        ways = ways.child(way(
            less.label.clone(),
            format!("Only what {} needs for this task.", who.as_deref().unwrap_or("the step")),
            answer("trouble-toobig", format!("Ask {from}"), false, session, &id, less.id.clone(), None),
            false,
            t,
        ));
    }
    frame(Tone::Yellow, IconName::TriangleAlert, 12., format!("Too much for {name}"), who, approval.title.clone(), t)
        .child(
            v_flex()
                .w_full()
                .gap(px(4.))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(div().text_size(px(11.5)).text_color(t.flow.pin_text).child(port.unwrap_or_else(|| "input".to_owned())))
                        .child(div().flex_1())
                        .child(div().text_size(px(11.5)).text_color(t.yellow).child(format!(
                            "{} of {}",
                            tokens_short(tokens),
                            tokens_short(window)
                        ))),
                )
                .child(bar(tokens as f32 / window as f32, t.yellow, t)),
        )
        .child(ways)
}

/// "A model was retired": its replacement for this run, or in the flow.
fn retired(session: &Entity<AgentSession>, approval: &Approval, facts: &HashMap<String, String>, cx: &mut App, t: &Tokens) -> Div {
    let run = run_of(session, cx);
    let model = facts.get("model").cloned().unwrap_or_default();
    // The steps of the flow on that model.
    let used_by: Vec<(String, Hsla)> = run
        .as_ref()
        .and_then(|run| run.flow())
        .map(|flow| {
            flow.graph
                .nodes
                .iter()
                .filter(|node| matches!(&node.kind, dove_flow::NodeKind::Agent(agent) | dove_flow::NodeKind::TeamLead(agent) if agent.model.split(':').next() == Some(model.as_str())))
                .map(|node| (dove_flow::validate::node_title(node, &flow.swarms), super::hue(super::color_of(node), t)))
                .collect()
        })
        .unwrap_or_default();
    let used_by = if used_by.is_empty() {
        facts.get("who").filter(|who| !who.is_empty()).map(|who| vec![(who.clone(), t.text_muted)]).unwrap_or_default()
    } else {
        used_by
    };
    let flow_name = run.as_ref().map(|run| run.head.flow_name.clone()).filter(|name| !name.is_empty());
    let id = approval.id.clone();
    let this_run = approval.options.iter().find(|option| option.id.starts_with("this-run:")).map(|option| option.id.clone());
    let next_name = facts.get("next_name").cloned().unwrap_or_default();
    let short = next_name.rsplit(' ').next().unwrap_or(&next_name).to_owned();
    // Pick another on the left; the replacement's two on the right, under it
    // when the column is too narrow for all three.
    let mut actions = h_flex().w_full().flex_wrap().gap(px(6.));
    let mut replace = h_flex().gap(px(6.));
    let (session2, id2, retired) = (session.clone(), id.clone(), run.clone().map(|run| (model.clone(), run)));
    actions = actions
        .child(pick_button("trouble-retired-pick", "Pick another", format!("trouble-retired-pick-{id}").into(), move |key, window, cx| {
            pick_model(&session2, &id2, key, retired.clone(), window, cx)
        }))
        .child(div().flex_1());
    if let Some(option) = this_run {
        let next = option.trim_start_matches("this-run:").to_owned();
        replace = replace.child(answer("trouble-retired", "This run only", false, session, &id, option.clone(), None));
        let (session, id, run, model) = (session.clone(), id.clone(), run.clone(), model.clone());
        replace =
            replace.child(Btn::new("trouble-retired-flow", format!("Use {short} in the flow")).primary().on_click(move |_, window, cx| {
                if let Some(run) = &run {
                    replace_in_flow(run, &model, &next, window, cx);
                }
                respond(&session, &id, &option, None, cx);
            }));
    }
    let actions = actions.child(replace);
    let chips = h_flex()
        .w_full()
        .flex_wrap()
        .gap(px(6.))
        .child(div().text_size(px(12.)).text_color(t.text_muted).child("Used by"))
        .children(used_by.into_iter().map(|(name, hue)| {
            h_flex()
                .gap(px(4.))
                .py(px(1.))
                .pl(px(5.))
                .pr(px(6.))
                .rounded(px(4.))
                .bg(t.surface_subtle)
                .child(div().size(px(6.)).rounded_full().bg(hue))
                .child(div().text_size(px(11.)).text_color(t.text).child(name))
        }))
        .children(flow_name.map(|name| div().text_size(px(12.)).text_color(t.text_muted).child(format!("in {name}"))));
    frame(Tone::Yellow, IconName::Sparkles, 13., "A model was retired".into(), None, approval.title.clone(), t).child(chips).child(actions)
}

/// "You're offline": every task waiting on the network, and what keeps going.
fn offline(cx: &mut App, t: &Tokens) -> Div {
    let paused = super::paused_sessions(cx)
        .into_iter()
        .filter(|(_, approval)| facts(approval).get("kind").map(String::as_str) == Some("offline"))
        .count()
        .max(1);
    let headline = match paused {
        1 => "1 task paused. It resumes by itself when you're back.".to_owned(),
        n => format!("{n} tasks paused. They resume by themselves when you're back."),
    };
    let app: &App = cx;
    let local: Vec<(String, String)> = crate::agents::AgentStore::read_global(app)
        .sessions()
        .iter()
        .filter_map(|session| {
            let session = session.read(app);
            let (current, models) = session.models();
            let provider = models.iter().find(|info| Some(&info.id) == current.as_ref()).and_then(|info| info.provider.clone())?;
            (session.is_working() && session.approvals().next().is_none() && crate::ai::is_local_provider(&provider))
                .then(|| (session.title().to_string(), crate::ai::ui::name_of(&crate::ai::ui::provider_names(), &provider)))
        })
        .collect();
    let mut lines = v_flex().w_full().gap(px(5.)).child(kept(
        IconName::Check,
        14.,
        t.green,
        if paused == 1 { "Its work so far is kept".into() } else { "All their work so far is kept".into() },
        t,
    ));
    for (task, provider) in local {
        lines =
            lines.child(kept(IconName::Bot, 19., t.text_secondary, format!("{task} keeps going: it uses {provider} on this computer"), t));
    }
    frame(Tone::Grey, IconName::WifiOff, 15., "You're offline".into(), None, headline, t).child(lines)
}

/// "IDA isn't responding": restart its server, or go on without it.
fn tool(session: &Entity<AgentSession>, approval: &Approval, facts: &HashMap<String, String>, t: &Tokens) -> Div {
    let server = facts.get("server").cloned().unwrap_or_default();
    let who = facts.get("who").cloned().filter(|who| !who.is_empty());
    let since = facts.get("since").and_then(|since| since.parse().ok());
    let ago = minutes_since(since)
        .map_or_else(String::new, |mins| if mins == "just now" { " just now.".to_owned() } else { format!(" {mins} ago.") });
    let said = Pause::of(approval).said;
    let id = approval.id.clone();
    let restart = approval.options.iter().find(|option| &*option.id == "restart").map(|option| option.label.clone()).unwrap_or_default();
    let title = dove_agent::mcp::server_title(&server);
    let log_server: Arc<str> = server.into();
    frame(Tone::Red, IconName::LayoutGrid, 15., format!("{title} isn't responding"), who.clone(), format!("{}{ago}", approval.title), t)
        .child(code(said, t))
        .child(
            // Its answers wrap under See its log when the column is narrow.
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(6.))
                .child(Btn::new("trouble-tool-log", "See its log").on_click(move |_, window, cx| see_log(log_server.clone(), window, cx)))
                .child(answer("trouble-tool", "Skip the tool", false, session, &id, "skip".into(), None))
                .child(answer("trouble-tool", restart, true, session, &id, "restart".into(), None)),
        )
        .child(note(format!("Skip lets {} try without {title}. It will say if it can't.", who.as_deref().unwrap_or("it")), t))
}

/// See its log: what the server last wrote to stderr, opened as a file in the
/// editor (as the Outline's Show log does for a language server).
fn see_log(server: Arc<str>, window: &mut Window, cx: &mut App) {
    let Some(workspace) = crate::pages::flows::workspace(cx) else { return };
    let lines = dove_agents::native::mcp_log(&server).unwrap_or_default();
    let dir = dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("server-logs");
    let path = dir.join(format!("{server}.log"));
    let text = if lines.is_empty() { format!("{server} wrote nothing to its log.\n") } else { lines.join("\n") + "\n" };
    if let Err(err) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, text)) {
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Couldn't write the log: {err}"));
        return;
    }
    window.defer(cx, move |window, cx| workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx)));
}

/// "Looks stuck": a hint, a few more tries, or stop.
fn stuck(
    session: &Entity<AgentSession>,
    approval: &Approval,
    facts: &HashMap<String, String>,
    window: &mut Window,
    cx: &mut App,
    t: &Tokens,
) -> Div {
    let hint = window.use_keyed_state(SharedString::from(format!("trouble-hint-{}", approval.id)), cx, |window, cx| {
        InputState::new(window, cx).placeholder("What it's missing")
    });
    let focused = hint.read(cx).focus_handle(cx).is_focused(window);
    let id = approval.id.clone();
    let more = approval.options.iter().find(|option| &*option.id == "more").map(|option| option.label.clone()).unwrap_or_default();
    let send = {
        let (session, id, hint) = (session.clone(), id.clone(), hint.clone());
        Btn::new("trouble-stuck-hint", "Send hint").primary().on_click(move |_, window, cx| {
            let text = hint.read(cx).value().trim().to_owned();
            if text.is_empty() {
                hint.read(cx).focus_handle(cx).focus(window, cx);
                return;
            }
            respond(&session, &id, "hint", Some(&text), cx);
        })
    };
    frame(Tone::Yellow, IconName::RefreshCw, 15., "Looks stuck".into(), facts.get("who").cloned(), approval.title.clone(), t)
        .child(code(Pause::of(approval).said, t))
        .child(
            v_flex().w_full().gap(px(5.)).child(div().text_size(px(11.5)).text_color(t.text_secondary).child("Give it a hint")).child(
                h_flex()
                    .w_full()
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(if focused { t.blue } else { t.border_default })
                    .child(Input::new(&hint).appearance(false).px_0().py_0().text_size(px(12.5))),
            ),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(answer("trouble-stuck", "Stop", false, session, &id, "stop".into(), None))
                .child(div().flex_1())
                .child(answer("trouble-stuck", more, false, session, &id, "more".into(), None))
                .child(send),
        )
}

/// "In 5 h", "in 40 min": until midnight here.
fn until_midnight() -> String {
    let now = chrono::Local::now();
    let midnight = (now.date_naive() + chrono::Days::new(1)).and_hms_opt(0, 0, 0).unwrap_or_default();
    let mins = (midnight - now.naive_local()).num_minutes().max(1);
    if mins >= 60 { format!("in {} h", (mins + 30) / 60) } else { format!("in {mins} min") }
}

/// The board's banner when today's limit is reached (sheet 151912): the
/// tasks it paused, Change limit and Allow $5 more today.
pub fn today_banner(limit: f64, held: &[Entity<AgentSession>], cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let more = crate::spending::daily_setting().unwrap_or(limit);
    let n = held.len();
    let paused = match n {
        0 => "Tasks pause with their work kept.".to_owned(),
        1 => "1 task is paused with its work kept.".to_owned(),
        n => format!("{n} tasks are paused with their work kept."),
    };
    let shown = 3;
    let chips: Vec<Stateful<Div>> = held
        .iter()
        .take(shown)
        .enumerate()
        .map(|(ix, session)| {
            let title = session.read(cx).title();
            let session = session.clone();
            h_flex()
                .id(("today-paused", ix))
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .py(px(8.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_subtle)
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .child(Icon::new(IconName::Pause).flex_none().size(px(14.)).text_color(t.yellow))
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(title))
                .on_click(move |_, window, cx| super::open_task(session.clone(), window, cx))
        })
        .collect();
    v_flex()
        .w_full()
        .flex_none()
        .gap(px(12.))
        .px(px(16.))
        .pt(px(12.))
        .child(
            h_flex()
                .w_full()
                .gap(px(10.))
                .py(px(10.))
                .pl(px(14.))
                .pr(px(10.))
                .rounded(px(9.))
                .bg(with_alpha(t.yellow, 0x14))
                .border_1()
                .border_color(with_alpha(t.yellow, 0x59))
                .child(Icon::new(IconName::Wallet).flex_none().size(px(15.)).text_color(t.yellow))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(format!("You've used your {} for today.", dollars(limit))),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(t.text_secondary)
                                .child(format!("{paused} Your limit resets at midnight, {}.", until_midnight())),
                        ),
                )
                .child(Btn::new("today-change-limit", "Change limit").on_click(|_, window, cx| crate::spending::page::open(window, cx)))
                .child(
                    Btn::new("today-allow-more", format!("Allow {} more today", dollars(more)))
                        .primary()
                        .on_click(|_, _, cx| crate::spending::raise_for_today(cx)),
                ),
        )
        .when(n > 0, |this| {
            this.child(h_flex().w_full().gap(px(8.)).children(chips).when(n > shown, |this| {
                this.child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(format!("+{} more", n - shown)))
            }))
        })
        .child(note("Tasks that use only local models (Ollama) keep running; they cost nothing.".into(), &t))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_card_s_facts_are_its_detail_s_last_line() {
        let approval = Approval {
            id: "Reverser-pause-wait-2".into(),
            title: "Anthropic is busy and asked Dove to slow down.".into(),
            detail: Some("waiting on Anthropic\n429 · slow down\nkind=wait;who=Reverser;try=2;of=5".into()),
            tool: None,
            options: Vec::new(),
            request: None,
            expires_at: None,
        };
        let facts = facts(&approval);
        assert_eq!((facts["kind"].as_str(), facts["who"].as_str(), facts["try"].as_str()), ("wait", "Reverser", "2"));
        assert!(waits_by_itself(&approval.id) && !waits_by_itself("Reverser-pause-3"));
        assert!(is_budget("flow-budget-run-1-0193") && !is_budget("flow-task-budget-1"));
        assert_eq!(tokens_short(240_000), "240K");
        assert_eq!(money("0.60"), "$0.60");
    }
}
