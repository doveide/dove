//! Debugging (`debug` calls, Debug cards), cells "Debugging, every move it
//! makes" and "Debugging, paused at a breakpoint": each op is a step in
//! plain words ("Set a breakpoint gutter.rs:47", "Started dove-git tests",
//! "Paused at gutter.rs:47", "Read debounce = 150ms", "Stepped over 3
//! times", "Ended the session"); a stop opens to where it stopped, the
//! call stack and the locals, and the stop the session still waits at
//! shows that without opening, with "Open in Debug panel".

use std::time::SystemTime;

use dove_agents::{DebugCard, DebugState, Item, ToolCall, ToolCard};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Body, End, GroupLine, Kind, Object, Step, Tone, card, count, file_name, group_end, log::pill};
use crate::{
    kit::Control as _,
    panes::{agents_panel::task_view::TaskView, debug::driver::TAKEN_STATE as TAKEN},
    theme::with_alpha,
};

pub(super) const ID: &str = "debugger";

pub(super) struct Debugger;

impl Kind for Debugger {
    fn id(&self) -> &'static str {
        ID
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Debug(_))) || super::tool_is(call, "debug") || call.title.starts_with("debug ")
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let (op, subject) = op_of(call);
        let card = debug_card(call);
        let line = line_of(op, subject, card, step.end == End::Running);
        step.icon = line.icon;
        step.verb = line.verb.into();
        step.object = line.object;
        // An evaluation says what it read: "= 150ms".
        let value =
            (op == "eval" && matches!(step.end, End::Took(_))).then(|| value_of(&call.output)).flatten().map(|value| format!("= {value}"));
        step.detail = line.detail.or(value).map(SharedString::from);
        if let Some(badge) = line.badge {
            step.badge = Some(badge);
        }
        // You took the session over: the agent's call was turned away.
        if call.output.trim_start().starts_with(TAKEN) {
            step.end = End::Took(call.duration);
            step.badge = Some(super::Badge::pill("you took over", Tone::Quiet));
        }
        // A stop opens to where it stopped; the latest shows that by itself.
        let stopped = step.end != End::Running && card.is_some_and(|card| card.state == DebugState::Paused && !card.stack.is_empty());
        step.opens = stopped;
        step.shows_body = stopped;
        step
    }

    fn merge(&self, last: &mut Step, next: &Step) -> bool {
        merge_steps(last, next)
    }

    fn body(&self, call: &ToolCall, _: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let card = debug_card(call)?;
        let at = body.at;
        let source = body.view.source(at.from, cx)?;
        let (latest, paused_at) = {
            let session = source.read(cx);
            let items = session.items();
            let latest = items.iter().enumerate().rev().find_map(|(ix, item)| match item {
                Item::Tool(call) if self.claims(call) && call.card.is_some() => Some(ix),
                _ => None,
            });
            let paused_at = session.times().get(at.item).map(|time| *time + call.duration.unwrap_or_default());
            (latest == Some(at.item), paused_at)
        };
        // The latest stop shows by itself only while the session still
        // waits there for the agent; ended or taken over, it folds.
        let waits = latest && agent_paused(cx);
        if !waits && !body.view.open_steps.contains(&(at.from, at.item)) {
            return None;
        }
        if waits {
            // "Paused 42s ago" counts on; the card folds once it ends.
            body.view.redraw_in(std::time::Duration::from_secs(1), cx);
        }
        Some(stop_card(card, paused_at, body, cx))
    }

    fn group(&self, _: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        GroupLine {
            icon: IconName::Bug,
            verb: "Debugged".into(),
            object: Object::Note(count(steps.len(), "move", "moves").into()),
            counts: None,
            end: group_end(steps),
        }
    }

    fn tally(&self, calls: &[&ToolCall]) -> Option<String> {
        Some(format!("debugged {}", count(calls.len(), "move", "moves")))
    }
}

/// Whether a debug session waits, paused, for the agent driving it (not
/// one you took over or started yourself).
fn agent_paused(cx: &App) -> bool {
    crate::panes::debug::store::read(cx)
        .is_some_and(|store| store.live().is_some_and(|live| live.is_paused()) && store.driver().is_some_and(|driver| !driver.taken))
}

/// A `debug` call's op and what it is about, from its title (`debug break
/// src/gutter.rs:47`); ("", "") for a title that doesn't say.
fn op_of(call: &ToolCall) -> (&str, &str) {
    let Some(rest) = call.title.strip_prefix("debug ") else { return ("", "") };
    let rest = rest.lines().next().unwrap_or_default().trim();
    rest.split_once(' ').map_or((rest, ""), |(op, subject)| (op, subject.trim()))
}

fn debug_card(call: &ToolCall) -> Option<&DebugCard> {
    match &call.card {
        Some(ToolCard::Debug(card)) => Some(card),
        _ => None,
    }
}

/// A step's line, as its op and card say it.
#[derive(Debug, PartialEq)]
struct Line {
    icon: IconName,
    verb: &'static str,
    object: Object,
    detail: Option<String>,
    badge: Option<super::Badge>,
}

fn line(icon: IconName, verb: &'static str, object: Object) -> Line {
    Line { icon, verb, object, detail: None, badge: None }
}

/// What a `debug` op did, in words: `running` while it runs.
fn line_of(op: &str, subject: &str, card: Option<&DebugCard>, running: bool) -> Line {
    let pick = |now: &'static str, done: &'static str| if running { now } else { done };
    let place = || if subject.is_empty() { Object::Nothing } else { Object::Place(short_place(subject).into()) };
    match op {
        "break" => line(IconName::Bug, pick("Setting a breakpoint", "Set a breakpoint"), place()),
        "clear" if subject.is_empty() => line(IconName::Bug, pick("Clearing the breakpoints", "Cleared the breakpoints"), Object::Nothing),
        "clear" => line(IconName::Bug, pick("Clearing the breakpoint", "Cleared the breakpoint"), place()),
        "breakpoints" => line(IconName::Bug, pick("Listing the breakpoints", "Listed the breakpoints"), Object::Nothing),
        "exceptions" => line(IconName::Bug, pick("Setting the exceptions", "Set the exceptions"), Object::Nothing),
        "start" => {
            let program =
                card.map(|card| card.program.clone()).filter(|program| !program.is_empty()).unwrap_or_else(|| short_place(subject));
            let object = if program.is_empty() { Object::Nothing } else { Object::Code(program.into()) };
            let mut started = line(IconName::Play, pick("Starting", "Started"), object);
            if !running && let Some(card) = card.filter(|card| card.state == DebugState::Ended) {
                started.detail = Some(card.reason.clone());
            }
            started
        }
        "continue" | "wait" | "pause" if running => {
            let verb = match op {
                "continue" => "Running to the next stop",
                "wait" => "Waiting for a stop",
                _ => "Pausing",
            };
            line(if op == "pause" { IconName::Pause } else { IconName::Play }, verb, Object::Nothing)
        }
        "continue" | "wait" | "pause" => match card {
            Some(card) => stop_line(card),
            None => line(IconName::Play, if op == "pause" { "Paused" } else { "Ran on" }, Object::Nothing),
        },
        "step_over" | "step_in" | "step_out" => {
            let (icon, now, done) = match op {
                "step_over" => (IconName::ArrowRight, "Stepping over", "Stepped over"),
                "step_in" => (IconName::ArrowDown, "Stepping into", "Stepped into"),
                _ => (IconName::ArrowUp, "Stepping out", "Stepped out"),
            };
            let landed = card
                .and_then(|card| card.location.as_ref())
                .map_or(Object::Nothing, |place| Object::Place(place_label(&place.path, place.line).into()));
            line(icon, pick(now, done), if running { Object::Nothing } else { landed })
        }
        "eval" => line(
            IconName::Braces,
            pick("Reading", "Read"),
            if subject.is_empty() { Object::Nothing } else { Object::Code(subject.to_string().into()) },
        ),
        "vars" => line(IconName::Braces, pick("Reading the variables", "Read the variables"), Object::Nothing),
        "stack" => line(IconName::Braces, pick("Reading the call stack", "Read the call stack"), Object::Nothing),
        "threads" => line(IconName::Braces, pick("Listing the threads", "Listed the threads"), Object::Nothing),
        "output" => line(IconName::SquareTerminal, pick("Reading its output", "Read its output"), Object::Nothing),
        "stop" => line(IconName::CircleStop, pick("Ending the session", "Ended the session"), Object::Nothing),
        _ => match card {
            Some(card) if !running => stop_line(card),
            _ => line(IconName::Bug, pick("Debugging", "Debugged"), Object::Nothing),
        },
    }
}

/// Where a session that ran on ended up: "Paused at gutter.rs:47",
/// "Stopped at main.cpp:16" with what it threw, "Ended" and why.
fn stop_line(card: &DebugCard) -> Line {
    let at = card.location.as_ref().map_or(Object::Nothing, |place| Object::Place(place_label(&place.path, place.line).into()));
    match card.state {
        DebugState::Paused if card.exception => {
            let mut stopped = line(IconName::Pause, "Stopped at", at);
            stopped.badge = Some(super::Badge::pill("exception", Tone::Bad));
            stopped
        }
        DebugState::Paused => line(IconName::Pause, "Paused at", at),
        DebugState::Running | DebugState::Starting => line(IconName::Play, "Still running", Object::Nothing),
        DebugState::Ended if card.reason.starts_with(TAKEN) => line(IconName::CircleStop, "You took over the session", Object::Nothing),
        DebugState::Ended => {
            let mut ended = line(IconName::CircleStop, "Ran to the end", Object::Nothing);
            ended.detail = Some(card.reason.clone()).filter(|reason| !reason.is_empty());
            ended
        }
    }
}

/// The value an `eval` read, as its result's first line says it
/// ("150ms (Duration) {ref 12}" reads "150ms").
fn value_of(output: &str) -> Option<String> {
    let line = output.lines().next()?.trim();
    let line = line.rsplit_once(" {ref ").map_or(line, |(value, _)| value);
    let line = match line.rsplit_once(" (") {
        Some((value, kind)) if kind.ends_with(')') && !value.is_empty() => value,
        _ => line,
    };
    (!line.is_empty()).then(|| line.to_string())
}

/// `src/gutter.rs:47` as `gutter.rs:47`; a program's path as its name.
fn short_place(subject: &str) -> String {
    match subject.rsplit_once(':') {
        Some((path, line)) if !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()) && !path.is_empty() => {
            format!("{}:{line}", file_name(std::path::Path::new(path)))
        }
        _ => file_name(std::path::Path::new(subject)),
    }
}

fn place_label(path: &std::path::Path, line: u32) -> String {
    if line == 0 { file_name(path) } else { format!("{}:{line}", file_name(path)) }
}

/// The steps of one kind in a row fold into one: "Stepped over 3 times",
/// the time they took together.
fn merge_steps(last: &mut Step, next: &Step) -> bool {
    let kind_of = |verb: &str| verb.strip_prefix("Stepped ").or_else(|| verb.strip_prefix("Stepping ")).map(str::to_owned);
    let (Some(was), Some(now)) = (kind_of(&last.verb), kind_of(&next.verb)) else { return false };
    if was != now || last.end == End::Running || !matches!(next.end, End::Took(_) | End::Running) || !matches!(last.end, End::Took(_)) {
        return false;
    }
    let times = match &last.object {
        Object::Note(note) => note.strip_suffix(" times").and_then(|n| n.parse::<usize>().ok()).unwrap_or(1),
        _ => 1,
    } + 1;
    last.end = match (&last.end, &next.end) {
        (End::Took(Some(a)), End::Took(Some(b))) => End::Took(Some(*a + *b)),
        (End::Took(_), End::Took(_)) => End::Took(None),
        _ => next.end.clone(),
    };
    last.item = next.item;
    last.verb = next.verb.clone();
    last.object = Object::Note(format!("{times} times").into());
    last.opens = next.opens;
    last.shows_body = next.shows_body;
    true
}

/// "Breakpoint 1.1" (lldb) reads "Breakpoint 1 hit".
fn reason_label(reason: &str) -> String {
    if let Some(rest) = reason.strip_prefix("Breakpoint ").or_else(|| reason.strip_prefix("breakpoint "))
        && let Some(number) = rest.split('.').next().filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return format!("Breakpoint {number} hit");
    }
    if reason.eq_ignore_ascii_case("breakpoint") {
        return "Breakpoint hit".to_string();
    }
    reason.to_string()
}

/// The stop as a card (cell "Debugging, paused at a breakpoint"): the
/// program and that it is paused, why and where, the stack (the frame it
/// stopped in marked) and the locals, how long ago and "Open in Debug
/// panel".
fn stop_card(card: &DebugCard, paused_at: Option<SystemTime>, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let at = body.at;
    let mark = if card.exception { t.red } else { t.yellow };
    let (state, tone) = if card.exception { ("exception", Tone::Bad) } else { ("paused", Tone::Needs) };
    let mut inner = card::body().gap(px(4.));
    // Why it stopped, and where.
    let place = card.location.clone();
    inner = inner.child(
        h_flex()
            .w_full()
            .gap(px(7.))
            .h(px(18.))
            .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(mark))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.text)
                    .child(SharedString::from(reason_label(&card.reason))),
            )
            .children(place.map(|place| {
                let label = place_label(&place.path, place.line);
                card::link(at.id("debug-where"), label.clone(), t).font_family(t.mono_font.clone()).text_size(px(11.)).on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(place.path.clone(), place.line, window, cx)),
                )
            })),
    );
    if !card.stack.is_empty() {
        inner = inner.child(label("STACK", t));
        for (ix, frame) in card.stack.iter().enumerate() {
            let top = ix == 0;
            let row = h_flex()
                .id(at.id(&format!("debug-frame-{ix}")))
                .w_full()
                .h(px(22.))
                .px(px(4.))
                .gap(px(6.))
                .rounded(px(5.))
                .when(top, |this| this.bg(with_alpha(mark, 0x1f)))
                .child(
                    div()
                        .flex_none()
                        .w(px(13.))
                        .when(top, |this| this.child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(mark))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(if top { t.text } else { t.text_secondary })
                        .child(SharedString::from(frame.name.clone())),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.5))
                        .text_color(t.text_muted)
                        .child(SharedString::from(frame.place.clone())),
                );
            inner = inner.child(match frame.location.clone() {
                Some(place) => {
                    let hover = t.surface_hover;
                    row.control(accesskit::Role::Link, format!("Open {} at {}", frame.name, frame.place), t)
                        .cursor_pointer()
                        .when(!top, |this| this.hover(move |this| this.bg(hover)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_file_at(place.path.clone(), place.line, window, cx)
                        }))
                        .into_any_element()
                }
                None => row.into_any_element(),
            });
        }
    }
    if !card.locals.is_empty() {
        inner =
            inner.child(label("LOCALS", t)).child(v_flex().w_full().pl(px(23.)).gap(px(2.)).children(card.locals.iter().map(|local| {
                h_flex()
                    .w_full()
                    .h(px(18.))
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .child(
                        div().flex_none().w(px(126.)).truncate().text_color(t.text_secondary).child(SharedString::from(local.name.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if local.null { t.yellow } else { t.text })
                            .child(SharedString::from(local.value.clone())),
                    )
            })));
    }
    let ago = paused_at.and_then(|at| SystemTime::now().duration_since(at).ok()).map(|ago| format!("Paused {} ago", super::clock(ago)));
    let open = card::link(at.id("debug-open"), "Open in Debug panel →", t)
        .on_click(cx.listener(|_, _: &ClickEvent, window, cx| window.dispatch_action(Box::new(crate::panes::debug::ShowDebug), cx)));
    card::shell(t)
        .child(card::header(IconName::Bug, "Debugging", Some(card.program.clone().into()), Some(pill(state.into(), tone, t)), t))
        .child(inner)
        .child(card::footer(ago.map(SharedString::from), vec![open.into_any_element()], t))
        .into_any_element()
}

/// "STACK", "LOCALS".
fn label(text: &'static str, t: &crate::theme::Tokens) -> Div {
    div().pt(px(4.)).text_size(px(10.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(text)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::time::Duration;

    use super::*;

    fn step(verb: &str, end: End) -> Step {
        Step {
            item: 0,
            kind: ID,
            icon: IconName::ArrowRight,
            verb: verb.to_string().into(),
            object: Object::Nothing,
            detail: None,
            range: None,
            counts: None,
            badge: None,
            end,
            opens: false,
            shows_body: false,
            opened: None,
            time: None,
            guard_id: None,
        }
    }

    #[test]
    fn steps_of_one_kind_in_a_row_read_as_how_many() {
        let took = |ms| End::Took(Some(Duration::from_millis(ms)));
        let mut last = step("Stepped over", took(100));
        let mut next = step("Stepped over", took(200));
        next.item = 4;
        assert!(merge_steps(&mut last, &next));
        next.item = 5;
        assert!(merge_steps(&mut last, &next));
        assert_eq!((last.item, &last.object, &last.end), (5, &Object::Note("3 times".into()), &took(500)));
        // Into after over, a failed step, or anything else: lines of their own.
        assert!(!merge_steps(&mut last, &step("Stepped into", took(1))));
        assert!(!merge_steps(&mut last, &step("Stepped over", End::Failed(None))));
        assert!(!merge_steps(&mut step("Read", took(1)), &step("Read", took(1))));
        // One still stepping joins and spins.
        assert!(merge_steps(&mut last, &step("Stepping over", End::Running)));
        assert_eq!((last.verb.as_ref(), &last.object, &last.end), ("Stepping over", &Object::Note("4 times".into()), &End::Running));
        assert!(!merge_steps(&mut last, &step("Stepped over", took(1))), "nothing joins a step that runs");
    }

    #[test]
    fn evaluated_values_read_without_their_type_or_reference() {
        assert_eq!(value_of("150ms (Duration) {ref 12}\n  secs = 0"), Some("150ms".into()));
        assert_eq!(value_of("0 (u64)"), Some("0".into()));
        assert_eq!(value_of("\"a (b)\""), Some("\"a (b)\"".into()));
        assert_eq!(value_of("f(x) (int)"), Some("f(x)".into()));
        assert_eq!(value_of(""), None);
    }

    #[test]
    fn places_and_reasons_read_short() {
        assert_eq!(short_place("crates/dove-git/src/gutter.rs:47"), "gutter.rs:47");
        assert_eq!(short_place("C:/x/target/debug/dove.exe"), "dove.exe");
        assert_eq!(short_place("dove-git tests"), "dove-git tests");
        assert_eq!(reason_label("Breakpoint 1.1"), "Breakpoint 1 hit");
        assert_eq!(reason_label("breakpoint"), "Breakpoint hit");
        assert_eq!(reason_label("Access violation reading 0x0"), "Access violation reading 0x0");
    }

    #[test]
    fn each_op_reads_in_plain_words() {
        let paused = DebugCard {
            program: "dove-git tests".into(),
            state: DebugState::Paused,
            reason: "Breakpoint 1.1".into(),
            exception: false,
            location: Some(dove_agents::Place { path: "C:/p/src/gutter.rs".into(), line: 47, col: 0 }),
            after: None,
            source: Vec::new(),
            stack: Vec::new(),
            locals: Vec::new(),
            breakpoint_hits: 1,
            steps: 0,
            evaluations: 0,
        };
        let words = |op, subject, card, running| {
            let line = line_of(op, subject, card, running);
            (line.verb, line.object)
        };
        assert_eq!(words("break", "src/gutter.rs:47", None, false), ("Set a breakpoint", Object::Place("gutter.rs:47".into())));
        assert_eq!(
            words("start", "target/debug/deps/dove_git-1a2b.exe", Some(&paused), false),
            ("Started", Object::Code("dove-git tests".into()))
        );
        assert_eq!(words("start", "target/debug/dove.exe", None, true), ("Starting", Object::Code("dove.exe".into())));
        assert_eq!(words("continue", "", Some(&paused), false), ("Paused at", Object::Place("gutter.rs:47".into())));
        assert_eq!(words("continue", "", None, true), ("Running to the next stop", Object::Nothing));
        assert_eq!(words("step_over", "", Some(&paused), false), ("Stepped over", Object::Place("gutter.rs:47".into())));
        assert_eq!(words("eval", "gutter.debounce_ms", None, false), ("Read", Object::Code("gutter.debounce_ms".into())));
        assert_eq!(words("stop", "", None, false), ("Ended the session", Object::Nothing));
        let ended = DebugCard { state: DebugState::Ended, reason: "exited with code 0".into(), location: None, ..paused.clone() };
        let line = line_of("continue", "", Some(&ended), false);
        assert_eq!((line.verb, line.detail.as_deref()), ("Ran to the end", Some("exited with code 0")));
        let crashed = DebugCard { exception: true, ..paused };
        assert_eq!(line_of("wait", "", Some(&crashed), false).badge, Some(super::super::Badge::pill("exception", Tone::Bad)));
    }
}
