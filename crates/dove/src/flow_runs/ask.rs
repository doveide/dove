//! "The flow asks you" (frame 150201, sheet 150820): an Ask me node of a
//! running flow waits for you. The task's column shows the question with
//! what it asks about (the input it shows, what else came with it), and
//! Approve, Change… (send one step back with a note, which runs it again
//! and then asks again) or Stop (asked once: what was done is kept). A
//! node set up for choices shows them ("Use A"), one set up for words takes
//! a typed answer with the flow's suggestions. Past its wait it says it
//! stopped waiting, and an answer still resumes it. The board's card shows
//! the question in short with Change and Approve.
//!
//! The approval's id starts with `flow-ask-` (the runtime's
//! `flow::control::ask_me_first`); what it shows and who can redo their
//! work come from the run's record (`Ev::AskedYou`).

use std::sync::Arc;

use dove_agents::{Approval, ask_reply};
use dove_flow::{
    AskAnswers,
    runs::{self, Ev, RunRecord, Shown},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{model_name, node_hue};
use crate::{
    agents::AgentSession,
    kit::{Btn, dot},
    theme::{Tokens, tokens, with_alpha},
};

/// What an Ask me approval's id starts with.
pub const ASK_ID: &str = "flow-ask-";

pub fn is_ask(id: &str) -> bool {
    id.starts_with(ASK_ID)
}

/// The run id inside an Ask me approval's id (`flow-ask-<run>-<uuid>`).
pub fn run_of(id: &str) -> Option<&str> {
    let rest = id.strip_prefix(ASK_ID)?;
    // Both are uuids (36 characters, with dashes).
    (rest.len() > 37).then(|| &rest[..rest.len() - 37])
}

/// An Ask me question as the record keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct AskInfo {
    pub node: String,
    pub question: String,
    pub shows: Vec<Shown>,
    pub back_to: Vec<String>,
    pub next: Option<String>,
    pub answers: AskAnswers,
    pub choices: Vec<String>,
    /// When it was asked (ms into the run) and the run's start (Unix ms).
    pub at: u64,
    pub started_at: i64,
    /// It stopped waiting ("no answer in 1 hour"), and how long it was set to wait.
    pub timed_out: Option<String>,
    pub wait_mins: Option<u32>,
}

/// The question `approval_id` asks, from `run`'s record.
pub fn info(run: &RunRecord, approval_id: &str) -> Option<AskInfo> {
    let (ix, stamped) = run
        .events
        .iter()
        .enumerate()
        .find(|(_, stamped)| matches!(&stamped.ev, Ev::AskedYou { approval, .. } if approval == approval_id))?;
    let Ev::AskedYou { node, question, shows, back_to, next, answers, choices, wait_mins, .. } = &stamped.ev else { return None };
    let timed_out = run.events[ix..].iter().find_map(|later| match &later.ev {
        Ev::Paused { node: at, reason, .. } if at == node => Some(reason.clone()),
        _ => None,
    });
    Some(AskInfo {
        node: node.clone(),
        question: question.clone(),
        shows: shows.clone(),
        back_to: back_to.clone(),
        next: next.clone(),
        answers: *answers,
        choices: choices.clone(),
        at: stamped.t,
        started_at: run.head.started_at,
        timed_out,
        wait_mins: *wait_mins,
    })
}

/// "waiting 4 min", "just now".
pub fn waiting(since_ms: i64, now_ms: i64) -> String {
    let mins = (now_ms - since_ms).max(0) / 60_000;
    match mins {
        0 => "just now".into(),
        m if m < 60 => format!("waiting {m} min"),
        m => format!("waiting {} h", m / 60),
    }
}

/// The first `max` paragraphs of a shown input and whether more follow.
pub fn preview(text: &str, max: usize) -> (Vec<String>, bool) {
    let paragraphs: Vec<String> =
        text.split("\n\n").map(|p| p.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|p| !p.is_empty()).collect();
    let more = paragraphs.len() > max;
    (paragraphs.into_iter().take(max).collect(), more)
}

/// "Asks you: is Reverser's explanation right before DeepSeek rewrites it?"
pub fn short_question(question: &str) -> String {
    let mut chars = question.trim().chars();
    let lowered: String = match chars.next() {
        Some(first) if chars.clone().next().is_some_and(char::is_lowercase) => first.to_lowercase().chain(chars).collect(),
        Some(first) => std::iter::once(first).chain(chars).collect(),
        None => String::new(),
    };
    format!("Asks you: {lowered}")
}

/// The card's state while you answer: Change…'s note and step, the stop
/// question, a typed answer, Show all.
pub struct AskUi {
    pub note: Entity<TextareaState>,
    pub typed: Entity<InputState>,
    pub changing: bool,
    pub stopping: bool,
    pub show_all: bool,
    /// The step Change… sends back to (`None`: the one the shown input came from).
    pub target: Option<String>,
    pub picked: Option<usize>,
}

impl AskUi {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            note: cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6)),
            typed: cx.new(|cx| InputState::new(window, cx)),
            changing: false,
            stopping: false,
            show_all: false,
            target: None,
            picked: None,
        }
    }
}

/// Questions the board's Change opened the task for: their card opens on Change….
#[derive(Default)]
struct WantsChange(std::collections::HashSet<Arc<str>>);

impl Global for WantsChange {}

/// The card's state for `approval`, kept while it is drawn.
pub fn ui(approval: &str, window: &mut Window, cx: &mut App) -> Entity<AskUi> {
    window.use_keyed_state(SharedString::from(format!("flow-ask-ui-{approval}")), cx, AskUi::new)
}

/// Answer `approval` of `session` with `option` (and typed text).
fn respond(session: &Entity<AgentSession>, approval: &Arc<str>, picked: &str, typed: Option<&str>, cx: &mut App) {
    let reply = ask_reply(&[picked], typed);
    let approval = approval.clone();
    session.update(cx, |session, cx| session.respond(approval, reply, cx));
}

/// The step names of `run`: node path → title.
fn name(run: &RunRecord, node: &str) -> String {
    run.name(&run.names(), node)
}

/// The full card in a task's column (150201's right column).
pub fn card(session: &Entity<AgentSession>, approval: &Approval, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let run_id = run_of(&approval.id)?;
    let run = super::record(run_id, cx)?;
    let info = info(&run, &approval.id)?;
    let t = tokens(cx);
    let ui = ui(&approval.id, window, cx);
    if cx.try_global::<WantsChange>().is_some_and(|wants| wants.0.contains(&approval.id)) {
        cx.global_mut::<WantsChange>().0.remove(&approval.id);
        let note = ui.read(cx).note.clone();
        ui.update(cx, |ui, _| ui.changing = true);
        note.update(cx, |note, cx| note.focus(window, cx));
    }
    let flow = run.flow();
    let now = chrono::Utc::now().timestamp_millis();
    let asked_at = info.started_at + info.at as i64;
    let id: Arc<str> = approval.id.clone();
    let state = ui.read(cx);
    let (changing, stopping, show_all, picked) = (state.changing, state.stopping, state.show_all, state.picked);
    let target = state.target.clone().or_else(|| default_target(&info));

    // A question with choices or words to type keeps its own controls once
    // it timed out: Answer and resume would only approve.
    if let Some(why) = &info.timed_out
        && matches!(info.answers, AskAnswers::ApproveChange)
    {
        return Some(timed_out_card(session, &id, &info, why, &t).into_any_element());
    }

    let mut body = v_flex()
        .w_full()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(with_alpha(t.yellow, 0x0d))
        .border_1()
        .border_color(with_alpha(t.yellow, 0x66))
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(Icon::new(IconName::Eye).size(px(15.)).text_color(t.yellow))
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.yellow).child("The flow asks you"))
                .child(div().flex_1())
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(waiting(asked_at, now))),
        )
        .child(
            div()
                .w_full()
                .text_size(px(14.))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(info.question.clone()),
        );

    if changing {
        return Some(match change_form(session, &id, &ui, &run, &info, target, &t, cx) {
            Some(form) => body.child(form).into_any_element(),
            None => body.into_any_element(),
        });
    }

    // What it asks about: one input in full (Choices: each answer side by side).
    match info.answers {
        AskAnswers::Choices if info.shows.len() >= 2 => {
            let row = h_flex().w_full().gap(px(8.)).items_start().children(
                info.shows.iter().enumerate().take(info.choices.len().max(2)).map(|(ix, shown)| {
                    let selected = picked == Some(ix);
                    let ui = ui.clone();
                    let from = shown.from.as_deref().map(|node| {
                        (
                            name(&run, node),
                            super::find(flow.as_ref(), node).and_then(|node| node.kind.agent()).map(|agent| model_name(&agent.model)),
                        )
                    });
                    v_flex()
                        .id(("ask-answer", ix))
                        .flex_1()
                        .min_w_0()
                        .gap(px(5.))
                        .p(px(9.))
                        .rounded(px(8.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(if selected { t.blue } else { t.border_subtle })
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            ui.update(cx, |ui, cx| {
                                ui.picked = Some(ix);
                                cx.notify();
                            })
                        })
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .child(dot(t.blue).size(px(6.)))
                                .child(div().text_size(px(11.5)).text_color(t.text).child(shown.port.clone()))
                                .child(div().flex_1())
                                .children(
                                    from.and_then(|(_, model)| model)
                                        .map(|model| div().text_size(px(11.)).text_color(t.text_muted).child(model)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(t.text_secondary)
                                .child(runs::excerpt(&shown.text, 160)),
                        )
                }),
            );
            body = body.child(row);
        }
        _ => {
            if let Some(shown) = info.shows.first() {
                body = body.child(shown_box(&ui, &run, shown, show_all, flow.as_ref(), &t));
            }
            let also: Vec<&Shown> = info.shows.iter().skip(1).collect();
            if !also.is_empty() {
                body = body.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Also attached"))
                        .children(also.into_iter().map(|shown| {
                            h_flex()
                                .gap(px(4.))
                                .py(px(1.))
                                .pl(px(5.))
                                .pr(px(6.))
                                .rounded(px(4.))
                                .bg(t.surface_subtle)
                                .child(dot(t.flow.pin_text).size(px(6.)))
                                .child(div().text_size(px(11.)).text_color(t.text).child(format!(
                                    "{} · {}",
                                    shown.port,
                                    runs::lines(&shown.text)
                                )))
                        })),
                );
            }
        }
    }

    if info.answers == AskAnswers::Typed {
        let typed = ui.read(cx).typed.clone();
        body = body.child(
            div()
                .w_full()
                .h(px(30.))
                .px(px(8.))
                .rounded(px(6.))
                .bg(t.input_bg)
                .border_1()
                .border_color(t.blue)
                .flex()
                .items_center()
                .child(Input::new(&typed).appearance(false).px_0().py_0().text_size(px(12.))),
        );
        if !info.choices.is_empty() {
            body = body.child(h_flex().w_full().flex_wrap().gap(px(6.)).children(info.choices.iter().enumerate().map(|(ix, choice)| {
                let (typed, choice) = (typed.clone(), choice.clone());
                div()
                    .id(("ask-suggestion", ix))
                    .px(px(5.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(t.surface_subtle)
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .font_family(crate::theme::MONO_FONT)
                    .text_color(t.text_secondary)
                    .child(choice.clone())
                    .on_click(move |_, window, cx| typed.update(cx, |input, cx| input.set_value(choice.clone(), window, cx)))
            })));
        }
    }

    let actions = if stopping {
        stop_confirm(session, &id, &run, &info, &ui, &t).into_any_element()
    } else {
        let stop = {
            let ui = ui.clone();
            Btn::new("ask-stop", "Stop").tall().on_click(move |_, _, cx| {
                ui.update(cx, |ui, cx| {
                    ui.stopping = true;
                    cx.notify();
                })
            })
        };
        let row = h_flex().w_full().gap(px(6.)).child(stop).child(div().flex_1());
        match info.answers {
            AskAnswers::ApproveChange => {
                let change = {
                    let ui = ui.clone();
                    Btn::new("ask-change", "Change…").tall().on_click(move |_, window, cx| {
                        ui.update(cx, |ui, cx| {
                            ui.changing = true;
                            ui.note.update(cx, |note, cx| note.focus(window, cx));
                            cx.notify();
                        })
                    })
                };
                let (session, id) = (session.clone(), id.clone());
                row.child(change).child(
                    Btn::new("ask-approve", "Approve")
                        .primary()
                        .tall()
                        .on_click(move |_, _, cx| respond(&session, &id, "approve", None, cx)),
                )
            }
            AskAnswers::Choices => {
                let neither = {
                    let ui = ui.clone();
                    Btn::new("ask-neither", "Neither…").tall().on_click(move |_, window, cx| {
                        ui.update(cx, |ui, cx| {
                            ui.changing = true;
                            ui.note.update(cx, |note, cx| note.focus(window, cx));
                            cx.notify();
                        })
                    })
                };
                let count = info.choices.len();
                let picked = picked.unwrap_or(0);
                row.child(neither).children(info.choices.iter().enumerate().rev().map(|(ix, choice)| {
                    let (session, id) = (session.clone(), id.clone());
                    Btn::new(("ask-choice", ix), choice.clone())
                        .tall()
                        .when(ix == picked || (count == 1), Btn::primary)
                        .on_click(move |_, _, cx| respond(&session, &id, &format!("choice:{ix}"), None, cx))
                }))
            }
            AskAnswers::Typed => {
                let (session, id, typed) = (session.clone(), id.clone(), ui.read(cx).typed.clone());
                row.child(Btn::new("ask-answer", "Answer").primary().tall().on_click(move |_, _, cx| {
                    let text = typed.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        respond(&session, &id, "typed", Some(&text), cx);
                    }
                }))
            }
        }
        .into_any_element()
    };
    body = body.child(actions);
    if !stopping && info.answers == AskAnswers::ApproveChange {
        let next = info.next.as_deref().map(|node| name(&run, node));
        let line = match next {
            Some(next) => format!("Approve: {next} starts next. Nothing runs or costs money while this waits."),
            None => "Approve: the flow goes on. Nothing runs or costs money while this waits.".to_owned(),
        };
        body = body.child(div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(line));
    }
    Some(body.into_any_element())
}

/// The step Change… sends back to unless you pick another: the one the
/// shown input came from, else the last that ran.
fn default_target(info: &AskInfo) -> Option<String> {
    info.shows
        .iter()
        .find_map(|shown| shown.from.clone().filter(|from| info.back_to.contains(from)))
        .or_else(|| info.back_to.last().cloned())
}

/// What a shown input's step calls it ("explanation"), else the pin it came
/// in on.
pub(super) fn shown_name(shown: &Shown, flow: Option<&dove_flow::Flow>) -> String {
    shown
        .from
        .as_deref()
        .and_then(|node| super::find(flow, node))
        .and_then(|node| node.kind.agent())
        .and_then(|agent| agent.returns.as_ref())
        .map(|returns| returns.name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| shown.port.clone())
}

/// The input an Ask me node shows, its first paragraphs (Show all: every one).
fn shown_box(ui: &Entity<AskUi>, run: &RunRecord, shown: &Shown, show_all: bool, flow: Option<&dove_flow::Flow>, t: &Tokens) -> Div {
    let from = shown.from.as_deref().map(|node| {
        let model = super::find(flow, node)
            .and_then(|node| node.kind.agent())
            .map(|agent| model_name(&agent.model))
            .filter(|model| !model.is_empty());
        let who = name(run, node);
        (
            node_hue(flow, node, t),
            match model {
                Some(model) => format!("from {who} · {model}"),
                None => format!("from {who}"),
            },
        )
    });
    let label = shown_name(shown, flow);
    let (paragraphs, more) = if show_all { (preview(&shown.text, usize::MAX).0, false) } else { preview(&shown.text, 3) };
    let ui = ui.clone();
    v_flex()
        .w_full()
        .gap(px(6.))
        .py(px(9.))
        .px(px(10.))
        .rounded(px(8.))
        .bg(t.input_bg)
        .border_1()
        .border_color(t.border_subtle)
        .child(
            h_flex()
                .gap(px(6.))
                .child(dot(from.as_ref().map_or(t.text_muted, |(hue, _)| *hue)).size(px(7.)))
                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.flow.pin_text).child(label))
                .children(from.map(|(_, line)| div().text_size(px(11.)).text_color(t.text_muted).child(line))),
        )
        .children(
            paragraphs
                .into_iter()
                .map(|paragraph| div().w_full().text_size(px(12.)).line_height(px(17.)).text_color(t.text).child(paragraph)),
        )
        .when(more, |this| {
            this.child(
                div()
                    .id("ask-show-all")
                    .text_size(px(11.5))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .child(format!("Show all · {}", runs::lines(&shown.text)))
                    .on_click(move |_, _, cx| {
                        ui.update(cx, |ui, cx| {
                            ui.show_all = true;
                            cx.notify();
                        })
                    }),
            )
        })
}

/// Change…: what's off, which step redoes its work and what that costs.
#[allow(clippy::too_many_arguments)] // why: one card's parts, all needed to draw it
fn change_form(
    session: &Entity<AgentSession>,
    id: &Arc<str>,
    ui: &Entity<AskUi>,
    run: &RunRecord,
    info: &AskInfo,
    target: Option<String>,
    t: &Tokens,
    cx: &App,
) -> Option<Div> {
    let note = ui.read(cx).note.clone();
    let flow = run.flow();
    let target_name = target.as_deref().map(|node| name(run, node)).unwrap_or_else(|| "the last step".into());
    let cost = target
        .as_deref()
        .and_then(|node| run.steps().into_iter().find(|step| step.node == node))
        .map(|step| step.cost)
        .filter(|cost| *cost > 0.);
    let cycle = {
        let (ui, back_to, target) = (ui.clone(), info.back_to.clone(), target.clone());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if back_to.is_empty() {
                return;
            }
            let at =
                target.as_ref().and_then(|target| back_to.iter().position(|node| node == target)).map_or(0, |at| (at + 1) % back_to.len());
            let next = back_to[at].clone();
            ui.update(cx, |ui, cx| {
                ui.target = Some(next);
                cx.notify();
            });
        }
    };
    let send = {
        let (session, id, note, target) = (session.clone(), id.clone(), note.clone(), target.clone());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let text = note.read(cx).value().to_string();
            let picked = match &target {
                Some(node) => format!("change:{node}"),
                None => "change".to_owned(),
            };
            respond(&session, &id, &picked, Some(&text), cx);
        }
    };
    let cancel = {
        let ui = ui.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            ui.update(cx, |ui, cx| {
                ui.changing = false;
                cx.notify();
            })
        }
    };
    let hue = target.as_deref().map_or(t.text_muted, |node| node_hue(flow.as_ref(), node, t));
    Some(
        v_flex()
            .w_full()
            .gap(px(8.))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("What's off?"))
            .child(
                div()
                    .w_full()
                    .min_h(px(44.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.blue)
                    .child(Textarea::new(&note).appearance(false).xsmall().text_size(px(12.)).line_height(px(17.))),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Send back to"))
                    .child(
                        h_flex()
                            .id("ask-send-back-to")
                            .gap(px(6.))
                            .py(px(3.))
                            .pl(px(8.))
                            .pr(px(6.))
                            .rounded(px(6.))
                            .bg(t.surface_subtle)
                            .border_1()
                            .border_color(t.border_default)
                            .cursor_pointer()
                            .on_click(cycle)
                            .child(dot(hue).size(px(6.)))
                            .child(div().text_size(px(12.)).text_color(t.text).child(target_name.clone()))
                            .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted)),
                    )
                    .child(div().flex_1())
                    .children(
                        cost.map(|cost| div().text_size(px(11.5)).text_color(t.text_muted).child(format!("about {}", runs::money(cost)))),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(div().flex_1())
                    .child(Btn::new("ask-cancel-change", "Cancel").tall().on_click(cancel))
                    .child(Btn::new("ask-send-back", "Send back").primary().tall().on_click(send)),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .text_color(t.text_muted)
                    .child(format!("{target_name} gets its earlier work plus your note, then the flow asks you again.")),
            ),
    )
}

/// Stop: asked once. What was done so far stays in the task.
fn stop_confirm(session: &Entity<AgentSession>, id: &Arc<str>, run: &RunRecord, info: &AskInfo, ui: &Entity<AskUi>, t: &Tokens) -> Div {
    let done: Vec<String> = run
        .steps()
        .into_iter()
        .filter(|step| step.mark == runs::Mark::Done && step.kind == runs::StepKind::Agent)
        .map(|step| format!("{}'s", step.name))
        .collect();
    let kept = match done.as_slice() {
        [] => "What was done so far stays in the task.".to_owned(),
        [one] => format!("{one} work stays in the task, so you can pick it up later."),
        many => format!(
            "{} and {} work stays in the task, so you can pick it up later.",
            many[..many.len() - 1].join(", "),
            many[many.len() - 1]
        ),
    };
    let next = info.next.as_deref().map(|node| format!(" {} won't start.", name(run, node))).unwrap_or_default();
    let keep = {
        let ui = ui.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            ui.update(cx, |ui, cx| {
                ui.stopping = false;
                cx.notify();
            })
        }
    };
    let (session, id) = (session.clone(), id.clone());
    v_flex()
        .w_full()
        .gap(px(8.))
        .p(px(10.))
        .rounded(px(8.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_subtle)
        .shadow(vec![t.drop_shadow(8., 24., 0x80)])
        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Stop this run?"))
        .child(div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_secondary).child(format!("{kept}{next}")))
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(div().flex_1())
                .child(Btn::new("ask-keep-waiting", "Keep waiting").tall().on_click(keep))
                .child(
                    Btn::new("ask-stop-run", "Stop").primary().tall().on_click(move |_, _, cx| respond(&session, &id, "decline", None, cx)),
                ),
        )
}

/// "Stopped: no answer in 1 hour": nothing was lost; answer and it resumes.
fn timed_out_card(session: &Entity<AgentSession>, id: &Arc<str>, info: &AskInfo, why: &str, t: &Tokens) -> Div {
    let wait = info.wait_mins.map_or_else(
        || "a while".to_owned(),
        |mins| match mins {
            60 => "an hour".to_owned(),
            1 => "a minute".to_owned(),
            mins if mins % 60 == 0 => format!("{} hours", mins / 60),
            mins => format!("{mins} minutes"),
        },
    );
    let (session, id, node) = (session.clone(), id.clone(), info.node.clone());
    let approve = {
        let (session, id) = (session.clone(), id.clone());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| respond(&session, &id, "approve", None, cx)
    };
    let _ = node;
    v_flex()
        .w_full()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .child(
            h_flex()
                .gap(px(6.))
                .child(Icon::new(IconName::Clock).size(px(14.)).text_color(t.text_secondary))
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("Stopped: {why}"))),
        )
        .child(
            div()
                .w_full()
                .text_size(px(13.5))
                .line_height(px(19.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(info.question.clone()),
        )
        .child(
            div()
                .w_full()
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(t.text_secondary)
                .child(format!("This Ask me node is set to stop after {wait}. Nothing was lost and nothing ran while it waited.")),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(Btn::new("ask-change-wait", "Change the wait").tall().on_click({
                    let session = session.clone();
                    move |_, window, cx| {
                        if let Some(flow) = session.read(cx).flow() {
                            super::open_flow(dove_flow::FlowId::new(flow.id.to_string()), flow.flow.as_deref().cloned(), window, cx);
                        }
                    }
                }))
                .child(div().flex_1())
                .child(Btn::new("ask-answer-resume", "Answer and resume").primary().tall().on_click(approve)),
        )
}

/// Strips folded to their one line (by approval id).
#[derive(Default)]
struct Folded(std::collections::HashSet<Arc<str>>);

impl Global for Folded {}

/// "Answering from the Code tab" (sheet 150820): at the top of the Agents
/// panel, whatever task is open there, a flow's question from another
/// task, with Open task, Change… and Approve. The arrow folds it to one line.
pub fn panel_strip(open: Option<&Entity<AgentSession>>, cx: &mut App) -> Option<AnyElement> {
    let (session, approval) =
        crate::agents::AgentStore::read_global(cx).sessions().iter().filter(|session| open != Some(*session)).find_map(|session| {
            session.read(cx).approvals().find(|approval| is_ask(&approval.id)).map(|approval| (session.clone(), approval.clone()))
        })?;
    let run = super::record(run_of(&approval.id)?, cx)?;
    let info = info(&run, &approval.id)?;
    let t = tokens(cx);
    let id = approval.id.clone();
    let folded = cx.try_global::<Folded>().is_some_and(|folded| folded.0.contains(&id));
    let task = session.read(cx).title();
    let fold = {
        let id = id.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let folded = &mut cx.default_global::<Folded>().0;
            if !folded.remove(&id) {
                folded.insert(id.clone());
            }
            cx.refresh_windows();
        }
    };
    let head = h_flex()
        .id("panel-ask-head")
        .w_full()
        .gap(px(6.))
        .cursor_pointer()
        .on_click(fold)
        .child(dot(t.yellow).size(px(6.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(format!("{task} asks you")),
        )
        .child(Icon::new(if folded { IconName::ChevronDown } else { IconName::ChevronUp }).size(px(11.)).text_color(t.text_muted));
    let mut strip = v_flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .pt(px(10.))
        .px(px(12.))
        .pb(px(if folded { 10. } else { 12. }))
        .bg(with_alpha(t.yellow, 0x0d))
        .border_b_1()
        .border_color(t.border_subtle)
        .child(head);
    if folded {
        return Some(strip.into_any_element());
    }
    let shown = info.shows.first().map(|shown| {
        let text: String = shown.text.split_whitespace().collect::<Vec<_>>().join(" ");
        runs::excerpt(&text, 120)
    });
    let open_task = {
        let session = session.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| crate::panes::agents_panel::open_task(session.clone(), window, cx)
    };
    let change = {
        let (session, id) = (session.clone(), id.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.default_global::<WantsChange>().0.insert(id.clone());
            crate::panes::agents_panel::open_task(session.clone(), window, cx);
        }
    };
    let buttons =
        h_flex().w_full().gap(px(6.)).child(Btn::new("panel-ask-open", "Open task").on_click(open_task.clone())).child(div().flex_1());
    let buttons = match info.answers {
        AskAnswers::ApproveChange => {
            let (session, id) = (session.clone(), id.clone());
            buttons.child(Btn::new("panel-ask-change", "Change…").on_click(change)).child(
                Btn::new("panel-ask-approve", "Approve").primary().on_click(move |_, _, cx| respond(&session, &id, "approve", None, cx)),
            )
        }
        _ => buttons.child(Btn::new("panel-ask-answer", "Answer").primary().on_click(open_task)),
    };
    strip = strip
        .child(div().w_full().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(info.question.clone()))
        .children(
            shown.map(|shown| div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).line_clamp(2).child(shown)),
        )
        .child(buttons);
    Some(strip.into_any_element())
}

/// The board card's part (150201's first card): the question in short, the
/// run's spend and Change / Approve. Change opens the task with the note.
pub fn board_section(session: &Entity<AgentSession>, approval: &Approval, spent: f64, cx: &mut App) -> Option<AnyElement> {
    let run = super::record(run_of(&approval.id)?, cx)?;
    let info = info(&run, &approval.id)?;
    let t = tokens(cx);
    let id = approval.id.clone();
    let approve = {
        let (session, id) = (session.clone(), id.clone());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| respond(&session, &id, "approve", None, cx)
    };
    let change = {
        let (session, id) = (session.clone(), id.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.default_global::<WantsChange>().0.insert(id.clone());
            super::open_task(session.clone(), window, cx);
        }
    };
    let buttons = match info.answers {
        AskAnswers::ApproveChange => h_flex()
            .gap(px(6.))
            .child(Btn::new("card-ask-change", "Change").tall().on_click(change))
            .child(Btn::new("card-ask-approve", "Approve").primary().tall().on_click(approve)),
        // Choices or words: the task's card has them, not the Change form.
        _ => h_flex().gap(px(6.)).child(Btn::new("card-ask-open", "Answer").primary().tall().on_click({
            let session = session.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| super::open_task(session.clone(), window, cx)
        })),
    };
    Some(
        v_flex()
            .w_full()
            .gap(px(7.))
            .pt(px(9.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(h_flex().w_full().items_start().gap(px(6.)).child(div().mt(px(6.)).child(dot(t.yellow).size(px(6.)))).child(
                div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text).child(short_question(&info.question)),
            ))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{} so far", runs::money(spent))))
                    .child(div().flex_1())
                    .child(buttons),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn an_ask_names_its_run_and_reads_short() {
        let run = "0193a3b2-1111-7000-8000-000000000001";
        let id = format!("{ASK_ID}{run}-0193a3b2-2222-7000-8000-000000000002");
        assert_eq!(run_of(&id), Some(run));
        assert_eq!(run_of("flow-ask-x"), None);
        assert_eq!(short_question("Is Reverser's explanation right?"), "Asks you: is Reverser's explanation right?");
        assert_eq!(short_question("IDA output ok?"), "Asks you: IDA output ok?", "an acronym keeps its case");
        assert_eq!(waiting(0, 4 * 60_000 + 10), "waiting 4 min");
        let (shown, more) = preview("one\n\ntwo  words\n\nthree\n\nfour", 3);
        assert_eq!(shown, ["one", "two words", "three"]);
        assert!(more);
    }

    #[test]
    fn change_sends_back_to_the_step_the_answer_came_from() {
        let info = AskInfo {
            node: "ask".into(),
            question: "Right?".into(),
            shows: vec![Shown { port: "explanation".into(), from: Some("r".into()), text: "x".into() }],
            back_to: vec!["a".into(), "r".into()],
            next: Some("c".into()),
            answers: AskAnswers::ApproveChange,
            choices: Vec::new(),
            at: 0,
            started_at: 0,
            timed_out: None,
            wait_mins: None,
        };
        assert_eq!(default_target(&info).as_deref(), Some("r"));
        let from_nowhere = AskInfo { shows: Vec::new(), ..info };
        assert_eq!(default_target(&from_nowhere).as_deref(), Some("r"), "else the last step that ran");
    }
}
