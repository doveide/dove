//! A work log drawn (frame cells 1–4, 9 and 33, frame 200352's panel):
//! "⌄ ◌ Working 24s · 5 steps · 1 file changed" over a rail of its steps
//! while it works; folded once the answer comes, "› Worked 38s · read 2
//! files · 1 search" over a line of chips (the files it changed with their
//! lines, its last command with how it went); opened again, every step with
//! its time. A long log folds its steps by kind, each kind a line that
//! opens to its steps, with "Show all 41 steps" under them.

use std::{
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use dove_agents::{GuardFiring, Item, ItemId};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    At, Badge, Body, End, Facts, GroupLine, LONG, Object, Step, Tone, agents, console, group_line, groups, guard, header, icon_size, kind,
    paused_header, span_until, steps, thought, took_label,
};
use crate::{
    kit::{Control as _, role_icon},
    panes::{
        PaneDeps,
        agents_panel::{
            chat::{From, Row},
            task_view::{TaskView, turn_runs},
        },
    },
    theme::{Tokens, with_alpha},
};

/// A chip under a folded log.
enum Chip {
    File(PathBuf, Option<(usize, usize)>),
    Command(SharedString, Option<Badge>, End),
    /// A guard's pause, by its guard's name, and how it was answered.
    Pause(SharedString, Badge),
}

/// A log's lines, read off its session.
struct Model {
    steps: Vec<Step>,
    title: String,
    rest: String,
    /// Each kind's line, folded (a long log not showing every step).
    groups: Option<Vec<(SharedString, Vec<usize>, GroupLine)>>,
    chips: Vec<Chip>,
    /// The items of the steps whose bodies show.
    bodies: HashMap<usize, Item>,
}

impl TaskView {
    /// Row [`Row::Log`]: the work of item `range` of `from`'s transcript.
    pub(in crate::panes::agents_panel) fn render_log(
        &mut self,
        from: From,
        range: Range<usize>,
        live: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(source) = self.source(from, cx) else { return div().into_any_element() };
        let key = (from, range.start);
        let toggled = self.logs_toggled.get(&key).copied();
        let all = self.all_steps.contains(&key);
        // You paused it (#349): its clock stops at the pause, and the
        // lead's log says so, with Resume.
        let paused_since = live
            .then(|| {
                let agent = match from {
                    From::Shown => self.agent.as_deref().map(str::to_string),
                    From::Agent(ix) => self.session.read(cx).subagents().get(ix).map(|agent| agent.name.clone()),
                };
                let since = crate::tasks::paused(&self.session, cx).since;
                since.filter(|_| crate::tasks::held(&self.session, agent.as_deref().unwrap_or_default(), cx))
            })
            .flatten();
        let (model, open, stopped, run_stopped, waiting) = {
            let session = source.read(cx);
            let items = session.items();
            let waiting: Vec<ItemId> = session.approvals().filter_map(|approval| approval.tool.clone()).collect();
            let ended = |id: &ItemId| session.thought_end(id);
            let began = |id: &ItemId| session.ran_from(id);
            let facts = Facts {
                items,
                times: session.times(),
                working: live || turn_runs(session),
                waiting: &waiting,
                ended: &ended,
                began: &began,
            };
            let mut steps = guard::with_guards(steps(range.clone(), &facts), items, session.guards());
            agents::name_agents(&mut steps, self.session.read(cx).subagents());
            // A log waiting on you, or one you stopped, stays open on where
            // it is; so does the last one of a run you stopped, whatever
            // its own calls say (the lead stopped waiting on its agents).
            let waiting = steps.iter().any(super::waits_on_you);
            let run_stopped = !live
                && !waiting
                && from == From::Shown
                && self.agent.is_none()
                && crate::tasks::was_stopped(session)
                && last_of_turn(items, range.end);
            let stopped = run_stopped || (!live && !waiting && super::turn_stopped(&steps, items));
            let open = toggled.unwrap_or(live || stopped || waiting);
            let turn_end = range.end.checked_sub(1).and_then(|last| items.get(last)).and_then(|item| session.turn_end(item.id()));
            let took = span_until(items, session.times(), range.clone(), live, paused_since.unwrap_or_else(SystemTime::now), turn_end);
            let (title, rest) =
                if paused_since.is_some() { paused_header(&steps, items, open, took) } else { header(&steps, items, live, open, took) };
            let folded = (open && steps.len() >= LONG && !all).then(|| {
                // By kind, thoughts stay out (frame cell 33): "Show all" has them.
                groups(&steps, items)
                    .into_iter()
                    .filter(|group| &*group.key != thought::ID)
                    .map(|group| {
                        let line = group_line(&group, &steps, items);
                        (group.key, group.steps, line)
                    })
                    .collect()
            });
            let chips = if open || live {
                Vec::new()
            } else {
                // Each file once, from before the log to after it; the
                // task's own changes as you left them (an undone line).
                let mut files = crate::changes::edits::turn_changes(items, range.clone(), &[], session.cwd());
                if from == From::Shown
                    && self.agent.is_none()
                    && let Some(set) = crate::changes::sessions::existing(&self.session, cx)
                {
                    set.read(cx).recount(&mut files, range.clone(), cx);
                }
                chips(files.into_iter().map(|file| (file.path, (file.added, file.removed))).collect(), &steps, items, session.guards())
            };
            let shown = |step: &Step| step.shows_body || (step.opens && self.open_steps.contains(&(from, step.item)));
            let bodies =
                steps.iter().filter(|step| shown(step)).filter_map(|step| Some((step.item, items.get(step.item)?.clone()))).collect();
            (Model { steps, title, rest, groups: folded, chips, bodies }, open, stopped, run_stopped, waiting)
        };
        let stop_card = if stopped { self.stopped_card(from, range.clone(), run_stopped, t, cx) } else { None };
        let stop_card = stop_card.or_else(|| self.paused_card(from, paused_since.is_some(), t, cx));
        if live && paused_since.is_none() {
            self.redraw_in(Duration::from_secs(1), cx);
        }
        let role = match from {
            From::Agent(agent) => self.session.read(cx).subagents().get(agent).map(crate::tasks::agent_role),
            From::Shown => None,
        };
        let label = format!("{}{}", model.title, model.rest);
        let hover = t.veil(0x0d);
        let log_chev_id = SharedString::from(format!("chat-log-chev-{}-{}", super::from_id(from), range.start));
        let head = h_flex()
            .id(SharedString::from(format!("chat-log-{}-{}", super::from_id(from), range.start)))
            .control(accesskit::Role::Button, label, t)
            .aria_expanded(open)
            .w_full()
            .gap(px(6.))
            .h(px(if open { 24. } else { 15. }))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(div().flex_none().w(px(14.)).flex().justify_center().child(crate::motion::chevron(log_chev_id, open, 12., t.text_muted)))
            .children(role.map(|role| role_icon(role, 13., t)))
            .when(live && !waiting && paused_since.is_none(), |this| this.child(crate::kit::spinner(13., t.blue)))
            .when(paused_since.is_some() && !waiting, |this| this.child(Icon::new(IconName::Pause).size(px(13.)).text_color(t.text_muted)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(SharedString::from(model.title.clone())),
            )
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(model.rest.clone())))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_log(key, live || stopped || waiting, cx)));
        let mut log = v_flex().w_full().child(head);
        if !open {
            if !model.chips.is_empty() {
                let chips_id = SharedString::from(format!("chat-log-chips-{}-{}", super::from_id(from), range.start));
                log = log.gap(px(4.)).child(crate::motion::enter_fade(chips_id, self.render_chips(key, model.chips, t, cx), cx));
            }
            return log.children(stop_card.map(|card| div().w_full().pt(px(8.)).child(card))).into_any_element();
        }
        let chevrons = model.groups.is_some() || model.steps.iter().any(|step| step.opens && self.open_steps.contains(&(from, step.item)));
        let mut rows: Vec<AnyElement> = Vec::new();
        match &model.groups {
            Some(groups) => {
                for (group_key, members, line) in groups {
                    if let [only] = members.as_slice() {
                        rows.push(self.render_log_step(&model.steps[*only], from, true, &model.bodies, t, cx));
                        continue;
                    }
                    let open_group = self.open_groups.contains(&(from, range.start, group_key.clone()));
                    rows.push(self.render_group(key, group_key.clone(), line, open_group, t, cx));
                    if open_group {
                        let inner: Vec<AnyElement> =
                            members.iter().map(|ix| self.render_log_step(&model.steps[*ix], from, true, &model.bodies, t, cx)).collect();
                        let group_body_id =
                            SharedString::from(format!("chat-group-body-{}-{}-{group_key}", super::from_id(from), range.start));
                        rows.push(crate::motion::pop_in(group_body_id, v_flex().w_full().pl(px(21.)).children(inner), -4., cx));
                    }
                }
                // What runs now shows on its own, after the kinds.
                for step in model.steps.iter().filter(|step| step.end == End::Running) {
                    rows.push(self.render_log_step(step, from, true, &model.bodies, t, cx));
                }
            }
            None => {
                for step in &model.steps {
                    rows.push(self.render_log_step(step, from, chevrons, &model.bodies, t, cx));
                }
            }
        }
        if !rows.is_empty() {
            let rail = div()
                .w_full()
                .pl(px(7.))
                .child(v_flex().w_full().border_l_1().border_color(t.veil(0x14)).pt(px(1.)).pb(px(1.)).pl(px(11.)).children(rows));
            let rail_id = SharedString::from(format!("chat-log-rail-{}-{}", super::from_id(from), range.start));
            log = log.child(crate::motion::pop_in(rail_id, rail, -4., cx));
        }
        if live {
            log = log.children(self.after_log(from, range.clone(), t, cx));
        }
        if model.steps.len() >= LONG {
            let label = if all { "Show by kind".to_string() } else { format!("Show all {} steps", model.steps.len()) };
            log = log.child(
                div().w_full().pt(px(8.)).pl(px(21.)).child(
                    div()
                        .id(SharedString::from(format!("chat-log-all-{}-{}", super::from_id(from), range.start)))
                        .control(accesskit::Role::Button, label.clone(), t)
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child(SharedString::from(label))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_all(key, cx))),
                ),
            );
        }
        log.children(stop_card.map(|card| div().w_full().pt(px(8.)).child(card))).into_any_element()
    }

    /// One step: its line and, opened (or always, for some), its body.
    fn render_log_step(
        &self,
        step: &Step,
        from: From,
        chevrons: bool,
        bodies: &HashMap<usize, Item>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = At { from, item: step.item };
        let open = step.opens && self.open_steps.contains(&(from, step.item));
        let chevron = (chevrons && step.opens).then(|| crate::motion::chevron(at.id("chev"), open, 12., t.text_faint));
        let object = if open { step.opened.as_ref().unwrap_or(&step.object) } else { &step.object };
        let line = step_line(step, object, chevrons, chevron, t);
        let line = if step.opens {
            let hover = t.veil(0x0d);
            let item = step.item;
            line.id(at.id("step"))
                .control(accesskit::Role::Button, step_label(step), t)
                .aria_expanded(open)
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_step(from, item, cx)))
                .into_any_element()
        } else {
            line.into_any_element()
        };
        let indent = (if chevrons { 21. } else { 0. }) + icon_size(step.icon) + 9.;
        let body = bodies.get(&step.item).filter(|_| open || step.shows_body).and_then(|item| {
            let body = Body { at, indent, view: self, t };
            let inner = match item {
                Item::Thinking { text, .. } => Some(thought::body(text, step, &body, self.thought_texts.get(&(from, step.item)), cx)),
                Item::Tool(call) => kind(step.kind).body(call, step, &body, cx),
                _ => None,
            }?;
            Some(if open { crate::motion::pop_in(at.id("body"), inner, -3., cx) } else { inner })
        });
        v_flex().w_full().gap(px(5.)).py(px(4.)).child(line).children(body).into_any_element()
    }

    /// A kind's line in a long log: "› Read  12 files  3.1s".
    fn render_group(
        &self,
        key: (From, usize),
        group: SharedString,
        line: &GroupLine,
        open: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = Step {
            item: key.1,
            kind: "",
            icon: line.icon,
            verb: line.verb.clone(),
            object: line.object.clone(),
            detail: None,
            counts: line.counts,
            badge: None,
            end: line.end.clone(),
            opens: true,
            shows_body: false,
            opened: None,
            time: None,
        };
        let hover = t.veil(0x0d);
        let id = SharedString::from(format!("chat-group-{}-{}-{group}", super::from_id(key.0), key.1));
        let chev_id = SharedString::from(format!("chat-group-chev-{}-{}-{group}", super::from_id(key.0), key.1));
        let toggled = (key.0, key.1, group);
        let row = step_line(&step, &step.object, true, Some(crate::motion::chevron(chev_id, open, 12., t.text_faint)), t)
            .id(id)
            .control(accesskit::Role::Button, step_label(&step), t)
            .aria_expanded(open)
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_group(toggled.clone(), cx)));
        div().w_full().py(px(4.)).child(row).into_any_element()
    }

    /// The chips under a folded log: "gutter.rs +4 −1  cargo check passed",
    /// and under them each guard's pause with how it was answered.
    fn render_chips(&self, key: (From, usize), chips: Vec<Chip>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mut row = h_flex().w_full().pl(px(21.)).gap(px(7.)).overflow_hidden();
        let mut row_used = false;
        let mut pauses: Vec<AnyElement> = Vec::new();
        for (ix, chip) in chips.into_iter().enumerate() {
            row_used |= !matches!(chip, Chip::Pause(..));
            match chip {
                Chip::File(path, counts) => {
                    let name = SharedString::from(super::file_name(&path));
                    let hover = t.veil(0x1a);
                    row = row.child(
                        file_chip(&path, name.clone(), t)
                            .id(SharedString::from(format!("chat-log-chip-{}-{}-{ix}", super::from_id(key.0), key.1)))
                            .control(accesskit::Role::Link, format!("Open {name}"), t)
                            .cursor_pointer()
                            .hover(move |this| this.bg(hover))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(path.clone(), 0, window, cx))),
                    );
                    if let Some(counts) = counts {
                        row = row.children(counts_view(counts, t));
                    }
                }
                Chip::Command(command, badge, end) => {
                    row = row
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text_secondary)
                                .child(command),
                        )
                        .children(badge.map(|badge| badge_view(&badge, t)))
                        .children(end_view(&end, t).filter(|_| !matches!(end, End::Took(_))));
                }
                Chip::Pause(name, badge) => pauses.push(
                    h_flex()
                        .w_full()
                        .pl(px(21.))
                        .gap(px(7.))
                        .overflow_hidden()
                        .child(
                            Icon::new(IconName::ShieldQuestionMark)
                                .size(px(icon_size(IconName::ShieldQuestionMark)))
                                .text_color(t.text_muted),
                        )
                        .child(div().flex_none().text_size(px(11.5)).text_color(t.text_secondary).child(name))
                        .child(badge_view(&badge, t))
                        .into_any_element(),
                ),
            }
        }
        v_flex().w_full().gap(px(4.)).when(row_used, |this| this.child(row)).children(pauses).into_any_element()
    }

    pub(in crate::panes::agents_panel) fn toggle_log(&mut self, key: (From, usize), live: bool, cx: &mut Context<Self>) {
        let open = self.logs_toggled.get(&key).copied().unwrap_or(live);
        self.logs_toggled.insert(key, !open);
        self.remeasure_log(key.0, key.1);
        cx.notify();
    }

    /// Open step `item` of `from`'s transcript, or fold it.
    pub(in crate::panes::agents_panel) fn toggle_step(&mut self, from: From, item: usize, cx: &mut Context<Self>) {
        if !self.open_steps.remove(&(from, item)) {
            self.open_steps.insert((from, item));
            // An opened thought's text is selectable.
            let text = self.source(from, cx).and_then(|source| match source.read(cx).items().get(item) {
                Some(Item::Thinking { text, .. }) => Some(text.clone()),
                _ => None,
            });
            if let Some(text) = text {
                let state = thought::text_state(&text, cx);
                self.thought_texts.insert((from, item), state);
            }
        }
        self.remeasure_log(from, item);
        cx.notify();
    }

    fn toggle_group(&mut self, key: (From, usize, SharedString), cx: &mut Context<Self>) {
        let (from, start) = (key.0, key.1);
        if !self.open_groups.remove(&key) {
            self.open_groups.insert(key);
        }
        self.remeasure_log(from, start);
        cx.notify();
    }

    fn toggle_all(&mut self, key: (From, usize), cx: &mut Context<Self>) {
        if !self.all_steps.remove(&key) {
            self.all_steps.insert(key);
        }
        self.remeasure_log(key.0, key.1);
        cx.notify();
    }

    /// The log of `from`'s item `item` changed its height.
    fn remeasure_log(&mut self, from: From, item: usize) {
        let row = self.rows.iter().position(
            |row| matches!(row, Row::Log { from: at, range, .. } if *at == from && (range.contains(&item) || range.start == item)),
        );
        if let Some(row) = row {
            self.list.remeasure_items(row..row + 1);
        }
    }

    /// Open `path` at 1-based `line` (0: where it was).
    pub(in crate::panes::agents_panel) fn open_file_at(&self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx)).ok();
        });
    }
}

/// Whether nothing of the work comes after item `end`: no step, no prompt.
/// The log ending there is the turn's last.
fn last_of_turn(items: &[Item], end: usize) -> bool {
    items.get(end..).unwrap_or_default().iter().all(|item| match item {
        Item::User { .. } => false,
        Item::Tool(call) => !super::is_work(call),
        Item::Thinking { text, .. } => text.trim().is_empty(),
        _ => true,
    })
}

/// The chips of a folded log: the files it `changed` with their lines and
/// its last command; a log that changed nothing and ran nothing, the files
/// it read. After them, each guard's pause and how it was answered.
fn chips(changed: Vec<(PathBuf, (usize, usize))>, steps: &[Step], items: &[Item], firings: &[GuardFiring]) -> Vec<Chip> {
    const FILES: usize = 4;
    let mut chips: Vec<Chip> =
        changed.into_iter().take(FILES).map(|(path, counts)| Chip::File(path, (counts != (0, 0)).then_some(counts))).collect();
    if let Some(step) = steps.iter().rev().find(|step| step.kind == console::ID) {
        let command = match &step.object {
            Object::Code(command) => command.clone(),
            _ => items
                .get(step.item)
                .and_then(|item| if let Item::Tool(call) = item { Some(console::command(call).into()) } else { None })
                .unwrap_or_default(),
        };
        chips.push(Chip::Command(command, step.badge.clone(), step.end.clone()));
    }
    if chips.is_empty() {
        let mut read: Vec<PathBuf> = Vec::new();
        for path in steps
            .iter()
            .filter(|step| step.kind == "read")
            .flat_map(|step| items.get(step.item))
            .filter_map(|item| match item {
                Item::Tool(call) => Some(super::paths_of(call)),
                _ => None,
            })
            .flatten()
        {
            if !read.contains(&path) {
                read.push(path);
            }
        }
        chips = read.into_iter().take(FILES).map(|path| Chip::File(path, None)).collect();
    }
    chips.extend(guard::answered_pauses(steps, items, firings).into_iter().map(|(name, badge)| Chip::Pause(name, badge)));
    chips
}

/// "Read  gutter.rs …" for a screen reader.
fn step_label(step: &Step) -> String {
    let object = match &step.object {
        Object::Nothing => String::new(),
        Object::Files(paths) => paths.iter().map(|path| super::file_name(path)).collect::<Vec<_>>().join(", "),
        Object::Code(text)
        | Object::Note(text)
        | Object::Struck(text)
        | Object::Name(text)
        | Object::Place(text)
        | Object::Agent { name: text, .. } => text.to_string(),
    };
    [step.verb.to_string(), object].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// A step's line: its chevron (a box for one when the log shows them), icon,
/// verb, `object`, detail and counts, its badge and its end.
fn step_line(step: &Step, object: &Object, chevrons: bool, chevron: Option<AnyElement>, t: &Tokens) -> Div {
    let running = step.end == End::Running;
    let object = object_view(object, t);
    h_flex()
        .w_full()
        .min_h(px(16.))
        .gap(px(7.))
        // Guard rows carry a full outcome pill ("paused · you changed its
        // approach"); wrap before crushing the guard's name down to two letters.
        .when(step.kind == guard::ID, |this| this.flex_wrap().gap_y(px(2.)))
        .when(chevrons, |this| this.child(div().flex_none().w(px(14.)).flex().justify_center().children(chevron)))
        // A guard's shield is yellow while its pause waits for you.
        .child(Icon::new(step.icon).size(px(icon_size(step.icon))).text_color(
            if step.kind == guard::ID && step.badge.as_ref().is_some_and(|badge| badge.tone == Tone::Needs) {
                t.yellow
            } else {
                t.text_muted
            },
        ))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if running { t.text } else { t.text_secondary })
                .child(step.verb.clone()),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap(px(7.))
                .children(object)
                .children(step.detail.clone().map(|detail| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(detail)))
                .children(step.counts.map(|counts| counts_view(counts, t)).into_iter().flatten()),
        )
        .children(step.badge.as_ref().map(|badge| badge_view(badge, t)))
        // A running step's time before its spinner, a failed one's after
        // what failed.
        .children(step.time.filter(|_| running).map(|time| time_view(super::clock(time), t)))
        .children(end_view(&step.end, t))
        .children(step.time.filter(|_| !running).map(|time| time_view(took_label(time), t)))
}

/// "12s" beside a step's end.
fn time_view(label: String, t: &Tokens) -> Div {
    div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(SharedString::from(label))
}

/// What a step touched: file chips, a query or command in mono, a note.
fn object_view(object: &Object, t: &Tokens) -> Option<AnyElement> {
    Some(match object {
        Object::Nothing => return None,
        Object::Files(paths) => h_flex()
            .flex_none()
            .gap(px(7.))
            .children(paths.iter().map(|path| file_chip(path, SharedString::from(super::file_name(path)), t)))
            .into_any_element(),
        Object::Code(text) => div()
            .min_w_0()
            .truncate()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.text_secondary)
            .child(text.clone())
            .into_any_element(),
        Object::Note(text) => {
            div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(text.clone()).into_any_element()
        }
        Object::Name(text) => div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text).child(text.clone()).into_any_element(),
        Object::Place(text) => div()
            .min_w_0()
            .truncate()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.blue)
            .child(text.clone())
            .into_any_element(),
        Object::Agent { name, role } => h_flex()
            .min_w_0()
            .gap(px(5.))
            .child(match role {
                Some(role) => role_icon(*role, if *role == crate::kit::Role::Worker { 13. } else { 15. }, t),
                None => Icon::new(IconName::Laptop).size(px(15.)).text_color(t.blue),
            })
            .child(div().min_w_0().truncate().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name.clone()))
            .into_any_element(),
        Object::Struck(text) => div()
            .min_w_0()
            .truncate()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .line_through()
            .child(text.clone())
            .into_any_element(),
    })
}

/// A file as a chip: its type's icon and its name.
fn file_chip(path: &std::path::Path, name: SharedString, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .h(px(16.))
        .pl(px(5.))
        .pr(px(7.))
        .rounded(px(5.))
        .bg(t.veil(0x0f))
        .child(crate::panes::file_icon(path, t.text_muted, t).size(px(14.)))
        .child(div().text_size(px(11.5)).text_color(t.text).child(name))
}

/// "+4  −1".
fn counts_view((added, removed): (usize, usize), t: &Tokens) -> [Div; 2] {
    [
        div().flex_none().text_size(px(11.5)).text_color(t.green).child(SharedString::from(format!("+{added}"))),
        div().flex_none().text_size(px(11.5)).text_color(t.red).child(SharedString::from(format!("−{removed}"))),
    ]
}

/// A pill ("passed"), or a square tag ("MCP").
fn badge_view(badge: &Badge, t: &Tokens) -> AnyElement {
    if badge.tag {
        return div()
            .flex_none()
            .h(px(13.))
            .px(px(5.))
            .rounded(px(4.))
            .bg(t.veil(0x0f))
            .text_size(px(10.5))
            .text_color(t.text_muted)
            .child(badge.label.clone())
            .into_any_element();
    }
    pill(badge.label.clone(), badge.tone, t)
}

/// A rounded pill in `tone`'s colour ("passed", "1 error").
pub(super) fn pill(label: SharedString, tone: Tone, t: &Tokens) -> AnyElement {
    let color = match tone {
        Tone::Good => t.green,
        Tone::Bad => t.red,
        Tone::Needs => t.yellow,
        Tone::Quiet => t.text_muted,
    };
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(color, 0x29))
        .text_size(px(10.5))
        .line_height(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .whitespace_nowrap()
        .child(label)
        .into_any_element()
}

/// The right side: one of the six ends.
fn end_view(end: &End, t: &Tokens) -> Option<AnyElement> {
    Some(match end {
        End::Running => div().flex_none().child(crate::kit::spinner(13., t.blue)).into_any_element(),
        End::Took(Some(took)) => {
            div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(SharedString::from(took_label(*took))).into_any_element()
        }
        End::Took(None) => return None,
        End::Failed(label) => pill(label.clone().unwrap_or_else(|| "failed".into()), Tone::Bad, t),
        End::NeedsYou => pill("needs you".into(), Tone::Needs, t),
        End::NeverRan => pill("never ran".into(), Tone::Quiet, t),
        End::Stopped => pill("stopped".into(), Tone::Quiet, t),
    })
}
