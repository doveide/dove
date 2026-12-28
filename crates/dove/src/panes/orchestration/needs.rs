//! The "Needs you" block of the orchestration view (`pane-inbox`): every
//! approval the run waits on, the isolated workers' changes held for
//! review (Review diff, Merge) and the questions workers asked the lead
//! (Answer), oldest first within each kind. A guard's pause asks Continue /
//! Change approach (with a field for the new direction) / Stop. An `ask`
//! question shows its choices, ticks with Send when it takes several,
//! "Other…" (a field for the user's own answer) and Dismiss.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{Approval, ApprovalKind, Attachment, GUARD_CHANGE, GUARD_CONTINUE, GUARD_STOP, GuardAnswer, ask_reply};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    NEEDS_PANEL, Orchestration, avatar_of, files_label, header_title,
    model::{self, Need},
};
use crate::{
    agents::AgentSession,
    changes::ChangeSet,
    kit::{brand::agent_logo, panel::action_button},
    motion,
    panes::{
        PaneDeps,
        agent::composer::{Composer, ComposerDeps, ComposerEvent, SteerBox},
        common::remove_later,
    },
    theme::{Tokens, tokens},
};

/// How long a new item takes to slide in.
const ENTER: std::time::Duration = std::time::Duration::from_millis(220);

pub struct NeedsPanel {
    deps: PaneDeps,
    orchestration: Option<Entity<Orchestration>>,
    /// "Hold isolated changes for review", in the ⋯ menu.
    tools: crate::panes::Tools,
    /// The question being answered, and the answer's composer.
    answering: Option<(Arc<str>, Entity<Composer>)>,
    /// The guard pause being given a new direction (Change approach), or
    /// the `ask` question being given the user's own answer, and its
    /// composer.
    directing: Option<(Arc<str>, Entity<Composer>)>,
    /// The options ticked in each open `ask` question that takes several.
    ticked: HashMap<Arc<str>, Vec<Arc<str>>>,
    /// Guard pause cards showing expandable trigger details, keyed by approval id.
    open_guard_pauses: HashSet<Arc<str>>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    redraw_due: Cell<Option<Instant>>,
    _subscriptions: Vec<Subscription>,
    _answer_subscription: Option<Subscription>,
    _direction_subscription: Option<Subscription>,
}

impl NeedsPanel {
    pub(crate) fn tools(&self) -> &crate::panes::Tools {
        &self.tools
    }

    pub fn new(deps: PaneDeps, orchestration: Option<Entity<Orchestration>>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(orchestration) = &orchestration {
            subscriptions.push(cx.observe(orchestration, |_, _, cx| cx.notify()));
            let session = orchestration.read(cx).session().clone();
            subscriptions.push(cx.observe(&session, |_, _, cx| cx.notify()));
        }
        Self {
            deps,
            tools: super::tools(orchestration.as_ref()),
            orchestration,
            answering: None,
            directing: None,
            ticked: HashMap::new(),
            open_guard_pauses: HashSet::new(),
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            redraw_due: Cell::new(None),
            _subscriptions: subscriptions,
            _answer_subscription: None,
            _direction_subscription: None,
        }
    }

    /// The queue as it stands.
    fn needs(&self, cx: &App) -> Vec<Need> {
        let Some(orchestration) = &self.orchestration else {
            return Vec::new();
        };
        let orchestration = orchestration.read(cx);
        let session = orchestration.session().read(cx);
        let approvals: Vec<&Approval> = session.approvals().collect();
        let workers: Vec<&str> = session.subagents().iter().map(|agent| agent.name.as_str()).collect();
        model::needs(&approvals, &orchestration.held_summary(), session.messages(), &workers)
    }

    fn respond(&self, approval: Arc<str>, option: Arc<str>, cx: &mut Context<Self>) {
        if let Some(orchestration) = &self.orchestration {
            let session = orchestration.read(cx).session().clone();
            session.update(cx, |session, cx| session.respond(approval, option, cx));
        }
    }

    fn answer_guard(&self, approval: Arc<str>, answer: GuardAnswer, cx: &mut Context<Self>) {
        if let Some(orchestration) = &self.orchestration {
            let session = orchestration.read(cx).session().clone();
            session.update(cx, |session, cx| session.answer_guard(approval, answer, cx));
        }
    }

    /// Open (or close) the field under approval `id`: a guard pause's
    /// "Change approach", or an `ask` question's own answer.
    fn toggle_direction(&mut self, id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.directing.as_ref().is_some_and(|(open, _)| *open == id) {
            self.directing = None;
            self._direction_subscription = None;
            cx.notify();
            return;
        }
        let Some(orchestration) = &self.orchestration else { return };
        let (deps, guard) = {
            let session = orchestration.read(cx).session().read(cx);
            let guard = session
                .approvals()
                .any(|approval| approval.id == id && approval.options.iter().any(|option| option.id.as_ref() == GUARD_CHANGE));
            (ComposerDeps { cwd: session.cwd().to_path_buf(), agent_name: session.title() }, guard)
        };
        let look = SteerBox { lines: 3, scale: 1., framed: true, icon: None };
        let input = cx.new(|cx| {
            let mut composer = Composer::steer_box(deps, look, window, cx);
            composer.set_placeholder(if guard { "What should it do instead?" } else { "Your answer…" }, window, cx);
            composer
        });
        let approval = id.clone();
        let subscription = cx.subscribe_in(&input, window, move |this, _, event: &ComposerEvent, _, cx| {
            if let ComposerEvent::Submit { text, .. } = event {
                if guard {
                    this.answer_guard(approval.clone(), GuardAnswer::ChangeApproach(text.clone()), cx);
                } else {
                    this.send_ask(approval.clone(), Some(text.as_str()), cx);
                }
                this.directing = None;
                this._direction_subscription = None;
                cx.notify();
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.directing = Some((id, input));
        self._direction_subscription = Some(subscription);
        cx.notify();
    }

    /// Tick or untick `option` of `ask` question `approval`.
    fn toggle_tick(&mut self, approval: Arc<str>, option: Arc<str>, cx: &mut Context<Self>) {
        let ticked = self.ticked.entry(approval).or_default();
        match ticked.iter().position(|known| *known == option) {
            Some(at) => {
                ticked.remove(at);
            }
            None => ticked.push(option),
        }
        cx.notify();
    }

    /// Answer `ask` question `approval` with the options ticked and `typed`;
    /// nothing when both are empty.
    fn send_ask(&mut self, approval: Arc<str>, typed: Option<&str>, cx: &mut Context<Self>) {
        let ticked = self.ticked.get(&approval).cloned().unwrap_or_default();
        let typed = typed.map(str::trim).filter(|text| !text.is_empty());
        if ticked.is_empty() && typed.is_none() {
            return;
        }
        self.ticked.remove(&approval);
        let picked: Vec<&str> = ticked.iter().map(|id| &**id).collect();
        self.respond(approval, ask_reply(&picked, typed), cx);
    }

    /// The Changes view on `worker`'s held change: its copy against what it
    /// started from, where Keep merges it and Undo throws it away.
    fn review(&self, worker: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(orchestration) = &self.orchestration else {
            return;
        };
        let orchestration = orchestration.read(cx);
        let lead = orchestration.session().clone();
        let (Some(held), Some(session), Some(agent_dir)) =
            (orchestration.held_of(worker).cloned(), lead.read(cx).session_id().cloned(), dove_agents::native::agent_dir())
        else {
            return;
        };
        let lead = lead.downgrade();
        let set = cx.new(|cx| ChangeSet::held(agent_dir, session, &held, lead, cx));
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_change_set(set, window, cx));
        });
    }

    fn merge(&self, worker: &str, discard: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(orchestration) = &self.orchestration {
            orchestration.update(cx, |orchestration, cx| {
                if discard { orchestration.discard(worker, window, cx) } else { orchestration.merge(worker, window, cx) }
            });
        }
    }

    /// Open (or close) the answer input under question `id`.
    fn toggle_answer(&mut self, id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        if self.answering.as_ref().is_some_and(|(open, _)| *open == id) {
            self.answering = None;
            self._answer_subscription = None;
            cx.notify();
            return;
        }
        let Some(orchestration) = &self.orchestration else { return };
        let deps = {
            let session = orchestration.read(cx).session().read(cx);
            ComposerDeps { cwd: session.cwd().to_path_buf(), agent_name: session.title() }
        };
        let look = SteerBox { lines: 4, scale: 1., framed: true, icon: None };
        let input = cx.new(|cx| {
            let mut composer = Composer::steer_box(deps, look, window, cx);
            composer.set_placeholder("Answer as the lead…", window, cx);
            composer
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &ComposerEvent, _, cx| {
            if let ComposerEvent::Submit { text, attachments, .. } = event {
                this.send_answer(text.clone(), attachments.clone(), cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.answering = Some((id, input));
        self._answer_subscription = Some(subscription);
        cx.notify();
    }

    fn send_answer(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        let (Some(orchestration), Some((id, _))) = (self.orchestration.clone(), self.answering.clone()) else {
            return;
        };
        orchestration.update(cx, |orchestration, cx| orchestration.answer(id, text, attachments, cx));
        self.answering = None;
        self._answer_subscription = None;
        cx.notify();
    }

    fn redraw_in(&self, after: Duration, cx: &Context<Self>) {
        let due = Instant::now() + after;
        if self.redraw_due.get().is_some_and(|scheduled| scheduled <= due) {
            return;
        }
        self.redraw_due.set(Some(due));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                this.redraw_due.set(None);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_need(
        &self,
        need: &Need,
        orchestration: &Orchestration,
        session: &AgentSession,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let subagents = session.subagents();
        let avatar = |name: Option<&str>| -> AnyElement {
            name.and_then(|name| avatar_of(subagents, name, 24., t)).unwrap_or_else(|| agent_logo(session.info(), px(24.), t))
        };
        let key = need.key();
        let row = match need {
            Need::Approval { id, worker }
                if session
                    .approvals()
                    .any(|approval| approval.id == *id && approval.options.iter().any(|option| option.id.as_ref() == GUARD_CHANGE)) =>
            {
                let approval = session.approvals().find(|approval| approval.id == *id)?.clone();
                if approval.expires_at.is_some() {
                    self.redraw_in(Duration::from_secs(1), cx);
                }
                let who = worker.as_deref().map_or_else(|| session.info().name.to_string(), str::to_string);
                let countdown = crate::panes::agent::guard_countdown_label(approval.expires_at, crate::panes::agent::guard_now_ms());
                let firing = session.guard_pause(&approval.id);
                let heading = match (firing, countdown.as_deref()) {
                    (Some(firing), Some(countdown)) => {
                        format!("Guard · {} · paused {who} · {countdown}", crate::panes::agent::guard_subject(firing))
                    }
                    (Some(firing), None) => format!("Guard · {} · paused {who}", crate::panes::agent::guard_subject(firing)),
                    (None, Some(countdown)) => format!("Guard · paused {who} · {countdown}"),
                    (None, None) => format!("Guard · paused {who}"),
                };
                let call = firing
                    .and_then(|f| f.tool.as_ref().or_else(|| f.dropped.as_ref().and_then(|d| d.items.first())))
                    .or(approval.tool.as_ref())
                    .and_then(|tool_id| {
                        session.items().iter().find_map(|item| match item {
                            dove_agents::Item::Tool(call) if &call.id == tool_id => Some(call),
                            _ => None,
                        })
                    });
                let details = firing
                    .map(|f| crate::panes::agent::guard_details(f, call))
                    .filter(|d| !d.is_empty())
                    .or_else(|| crate::panes::agent::guard_fallback_details(approval.detail.as_deref(), None));
                let details_open = details.is_some() && self.open_guard_pauses.contains(&approval.id);
                let toggle_id = approval.id.clone();
                let hover_bg = t.surface_hover;
                let details_toggle = details.is_some().then(|| {
                    let label = if details_open { "Hide details" } else { "Details" };
                    h_flex()
                        .id(ElementId::Name(format!("orchestration-guard-details-{key}").into()))
                        .flex_none()
                        .gap(px(3.))
                        .items_center()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(move |this| this.bg(hover_bg))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(label))
                        .child(
                            Icon::new(if details_open { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(px(12.))
                                .text_color(t.text_muted),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if !this.open_guard_pauses.remove(&toggle_id) {
                                this.open_guard_pauses.insert(toggle_id.clone());
                            }
                            cx.notify();
                        }))
                });
                let details_panel = details
                    .filter(|_| details_open)
                    .map(|details| div().w_full().pl(px(34.)).child(crate::panes::agent::render_guard_details(&details, t)));
                let changing = self.directing.as_ref().is_some_and(|(open, _)| *open == approval.id);
                let mut buttons: Vec<AnyElement> = Vec::new();
                for (ix, (option, label, primary)) in [
                    (GUARD_STOP, "Stop", false),
                    (GUARD_CHANGE, if changing { "Cancel" } else { "Change approach" }, false),
                    (GUARD_CONTINUE, "Continue", true),
                ]
                .into_iter()
                .enumerate()
                {
                    if !approval.options.iter().any(|known| known.id.as_ref() == option) {
                        continue;
                    }
                    let approval_id = approval.id.clone();
                    let button = action_button(("orchestration-guard", ix), label, primary, t)
                        .tab_index(0)
                        .child(crate::panes::agent::guard_probe(format!("needs-{option}")));
                    buttons.push(if option == GUARD_CHANGE {
                        button
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_direction(approval_id.clone(), window, cx)),
                            )
                            .into_any_element()
                    } else {
                        let answer = if option == GUARD_STOP { GuardAnswer::Stop } else { GuardAnswer::Continue };
                        button
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.answer_guard(approval_id.clone(), answer.clone(), cx)),
                            )
                            .into_any_element()
                    });
                }
                v_flex()
                    .id(ElementId::Name(format!("orchestration-need-{key}").into()))
                    .w_full()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(t.warning.opacity(0.10))
                    .child(
                        h_flex().w_full().items_start().gap(px(10.)).child(avatar(worker.as_deref())).child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap(px(5.))
                                        .items_center()
                                        .child(Icon::new(IconName::ShieldQuestionMark).size(px(12.)).text_color(t.warning))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.warning)
                                                .child(heading),
                                        )
                                        .children(details_toggle),
                                )
                                .when(!approval.title.starts_with("Guard"), |column| {
                                    column.child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .child(approval.title.clone()),
                                    )
                                })
                                .children(
                                    (!details_open)
                                        .then(|| {
                                            approval.detail.clone().map(|detail| {
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_family(t.mono_font.clone())
                                                    .text_color(t.text_muted)
                                                    .child(model::first_line(&detail).to_string())
                                            })
                                        })
                                        .flatten(),
                                ),
                        ),
                    )
                    .children(details_panel)
                    .child(h_flex().w_full().flex_wrap().justify_end().gap(px(6.)).pl(px(34.)).children(buttons))
            }
            Need::Approval { id, worker }
                if session.approvals().any(|approval| {
                    approval.id == *id
                        && approval.options.iter().any(|option| matches!(option.kind, ApprovalKind::Pick | ApprovalKind::Typed))
                }) =>
            {
                let approval = session.approvals().find(|approval| approval.id == *id)?.clone();
                let who = worker.as_deref().map_or_else(|| session.info().name.to_string(), str::to_string);
                let typing = self.directing.as_ref().is_some_and(|(open, _)| *open == approval.id);
                let ticked = self.ticked.get(&approval.id).cloned().unwrap_or_default();
                let several = approval.options.iter().any(|option| option.kind == ApprovalKind::Pick);
                let mut buttons: Vec<AnyElement> = Vec::new();
                for (ix, option) in approval.options.iter().enumerate() {
                    let (approval_id, option_id) = (approval.id.clone(), option.id.clone());
                    let element = ("orchestration-question", ix);
                    buttons.push(match option.kind {
                        ApprovalKind::Pick => {
                            let on = ticked.contains(&option.id);
                            action_button(element, option.label.clone(), false, t)
                                .when(on, |button| button.border_color(t.accent))
                                .child(Icon::new(if on { IconName::CircleCheck } else { IconName::Circle }).size(px(11.)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.toggle_tick(approval_id.clone(), option_id.clone(), cx)
                                }))
                                .into_any_element()
                        }
                        ApprovalKind::Typed => {
                            action_button(element, if typing { "Cancel".into() } else { option.label.clone() }, false, t)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.toggle_direction(approval_id.clone(), window, cx)
                                }))
                                .into_any_element()
                        }
                        _ => action_button(element, option.label.clone(), false, t)
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.respond(approval_id.clone(), option_id.clone(), cx)),
                            )
                            .into_any_element(),
                    });
                }
                if several && !typing {
                    let approval_id = approval.id.clone();
                    let send = action_button("orchestration-question-send", "Send", true, t);
                    buttons.push(if ticked.is_empty() {
                        send.opacity(0.5).cursor_default().into_any_element()
                    } else {
                        send.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.send_ask(approval_id.clone(), None, cx)))
                            .into_any_element()
                    });
                }
                v_flex()
                    .id(ElementId::Name(format!("orchestration-need-{key}").into()))
                    .w_full()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(t.warning.opacity(0.10))
                    .child(
                        h_flex().w_full().items_start().gap(px(10.)).child(avatar(worker.as_deref())).child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(format!("{who}: {}", approval.title)),
                                )
                                .children(
                                    approval.detail.clone().map(|detail| div().text_size(px(11.5)).text_color(t.text_muted).child(detail)),
                                ),
                        ),
                    )
                    .child(h_flex().w_full().flex_wrap().justify_end().gap(px(6.)).pl(px(34.)).children(buttons))
            }
            Need::Approval { id, worker } => {
                let approval = session.approvals().find(|approval| approval.id == *id)?.clone();
                let who = worker.as_deref().map_or_else(|| session.info().name.to_string(), str::to_string);
                let (asks, detail, command) = model::approval_text(&approval.title, approval.detail.as_deref());
                let title = if command { format!("{who} {asks}") } else { format!("{who}: {asks}") };
                // A command of several lines is allowed in the Agents panel,
                // where its card shows all of it: here Deny or Open.
                let whole = !command || detail.as_deref().is_none_or(|detail| !detail.contains('\n'));
                let detail = if command { detail.map(|detail| crate::tasks::command_shown(&detail)) } else { detail };
                let mut options: Vec<(usize, &dove_agents::ApprovalOption)> = approval
                    .options
                    .iter()
                    .enumerate()
                    .filter(|(_, option)| whole || !matches!(option.kind, ApprovalKind::AllowOnce | ApprovalKind::AllowAlways))
                    .collect();
                // The frame's order: refuse, always, then the one that unblocks.
                options.sort_by_key(|(ix, option)| {
                    let rank = match option.kind {
                        ApprovalKind::RejectOnce | ApprovalKind::RejectAlways => 0,
                        ApprovalKind::AllowAlways => 1,
                        ApprovalKind::Choice | ApprovalKind::Pick | ApprovalKind::Typed => 2,
                        ApprovalKind::AllowOnce => 3,
                    };
                    (rank, *ix)
                });
                // The one that unblocks (Allow once) is primary. A question
                // made only of choices (a paused budget's "Continue up to
                // $0.22 / $0.30") puts its first, smallest step forward, as
                // the run view's strip does.
                let primary = options
                    .iter()
                    .rev()
                    .find(|(_, option)| matches!(option.kind, ApprovalKind::AllowOnce))
                    .or_else(|| options.iter().find(|(_, option)| matches!(option.kind, ApprovalKind::Choice)))
                    .map(|(ix, _)| *ix);
                // Three options or long labels ("Continue up to $0.22", a
                // paused budget's) don't fit beside the text in a narrow
                // block: they go on a line of their own under it.
                let stacked = options.len() > 2 || options.iter().any(|(_, option)| option.label.chars().count() > 16);
                let mut buttons = options
                    .into_iter()
                    .map(|(ix, option)| {
                        let (approval_id, option_id) = (approval.id.clone(), option.id.clone());
                        action_button(("orchestration-option", ix), option.label.clone(), Some(ix) == primary, t)
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.respond(approval_id.clone(), option_id.clone(), cx)),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<_>>();
                if !whole {
                    let (session, approval_id) = (orchestration.session().clone(), approval.id.clone());
                    buttons.push(
                        action_button("orchestration-open", "Open", true, t)
                            .on_click(move |_, window, cx| {
                                crate::panes::agents_panel::show_request(session.clone(), approval_id.clone(), window, cx)
                            })
                            .into_any_element(),
                    );
                }
                if stacked {
                    // A paused Flock flow run's question shows what it has
                    // spent now, as the run view's strip does (the text the
                    // runtime raised it with is the total at that moment).
                    let spent = session
                        .flow()
                        .and_then(|flow| flow.run.as_ref())
                        .filter(|run| run.live() && run.budget == dove_agents::BudgetState::Paused)
                        .map(|run| match run.limit_usd {
                            Some(limit) => format!(
                                "Spent {} of {} budget · its agents wait until you answer",
                                crate::agents::usd(run.spent_usd),
                                crate::agents::usd(limit)
                            ),
                            None => format!("Spent {} · its agents wait until you answer", crate::agents::usd(run.spent_usd)),
                        });
                    let detail = spent.or(detail);
                    v_flex()
                        .id(ElementId::Name(format!("orchestration-need-{key}").into()))
                        .w_full()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(t.warning.opacity(0.10))
                        .child(
                            h_flex().w_full().items_start().gap(px(10.)).child(avatar(worker.as_deref())).child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                                    .children(detail.map(|detail| {
                                        div().text_size(px(11.5)).text_color(t.text_muted).child(model::first_line(&detail).to_string())
                                    })),
                            ),
                        )
                        .child(h_flex().w_full().flex_wrap().justify_end().gap(px(6.)).pl(px(34.)).children(buttons))
                } else {
                    item_row(&key, avatar(worker.as_deref()), title, detail, command, t).bg(t.warning.opacity(0.10)).children(buttons)
                }
            }
            Need::Merge { worker, clean } => {
                let held = orchestration.held_of(worker)?;
                let busy = orchestration.is_busy(worker);
                let counts = format!("+{} −{} in {}", held.added, held.removed, files_label(held.files.len()));
                let (title, detail) = if *clean {
                    (format!("{worker} is ready to merge"), format!("w/{worker} · {counts}"))
                } else {
                    (format!("{worker}'s change conflicts with yours"), format!("w/{worker} · {counts} · your tree is untouched"))
                };
                let review = {
                    let worker = worker.clone();
                    action_button(("orchestration-review", name_id(worker.as_ref())), "Review diff", false, t)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.review(&worker, window, cx)))
                };
                let settle = {
                    let worker = worker.clone();
                    let discard = !*clean;
                    let label = match (busy, discard) {
                        (true, false) => "Merging…",
                        (true, true) => "Discarding…",
                        (false, false) => "Merge",
                        (false, true) => "Discard",
                    };
                    let button = action_button(("orchestration-merge", name_id(worker.as_ref())), label, !discard, t);
                    if busy {
                        button.opacity(0.6).cursor_default()
                    } else {
                        button.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.merge(&worker, discard, window, cx)))
                    }
                };
                item_row(&key, avatar(Some(&**worker)), title, Some(detail), false, t).bg(t.well_bg).child(review).child(settle)
            }
            Need::Question { id, from } => {
                let message = session.messages().iter().find(|message| message.id == *id)?;
                let body = format!("\u{201c}{}\u{201d}", model::first_line(&message.body));
                let open = self.answering.as_ref().is_some_and(|(answering, _)| answering == id);
                let id = id.clone();
                let answer = action_button(("orchestration-answer", name_id(&id)), if open { "Cancel" } else { "Answer" }, false, t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_answer(id.clone(), window, cx)));
                item_row(&key, avatar(Some(&**from)), format!("{from} asked a question"), Some(body), false, t).bg(t.well_bg).child(answer)
            }
        };
        let answer_input = match need {
            Need::Question { id, .. } => {
                self.answering.as_ref().filter(|(answering, _)| answering == id).map(|(_, input)| self.render_answer(input))
            }
            Need::Approval { id, .. } => {
                self.directing.as_ref().filter(|(directing, _)| directing == id).map(|(_, input)| self.render_answer(input))
            }
            _ => None,
        };
        let element = v_flex().w_full().gap(px(6.)).child(row).children(answer_input);
        let period = motion::duration(ENTER, cx);
        Some(if period.is_zero() {
            element.into_any_element()
        } else {
            element
                .with_animation(ElementId::Name(format!("orchestration-enter-{key}").into()), Animation::new(period), |row, t| {
                    let eased = 1. - (1. - t).powi(3);
                    row.opacity(eased).mt(px(8. * (1. - eased)))
                })
                .into_any_element()
        })
    }

    fn render_answer(&self, input: &Entity<Composer>) -> AnyElement {
        div().w_full().pl(px(46.)).pr(px(12.)).child(input.clone()).into_any_element()
    }
}

/// A queue row (`q-…`): avatar, title over a muted detail (mono for a
/// command), then the caller's buttons at the end.
fn item_row(key: &str, avatar: AnyElement, title: String, detail: Option<String>, mono: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(ElementId::Name(format!("orchestration-need-{key}").into()))
        .w_full()
        .min_h(px(48.))
        .gap(px(10.))
        .px(px(12.))
        .py(px(6.))
        .rounded(px(10.))
        .child(avatar)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .w_full()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(SharedString::from(title)),
                )
                .children(detail.map(|detail| {
                    // A command shows whole, wrapped: its answers cover all of it.
                    div()
                        .w_full()
                        .when(!mono, |detail| detail.overflow_hidden().text_ellipsis().whitespace_nowrap())
                        .when(mono, |detail| detail.font_family(t.mono_font.clone()))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(SharedString::from(model::first_line(&detail).to_string()))
                })),
        )
}

/// A number for a button id from a name.
fn name_id(name: &str) -> usize {
    name.bytes().fold(5381usize, |hash, byte| hash.wrapping_mul(33) ^ byte as usize)
}

impl EventEmitter<PanelEvent> for NeedsPanel {}

impl Focusable for NeedsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for NeedsPanel {
    fn panel_name(&self) -> &'static str {
        NEEDS_PANEL
    }

    fn visible(&self, _: &App) -> bool {
        self.orchestration.is_some()
    }

    fn on_added_to(&mut self, _: WeakEntity<gpui_kit::component::dock::TabGroup>, window: &mut Window, cx: &mut Context<Self>) {
        if self.orchestration.is_none() {
            remove_later(&self.deps, cx.entity(), window, cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(NEEDS_PANEL)
    }
}

impl Panel for NeedsPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(SharedString::new_static("Needs you"))
    }

    /// "Needs you · 2 items".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.needs(cx).len();
        let meta = match count {
            0 => "nothing waiting".to_string(),
            1 => "1 item".to_string(),
            n => format!("{n} items"),
        };
        header_title(IconName::CheckCheck, "Needs you", Some(meta.into()), &t)
    }

    /// Flock's review setting, and a fresh look at the held changes.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let Some(orchestration) = self.orchestration.clone() else {
            return menu;
        };
        let hold = orchestration.read(cx).hold_review();
        let refresh = orchestration.downgrade();
        let menu = menu.item(PopupMenuItem::new("Check held changes again").icon(IconName::RefreshCw).on_click(move |_, _, cx| {
            let _ = refresh.update(cx, |orchestration, cx| orchestration.refresh(cx));
        }));
        match hold {
            Some(hold) => {
                let toggle = orchestration.downgrade();
                menu.item(PopupMenuItem::new("Hold isolated changes for review").checked(hold).on_click(move |_, window, cx| {
                    let _ = toggle.update(cx, |orchestration, cx| orchestration.set_hold_review(!hold, window, cx));
                }))
            }
            None => menu,
        }
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for NeedsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root =
            div().id("orchestration-needs").track_focus(&self.focus_handle).size_full().font_family(t.ui_font.clone()).text_color(t.text);
        let Some(orchestration) = self.orchestration.clone() else {
            return root;
        };
        let needs = self.needs(cx);
        // A question answered elsewhere closes its input.
        if let Some((id, _)) = &self.answering
            && !needs.iter().any(|need| matches!(need, Need::Question { id: open, .. } if open == id))
        {
            self.answering = None;
            self._answer_subscription = None;
        }
        if let Some((id, _)) = &self.directing
            && !needs.iter().any(|need| matches!(need, Need::Approval { id: open, .. } if open == id))
        {
            self.directing = None;
            self._direction_subscription = None;
        }
        // Ticks and expanded guard details of an approval answered elsewhere go with it.
        self.ticked.retain(|id, _| needs.iter().any(|need| matches!(need, Need::Approval { id: open, .. } if open == id)));
        self.open_guard_pauses.retain(|id| needs.iter().any(|need| matches!(need, Need::Approval { id: open, .. } if open == id)));
        if needs.is_empty() {
            return root.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(Icon::new(IconName::CheckCheck).size(px(20.)).text_color(t.line_number))
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Nothing needs you right now")),
            );
        }
        let rows: Vec<AnyElement> = {
            let orchestration = orchestration.read(cx);
            let session = orchestration.session().read(cx);
            needs.iter().filter_map(|need| self.render_need(need, orchestration, session, &t, cx)).collect()
        };
        root.child(
            div()
                .id("orchestration-needs-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(v_flex().w_full().gap(px(8.)).px(px(10.)).py(px(8.)).children(rows)),
        )
    }
}
