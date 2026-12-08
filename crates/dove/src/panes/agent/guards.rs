//! Guards in the chat: a compact chip on the step a guard acted on ("Guard ·
//! no-box-leak · rewound the edit", "Guard · same failing command ×3 ·
//! nudged"); a click opens what fired it, the message the agent got and why
//! the guard exists, with "This was wrong" to mark a false alarm.
//!
//! A chip sits under the work-log step of the tool call it acted on; one
//! that acted on text (or on a call the transcript doesn't show) is a row of
//! its own after the part it followed. What a rewind dropped never ran: its
//! text and thinking aren't drawn, and a dropped call's step says so instead
//! of showing a result.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use dove_agents::{
    GuardAnswer, GuardFiring, GuardKind, GuardOrigin, GuardResponse, GuardTrigger, Item, ToolCall, ToolKind,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentPanel, turns::Shape};
use crate::{agents::AgentSession, guards as library, panes::home_relative, theme::Tokens};
use dove_agents::{CorrectionKind, SuggestionStatus};

/// Where the session's firings show, worked out with the blocks.
#[derive(Default)]
pub(super) struct GuardPlaces {
    /// Firings (indices into [`AgentSession::guards`]) under a work-log
    /// step, by the item they anchor to.
    pub in_step: HashMap<usize, Vec<usize>>,
    /// Firings shown as a row of their own, with the item they follow.
    pub alone: Vec<(usize, usize)>,
    /// Items a rewind dropped: never run, never in the agent's context.
    pub dropped: HashSet<usize>,
}

impl GuardPlaces {
    /// Place `session`'s firings over its items' `shapes`, and blank the
    /// dropped text and thinking there.
    pub fn new(session: &AgentSession, shapes: &mut [Shape]) -> Self {
        let mut places = Self::default();
        for firing in session.guards() {
            for id in firing.dropped.iter().flat_map(|dropped| &dropped.items) {
                if let Some(ix) = session.item_index(id) {
                    places.dropped.insert(ix);
                    if matches!(shapes.get(ix), Some(Shape::Assistant | Shape::Thinking)) {
                        shapes[ix] = Shape::Blank;
                    }
                }
            }
        }
        for (fix, firing) in session.guards().iter().enumerate() {
            let Some(anchor) = anchor(firing, session) else { continue };
            match shapes.get(anchor) {
                Some(Shape::Tool(_) | Shape::Thinking | Shape::Injected) => places.in_step.entry(anchor).or_default().push(fix),
                _ => places.alone.push((anchor, fix)),
            }
        }
        places
    }

    /// The firings under the step of `items`.
    pub fn of_step<'a>(&'a self, items: &'a [usize]) -> impl Iterator<Item = usize> + 'a {
        items.iter().filter_map(|ix| self.in_step.get(ix)).flatten().copied()
    }
}

thread_local! {
    /// Where the guard controls were last painted (window px), by name, for
    /// the automation harness's `state` (`guards`).
    static TARGETS: RefCell<BTreeMap<String, Bounds<Pixels>>> = RefCell::default();
}

/// Records where its parent is painted as automation target `name`
/// (`chip:<firing>`, `wrong:<firing>`, `pause-continue`, ...).
pub(crate) fn probe(name: impl Into<String>) -> AnyElement {
    let name = name.into();
    canvas(
        move |bounds, _, _| {
            TARGETS.with(|targets| targets.borrow_mut().insert(name, bounds));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
    .into_any_element()
}

/// The guard controls' window-px centres, from their last paint.
#[cfg(automation)]
pub(crate) fn automation_targets() -> serde_json::Value {
    TARGETS.with(|targets| {
        targets
            .borrow()
            .iter()
            .map(|(name, bounds)| (name.clone(), serde_json::json!([f32::from(bounds.center().x), f32::from(bounds.center().y)])))
            .collect::<serde_json::Map<_, _>>()
            .into()
    })
}

/// The item a firing's chip goes with: the call it acted on, else the first
/// thing its rewind dropped, else the last item before it fired. A worker's
/// firing shows only on its own call (its transcript has the rest).
fn anchor(firing: &GuardFiring, session: &AgentSession) -> Option<usize> {
    if let Some(ix) = firing.tool.as_ref().and_then(|tool| session.item_index(tool)) {
        return Some(ix);
    }
    if firing.agent.is_some() {
        return None;
    }
    if let Some(ix) = firing.dropped.iter().flat_map(|dropped| &dropped.items).find_map(|id| session.item_index(id)) {
        return Some(ix);
    }
    let at = UNIX_EPOCH + Duration::from_millis(firing.at.max(0) as u64);
    let times = session.times();
    times.iter().rposition(|time| *time <= at).or_else(|| times.len().checked_sub(1))
}

/// "rewound the edit", "nudged", "paused · needs you".
pub(crate) fn outcome(firing: &GuardFiring, call: Option<&ToolCall>) -> String {
    match firing.response {
        GuardResponse::Nudge => "nudged".into(),
        // The call's kind, else the tool its pattern matched in (where the
        // call isn't at hand: Settings' latest firings).
        GuardResponse::Rewind => match call.map(|call| call.kind).or_else(|| match &firing.trigger {
            GuardTrigger::Pattern { tool: Some(tool), .. } => Some(dove_agents::tool_kind(tool, &serde_json::Value::Null)),
            _ => None,
        }) {
            Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => "rewound the edit".into(),
            Some(ToolKind::Execute) => "rewound the command".into(),
            Some(_) => "rewound the call".into(),
            None => "rewound the reply".into(),
        },
        GuardResponse::Pause => match &firing.answer {
            None => "paused · needs you".into(),
            Some(GuardAnswer::Continue) => match firing.continued_after_ms {
                Some(waited) => format!("paused · {}", continued_text(waited)),
                None => "paused · you let it go on".into(),
            },
            Some(GuardAnswer::ChangeApproach(_)) => "paused · you changed its approach".into(),
            Some(GuardAnswer::Stop) => "paused · you stopped it".into(),
        },
    }
}

/// An unanswered pause that went on by itself: "continued after 30 s (no
/// answer)", "continued (no one to ask)" for a run nobody watches (0).
pub(crate) fn continued_text(waited_ms: u64) -> String {
    match waited_ms.div_ceil(1000) {
        0 => "continued (no one to ask)".into(),
        secs if secs >= 120 && secs % 60 == 0 => format!("continued after {} min (no answer)", secs / 60),
        secs => format!("continued after {secs} s (no answer)"),
    }
}

/// A pause's countdown to going on by itself ([`dove_agents::Approval::expires_at`],
/// unix ms): "Continuing in 12 s", "Continuing in 9 min" past 90 s.
pub(crate) fn countdown_text(expires_at: i64, now_ms: i64) -> String {
    let left = expires_at.saturating_sub(now_ms);
    if left <= 0 {
        return "Continuing…".into();
    }
    let secs = (left + 999) / 1000;
    if secs > 90 { format!("Continuing in {} min", (secs + 59) / 60) } else { format!("Continuing in {secs} s") }
}

/// When a countdown's text next changes, from `now_ms`: at the next whole
/// second left, or a minute's while it shows minutes; `None` once it
/// expired.
pub(crate) fn countdown_change(expires_at: i64, now_ms: i64) -> Option<Duration> {
    let left = expires_at.saturating_sub(now_ms);
    if left <= 0 {
        return None;
    }
    let step = if left > 90_000 { 60_000 } else { 1000 };
    let mut wait = match left % step {
        0 => step,
        rest => rest,
    };
    if left > 90_000 {
        // Seconds from 90 s on.
        wait = wait.min(left - 90_000);
    }
    Some(Duration::from_millis(u64::try_from(wait).unwrap_or(1000)))
}

/// The wall clock in unix ms, for [`countdown_text`].
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// The chip's middle: what a behaviour guard saw ("same failing command
/// ×3"), else the guard's name.
pub(crate) fn subject(firing: &GuardFiring) -> String {
    match firing.kind {
        GuardKind::Behaviour if !firing.summary.is_empty() => firing.summary.clone(),
        _ => firing.name.clone(),
    }
}

/// "Guard · no-box-leak · rewound the edit"; with the guards that fired on
/// the same step but didn't act: "… · paused · also: same call ×3".
pub(crate) fn chip_text(firing: &GuardFiring, call: Option<&ToolCall>) -> String {
    let mut text = format!("Guard · {} · {}", subject(firing), outcome(firing, call));
    if !firing.also.is_empty() {
        let also: Vec<&str> =
            firing.also.iter().map(|also| if also.summary.is_empty() { also.name.as_str() } else { also.summary.as_str() }).collect();
        text.push_str(&format!(" · also: {}", also.join(", ")));
    }
    text
}

/// Where the guard comes from, for the detail's footer: a file inside the
/// chat's folder `cwd` relative to it, else home-relative.
pub(crate) fn source_text(firing: &GuardFiring, cwd: &std::path::Path) -> String {
    let path = firing.source.path.as_deref().map(|path| match path.strip_prefix(cwd) {
        Ok(rest) => rest.display().to_string().replace('\\', "/"),
        Err(_) => home_relative(path).to_string(),
    });
    match firing.source.origin {
        GuardOrigin::Builtin => match &firing.source.pack {
            Some(pack) => format!("Built-in · {} pack", library::pack_title(pack)),
            None => "Built-in".into(),
        },
        GuardOrigin::Project => format!("Project guard · {}", path.unwrap_or_default()),
        GuardOrigin::Personal => format!("Personal guard · {}", path.unwrap_or_default()),
        GuardOrigin::Flow => "This Flock flow".into(),
    }
}

/// The colour of a firing: amber for what stopped the agent, the accent for
/// a nudge, muted once marked a false alarm.
fn tint(firing: &GuardFiring, false_alarm: bool, t: &Tokens) -> Hsla {
    if false_alarm {
        t.text_muted
    } else {
        match firing.response {
            GuardResponse::Nudge => t.accent,
            GuardResponse::Rewind | GuardResponse::Pause => t.warning,
        }
    }
}

/// What fired it, as the detail's first section: a line, and the matched
/// text or the repeated thing in mono.
fn trigger_lines(firing: &GuardFiring) -> (String, Option<String>) {
    match &firing.trigger {
        GuardTrigger::Pattern { stream, excerpt, tool, path } => {
            let place = match (tool, path) {
                (Some(tool), Some(path)) => format!("the {tool} of {}", path.display()),
                (Some(tool), None) => format!("a {tool} call"),
                _ => match stream {
                    dove_agents::GuardStream::Thinking => "its thinking".into(),
                    dove_agents::GuardStream::Tool => "a tool call".into(),
                    dove_agents::GuardStream::Text => "its reply".into(),
                },
            };
            (format!("Matched in {place}"), Some(excerpt.clone()))
        }
        GuardTrigger::Behaviour { detector, count, detail } => {
            (format!("{} ({count}×)", library::detector_title(*detector)), (!detail.is_empty()).then(|| detail.clone()))
        }
        GuardTrigger::Judge { verdict, cost_usd } => {
            (format!("A light model judged the call against the rule ({})", crate::agents::usd(*cost_usd)), Some(verdict.clone()))
        }
    }
}

impl AgentPanel {
    /// The chips of `firings` (indices into the session's), each with its
    /// detail while open.
    pub(super) fn render_guard_chips(&self, firings: &[usize], t: &Tokens, cx: &Context<Self>) -> Option<AnyElement> {
        if firings.is_empty() {
            return None;
        }
        let session = self.session.as_ref()?.read(cx);
        let guards = session.guards();
        let chips = firings.iter().filter_map(|&fix| {
            let firing = guards.get(fix)?;
            // The call it acted on, else the call its rewind dropped.
            let call = firing
                .tool
                .iter()
                .chain(firing.dropped.iter().flat_map(|dropped| &dropped.items))
                .filter_map(|id| session.item_index(id))
                .find_map(|ix| match session.items().get(ix) {
                    Some(Item::Tool(call)) => Some(call),
                    _ => None,
                });
            Some(self.render_guard_chip(firing, call, t, cx))
        });
        Some(v_flex().w_full().gap(px(6.)).children(chips).into_any_element())
    }

    fn render_guard_chip(&self, firing: &GuardFiring, call: Option<&ToolCall>, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let false_alarm = library::is_false_alarm(&firing.id, cx);
        let open = self.guard_open.contains(&firing.id);
        let color = tint(firing, false_alarm, t);
        let id = firing.id.clone();
        let icon = match (false_alarm, firing.response) {
            (true, _) => IconName::ShieldOff,
            (_, GuardResponse::Nudge) => IconName::ShieldCheck,
            (_, GuardResponse::Rewind) => IconName::ShieldAlert,
            (_, GuardResponse::Pause) => IconName::ShieldQuestionMark,
        };
        let hover = color.opacity(0.16);
        let chip = h_flex()
            .id(ElementId::Name(format!("agent-guard-{}", firing.id).into()))
            .flex_none()
            .max_w_full()
            .gap(px(6.))
            .pl(px(6.))
            .pr(px(8.))
            .py(px(2.))
            .rounded(px(6.))
            .bg(color.opacity(0.10))
            .border_1()
            .border_color(color.opacity(0.22))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|style| style.border_color(color))
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_guard(id.clone(), cx)))
            .child(Icon::new(icon).size(px(12.)).text_color(color))
            .child(probe(format!("chip:{}", firing.id)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .when(false_alarm, |text| text.line_through())
                    .child(SharedString::from(chip_text(firing, call))),
            )
            .child(
                Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                    .size(px(11.))
                    .text_color(color.opacity(0.8)),
            );
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(h_flex().w_full().child(chip))
            .when(open, |column| column.child(self.render_guard_detail(firing, false_alarm, t, cx)))
            .into_any_element()
    }

    /// What fired, the message sent, why, where the guard comes from, and
    /// "This was wrong".
    fn render_guard_detail(&self, firing: &GuardFiring, false_alarm: bool, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let (trigger, excerpt) = trigger_lines(firing);
        let heading = |text: &'static str| {
            div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child(text)
        };
        let prose = |text: SharedString| div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(text);
        let message: SharedString = if firing.message.is_empty() {
            match firing.response {
                GuardResponse::Pause => "Nothing yet: it waits for your answer.".into(),
                _ => "Nothing: the guard only watched.".into(),
            }
        } else {
            firing.message.clone().into()
        };
        let mut cost = Vec::new();
        if let Some(dropped) = &firing.dropped {
            cost.push(format!("dropped {} unrun output tokens", dropped.tokens));
        }
        if let Some(saved) = firing.tokens_saved {
            cost.push(format!("saved about {saved} tokens"));
        }
        if let Some(GuardAnswer::ChangeApproach(text)) = &firing.answer
            && !text.is_empty()
        {
            cost.push(format!("you said: \u{201c}{text}\u{201d}"));
        }
        let id = firing.id.clone();
        let link_hover = t.text;
        let wrong = if false_alarm {
            h_flex()
                .id(ElementId::Name(format!("agent-guard-wrong-{}", firing.id).into()))
                .flex_none()
                .gap(px(5.))
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(Icon::new(IconName::Check).size(px(12.)))
                .child("Marked as a false alarm")
        } else {
            h_flex()
                .id(ElementId::Name(format!("agent-guard-wrong-{}", firing.id).into()))
                .flex_none()
                .gap(px(5.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(6.))
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(|style| style.bg(t.hover_bg))
                .hover(move |style| style.text_color(link_hover))
                .child(Icon::new(IconName::ThumbsDown).size(px(12.)))
                .child("This was wrong")
                .child(probe(format!("wrong:{}", firing.id)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.mark_guard_wrong(id.clone(), cx)))
        };
        v_flex()
            .w_full()
            .gap(px(10.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(10.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.border)
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(heading("What fired it"))
                    .child(prose(trigger.into()))
                    .when_some(excerpt, |column, excerpt| {
                        column.child(
                            div()
                                .w_full()
                                .px(px(8.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .bg(t.pill_bg)
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text_secondary)
                                .child(SharedString::from(excerpt)),
                        )
                    }),
            )
            .child(v_flex().gap(px(4.)).child(heading("Sent to the agent")).child(prose(message)))
            .when(!firing.why.is_empty(), |column| {
                column.child(v_flex().gap(px(4.)).child(heading("Why")).child(prose(firing.why.clone().into())))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(SharedString::from(
                                std::iter::once(source_text(firing, &self.cwd)).chain(cost).collect::<Vec<_>>().join(" · "),
                            )),
                    )
                    .child(wrong),
            )
            .into_any_element()
    }

    /// A firing that follows text: its chip as a row of its own.
    pub(super) fn render_guard_row(&self, firing: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        self.render_guard_chips(&[firing], t, cx).unwrap_or_else(|| div().into_any_element())
    }

    fn toggle_guard(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        if !self.guard_open.remove(&id) {
            self.guard_open.insert(id);
        }
        self.remeasure_guards(cx);
        cx.notify();
    }

    fn mark_guard_wrong(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        library::mark_false_alarm(id, cx);
        self.remeasure_guards(cx);
        cx.notify();
    }

    /// Remeasure the blocks that draw chips (their height changes).
    pub(super) fn remeasure_guards(&mut self, cx: &mut Context<Self>) {
        let anchors: HashSet<usize> = self.guard_places.in_step.keys().copied().collect();
        self.remeasure_where(
            |block| match block {
                super::Block::Work { range, .. } => anchors.iter().any(|ix| range.contains(ix)),
                super::Block::Guard(_) | super::Block::Suggestion(_) => true,
                _ => false,
            },
            cx,
        );
    }

    /// "Make this a guard?": a guard drafted from the user's correction,
    /// what it would do, its backtest and cost; Save to project / Save
    /// personal / Edit / Dismiss. Saved, it folds to one line. Nothing is
    /// saved without the click.
    pub(super) fn render_suggestion(&self, ix: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = self.session.as_ref() else { return div().into_any_element() };
        let Some(suggestion) = session.read(cx).suggestions().get(ix).cloned() else { return div().into_any_element() };
        let decided = library::GuardLibrary::try_global(cx).and_then(|library| library.read(cx).decided(&suggestion.id).cloned());
        let saved = match &decided {
            Some(library::Decided::Saved(path)) => Some(source_path(path, &self.cwd)),
            _ if suggestion.status == SuggestionStatus::Saved => Some(String::new()),
            _ => None,
        };
        let id = suggestion.id.clone();
        if let Some(path) = saved {
            return h_flex()
                .w_full()
                .gap(px(6.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(t.status_done.opacity(0.08))
                .child(Icon::new(IconName::ShieldCheck).size(px(13.)).text_color(t.status_done))
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(SharedString::from(
                    if path.is_empty() { format!("Saved as a guard · {}", suggestion.name) } else { format!("Saved as a guard · {path}") },
                )))
                .child(probe(format!("suggest-saved:{id}")))
                .into_any_element();
        }
        let what = match suggestion.correction {
            CorrectionKind::Denied => "You denied its call:",
            CorrectionKind::Reverted => "You threw its edit away:",
            CorrectionKind::Steered => "You said:",
        };
        let mut meta = vec![library::kind_title(suggestion.kind).to_owned()];
        meta.push(match suggestion.backtest_chats {
            0 => "fires on the step you corrected".to_owned(),
            chats => format!("would have fired in {} of your last {chats} chats", suggestion.backtest_hits),
        });
        if let Some(model) = &suggestion.model {
            meta.push(format!("drafted by {model} · {}", crate::agents::usd(suggestion.cost_usd)));
        }
        if suggestion.repeated {
            meta.push("you've said this before".to_owned());
        }
        let saving = decided == Some(library::Decided::Saving);
        let failed = match &decided {
            Some(library::Decided::Failed(error)) => Some(error.clone()),
            _ => None,
        };
        let hover = t.hover_bg;
        let button = |name: &'static str, label: &'static str, primary: bool| {
            let base = h_flex()
                .id(ElementId::Name(format!("suggest-{name}-{id}").into()))
                .flex_none()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(8.))
                .text_size(px(12.))
                .cursor_pointer()
                .tab_index(0)
                .child(label)
                .child(probe(format!("suggest-{name}:{id}")));
            if primary {
                base.bg(t.primary).text_color(t.on_primary).font_weight(FontWeight::SEMIBOLD).hover(|style| style.opacity(0.9))
            } else if name == "dismiss" {
                base.text_color(t.text_muted).hover(move |style| style.bg(hover))
            } else {
                base.border_1().border_color(t.border_strong).text_color(t.text).hover(move |style| style.bg(hover))
            }
        };
        let actions = if saving {
            h_flex().child(div().text_size(px(12.)).text_color(t.text_muted).child("Saving…"))
        } else {
            let (project, personal, edit, dismiss) = (suggestion.clone(), suggestion.clone(), suggestion.clone(), id.clone());
            h_flex()
                .gap(px(8.))
                .child(button("save", "Save to project", true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.save_suggestion(&project, false, cx)
                })))
                .child(button("personal", "Save personal", false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.save_suggestion(&personal, true, cx)
                })))
                .child(button("edit", "Edit", false).on_click(move |_, window, cx| {
                    library::GuardLibrary::global(cx).update(cx, |library, _| library.edit_suggestion(edit.clone()));
                    window.dispatch_action(Box::new(crate::actions::OpenGuardsSettings), cx);
                }))
                .child(button("dismiss", "Dismiss", false).on_click(move |_, _, cx| {
                    library::GuardLibrary::global(cx).update(cx, |library, cx| library.dismiss_suggestion(dismiss.clone(), cx));
                }))
        };
        v_flex()
            .id(ElementId::Name(format!("agent-suggestion-{id}").into()))
            .w_full()
            .gap(px(8.))
            .px(px(14.))
            .py(px(12.))
            .rounded(px(12.))
            .bg(t.accent.opacity(0.06))
            .border_1()
            .border_color(t.accent.opacity(0.25))
            .child(probe(format!("suggestion:{id}")))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(Icon::new(IconName::ShieldPlus).size(px(15.)).text_color(t.accent))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Make this a guard?")),
            )
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(what))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(format!("\u{201c}{}\u{201d}", suggestion.because))),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(2.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(t.well_bg)
                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(suggestion.name.clone()))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(suggestion.summary.clone())),
                    ),
            )
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(meta.join(" · "))))
            .when_some(failed, |card, error| card.child(div().text_size(px(12.)).text_color(t.danger).child(error)))
            .child(actions)
            .into_any_element()
    }

    fn save_suggestion(&mut self, suggestion: &dove_agents::GuardSuggestion, personal: bool, cx: &mut Context<Self>) {
        let task = library::GuardLibrary::global(cx).update(cx, |library, cx| library.save_suggestion(suggestion, personal, None, cx));
        task.detach();
    }
}

/// A saved guard's file, relative to the chat's folder when inside it.
fn source_path(path: &std::path::Path, cwd: &std::path::Path) -> String {
    match path.strip_prefix(cwd) {
        Ok(rest) => rest.display().to_string().replace('\\', "/"),
        Err(_) => home_relative(path).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{continued_text, countdown_change, countdown_text};

    #[test]
    fn an_unanswered_pause_counts_down_then_says_it_went_on() {
        assert_eq!(countdown_text(30_000, 0), "Continuing in 30 s");
        assert_eq!(countdown_text(30_000, 100), "Continuing in 30 s", "29.9 s left reads 30");
        assert_eq!(countdown_text(30_000, 29_500), "Continuing in 1 s");
        assert_eq!(countdown_text(30_000, 30_000), "Continuing…");
        assert_eq!(countdown_text(600_000, 0), "Continuing in 10 min");
        assert_eq!(countdown_change(30_000, 100), Some(Duration::from_millis(900)));
        assert_eq!(countdown_change(30_000, 0), Some(Duration::from_secs(1)));
        assert_eq!(countdown_change(600_000, 0), Some(Duration::from_secs(60)));
        assert_eq!(countdown_change(600_000, 30_000), Some(Duration::from_secs(30)), "10 min reads 9 min at 540 s");
        assert_eq!(countdown_change(95_000, 0), Some(Duration::from_secs(5)), "seconds from 90 s");
        assert_eq!(countdown_change(30_000, 31_000), None);
        assert_eq!(continued_text(30_000), "continued after 30 s (no answer)");
        assert_eq!(continued_text(120_000), "continued after 2 min (no answer)");
        assert_eq!(continued_text(90_000), "continued after 90 s (no answer)");
        assert_eq!(continued_text(0), "continued (no one to ask)");
    }
}
