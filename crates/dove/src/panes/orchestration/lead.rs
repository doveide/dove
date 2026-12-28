//! The lead's block of the orchestration view (`pane-orchestrator`): the
//! prompt that started the run and the lead's answer, the plan as numbered
//! rows with a status icon each, the compact worker list (`spawn`), the
//! "Watching N workers" line, and the steer input.

use std::{sync::Arc, time::Instant};

use dove_agents::{Attachment, Item, ToolKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    LEAD_PANEL, Orchestration, avatar_of,
    model::{self, Step},
    phase_color,
};
use crate::{
    agents::AgentSession,
    display_fmt::{format_cost, format_spaced_elapsed},
    kit::{
        agent::context_bar,
        brand::{agent_logo, flock_logo},
    },
    motion,
    panes::{
        PaneDeps,
        agent::composer::{Composer, ComposerDeps, ComposerEvent, SteerBox},
        common::remove_later,
    },
    theme::{Tokens, tokens},
};

/// The lead's answer is cut here, so a long one doesn't push the plan away.
const ANSWER_CHARS: usize = 600;
/// The prompt bubble's text, likewise.
const PROMPT_CHARS: usize = 400;
/// One cycle of the working line's dots.
const DOTS_CYCLE: std::time::Duration = std::time::Duration::from_millis(1200);

pub struct LeadPanel {
    deps: PaneDeps,
    orchestration: Option<Entity<Orchestration>>,
    /// "Hold isolated changes for review", in the ⋯ menu.
    tools: crate::panes::Tools,
    /// The steer input: the chat's composer, `@worker` offered.
    composer: Entity<Composer>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    /// The view of a project with no run: says so (it stays when restored).
    empty: bool,
    /// Whether the steer box says the task waits for a free slot.
    held: bool,
    _subscriptions: Vec<Subscription>,
}

impl LeadPanel {
    /// The block of `orchestration`; `None` only for one restored from a
    /// saved layout, which removes itself.
    pub fn new(deps: PaneDeps, orchestration: Option<Entity<Orchestration>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer_deps = match orchestration.as_ref().map(|orchestration| orchestration.read(cx).session().read(cx)) {
            Some(session) => ComposerDeps { cwd: session.cwd().to_path_buf(), agent_name: session.title() },
            None => ComposerDeps { cwd: deps.project.read(cx).root().to_path_buf(), agent_name: "the lead".into() },
        };
        let look = SteerBox { lines: 4, scale: 1., framed: true, icon: None };
        let composer = cx.new(|cx| {
            let mut composer = Composer::steer_box(composer_deps, look, window, cx);
            composer.set_placeholder(steer_placeholder(false), window, cx);
            composer
        });
        let mut subscriptions = vec![cx.subscribe_in(&composer, window, |this, _, event: &ComposerEvent, window, cx| {
            if let ComposerEvent::Submit { text, attachments, .. } = event {
                this.submit(text.clone(), attachments.clone(), window, cx);
            }
        })];
        if let Some(orchestration) = &orchestration {
            subscriptions.push(cx.observe(orchestration, |_, _, cx| cx.notify()));
            let session = orchestration.read(cx).session().clone();
            subscriptions.push(cx.observe(&session, |this, _, cx| {
                this.sync_mentions(cx);
                cx.notify();
            }));
        }
        let mut this = Self {
            deps,
            tools: super::tools(orchestration.as_ref()),
            orchestration,
            composer,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            empty: false,
            held: false,
            _subscriptions: subscriptions,
        };
        this.sync_mentions(cx);
        this
    }

    pub(crate) fn tools(&self) -> &crate::panes::Tools {
        &self.tools
    }

    /// The block of a project with no run, saying so.
    pub fn empty(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self { empty: true, ..Self::new(deps, None, window, cx) }
    }

    /// The composer offers the run's workers after an `@`.
    fn sync_mentions(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else { return };
        let names: Vec<SharedString> = session.read(cx).subagents().iter().map(|agent| SharedString::from(agent.name.clone())).collect();
        self.composer.update(cx, |composer, cx| composer.set_mentions(names, cx));
    }

    pub fn session<'a>(&self, cx: &'a App) -> Option<&'a Entity<AgentSession>> {
        Some(self.orchestration.as_ref()?.read(cx).session())
    }

    /// Focus the steer input.
    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        self.composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Send what the composer gave: `@worker text` to that worker,
    /// anything else to all, the attachments with it.
    fn submit(&mut self, text: String, attachments: Vec<Attachment>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(orchestration) = self.orchestration.clone() else {
            self.composer.update(cx, |composer, cx| composer.restore(text, attachments, window, cx));
            return;
        };
        // A held task has no lead to steer yet: sent now, it would start
        // as a second task past the wait.
        if crate::ai::queue::held(orchestration.read(cx).session(), cx).is_some() {
            self.composer.update(cx, |composer, cx| composer.restore(text, attachments, window, cx));
            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, steer_placeholder(true));
            return;
        }
        let names: Vec<String> = orchestration.read(cx).session().read(cx).subagents().iter().map(|agent| agent.name.clone()).collect();
        let workers: Vec<&str> = names.iter().map(String::as_str).collect();
        let (worker, body) = match model::parse_steer(&text, &workers) {
            model::Steer::One(worker, body) => (Some(worker), body),
            model::Steer::All(body) => (None, body),
        };
        if body.is_empty() && attachments.is_empty() {
            // `@worker` alone: nothing to tell it yet.
            self.composer.update(cx, |composer, cx| composer.restore(text, attachments, window, cx));
            return;
        }
        orchestration.update(cx, |orchestration, cx| orchestration.steer(worker, body, attachments, cx));
    }

    fn open_worker(&self, name: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx).cloned() else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, Some(name), window, cx));
        });
    }

    fn render_body(&self, session: &AgentSession, t: &Tokens, window: &mut Window, cx: &Context<Self>) -> Div {
        let items = session.items();
        let prompt_at = prompt_index(items);
        let prompt = prompt_at.and_then(|ix| match &items[ix] {
            Item::User { text, .. } => Some(clip(text, PROMPT_CHARS)),
            _ => None,
        });
        let answer = prompt_at.and_then(|ix| {
            items[ix + 1..].iter().find_map(|item| match item {
                Item::Assistant { text, .. } if !text.trim().is_empty() => Some(clip(text, ANSWER_CHARS)),
                _ => None,
            })
        });
        let plan = items.iter().rev().find_map(|item| match item {
            Item::Plan { entries, .. } => Some(entries.as_slice()),
            _ => None,
        });
        let subagents = session.subagents();
        let rows = model::plan_rows(session.board(), plan, subagents, !session.is_working());

        let mut body = v_flex().w_full().gap(px(12.));
        if prompt.is_none() && rows.is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .pt(px(24.))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child("Give the lead a task below; it splits the work among workers."),
            );
        }
        if let Some(prompt) = prompt {
            body = body.child(
                h_flex().w_full().justify_end().child(
                    div()
                        .max_w(px(380. + 28.))
                        .px(px(14.))
                        .py(px(9.))
                        .rounded(px(14.))
                        .bg(t.raised_bg)
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(t.text)
                        .child(prompt),
                ),
            );
        }
        if let Some(answer) = answer {
            // The lead writes markdown (bold, code, lists): drawn as such,
            // not as raw asterisks and backticks.
            let base = Some(session.cwd().to_path_buf());
            let text_view = crate::markdown_links::wire(
                gpui_kit::component::text::TextView::markdown("orchestration-lead-answer", answer).selectable(true),
                base,
                Some(self.deps.workspace.clone()),
            );
            body = body.child(div().w_full().text_size(px(13.)).line_height(px(20.)).text_color(t.text).child(text_view));
        }
        for (ix, row) in rows.iter().enumerate() {
            body = body.child(self.render_plan_row(ix, row, subagents, t));
        }
        if !subagents.is_empty() {
            body = body.child(self.render_workers(session, t, cx));
        }
        if let Some(line) = self.render_working(session, t, window, cx) {
            body = body.child(line);
        }
        if let Some(orchestration) = &self.orchestration {
            for (ix, steered) in orchestration.read(cx).steered().iter().enumerate() {
                let running = steered.revives
                    && subagents
                        .iter()
                        .any(|agent| agent.name.eq_ignore_ascii_case(&steered.to) && crate::agents::is_running(&agent.status));
                body = body.child(render_steered(ix, steered, running, t));
            }
        }
        body
    }

    /// `plan-1`: the number, the worker's avatar, the title and its icon.
    fn render_plan_row(&self, ix: usize, row: &model::PlanRow, subagents: &[dove_agents::Subagent], t: &Tokens) -> Div {
        let (icon, color) = match row.step {
            Step::Open => (IconName::Circle, t.line_number),
            Step::Doing => (IconName::Timer, t.warning),
            Step::Done => (IconName::CircleCheck, t.status_done),
            Step::Dropped => (IconName::CircleX, t.text_muted),
        };
        let avatar = row.worker.as_deref().and_then(|name| avatar_of(subagents, name, 18., t));
        h_flex()
            .flex_none()
            .w_full()
            .h(px(30.))
            .gap(px(9.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(t.well_bg)
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(SharedString::from((ix + 1).to_string())),
            )
            .children(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .text_color(if row.step == Step::Dropped { t.text_muted } else { t.text })
                    .when(row.step == Step::Dropped, |title| title.line_through())
                    .child(SharedString::from(row.title.clone())),
            )
            .child(Icon::new(icon).size(px(13.)).text_color(color))
    }

    /// `spawn`: "Task · N workers · role role · $total", then a row per
    /// worker (dot, avatar, name, context bar, cost, time).
    fn render_workers(&self, session: &AgentSession, t: &Tokens, cx: &Context<Self>) -> Stateful<Div> {
        let subagents = session.subagents();
        let total: f64 = subagents.iter().filter_map(|agent| agent.usage.cost_usd).sum();
        let roles: Vec<&str> = subagents.iter().filter_map(|agent| agent.role.as_deref()).collect();
        let role = match roles.first() {
            Some(first) if roles.iter().all(|role| role == first) => format!("{first} role"),
            Some(_) => "mixed roles".into(),
            None => "default role".into(),
        };
        let count = if subagents.len() == 1 { "1 worker".to_string() } else { format!("{} workers", subagents.len()) };
        let order = model::list_order(subagents, |id| session.subagent_span(id).map(|(start, _)| start));
        let now = Instant::now();
        let mut card = v_flex()
            .id("orchestration-spawn")
            .flex_none()
            .w_full()
            .gap(px(4.))
            .px(px(12.))
            .py(px(9.))
            .rounded(px(10.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.border)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(Icon::new(IconName::Layers).size(px(13.)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Task"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(format!("{count} · {role}"))),
                    )
                    .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text).child(format_cost(total))),
            );
        for ix in order {
            let agent = &subagents[ix];
            let phase = model::phase(agent);
            let elapsed = session
                .subagent_span(&agent.id)
                .map(|(start, end)| end.unwrap_or(now).saturating_duration_since(start))
                .map(model::span_label)
                .unwrap_or_default();
            let cost = agent.usage.cost_usd.map(format_cost).unwrap_or_else(|| "—".into());
            let name: Arc<str> = agent.name.as_str().into();
            let hover = t.hover_bg;
            card = card.child(
                h_flex()
                    .id(("orchestration-worker", ix))
                    .w_full()
                    .h(px(24.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .managed_tooltip(|window, cx| Tooltip::new("Watch this worker").build(window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_worker(name.clone(), window, cx)))
                    .child(div().flex_none().size(px(7.)).rounded_full().bg(phase_color(phase, t)))
                    .child(flock_logo(px(18.), t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text)
                            .child(SharedString::from(agent.name.clone())),
                    )
                    .child(context_bar(("orchestration-ctx", ix), agent.usage.context_used, 30., t))
                    .child(
                        div()
                            .flex_none()
                            .w(px(44.))
                            .text_right()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(cost),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(44.))
                            .text_right()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(SharedString::from(elapsed)),
                    ),
            );
        }
        card
    }

    /// "● ● ●  Watching 3 workers  4m 12s" while workers run; how long the
    /// run took once they all finished.
    fn render_working(&self, session: &AgentSession, t: &Tokens, _: &mut Window, cx: &App) -> Option<Div> {
        let subagents = session.subagents();
        let spans: Vec<_> = subagents.iter().filter_map(|agent| session.subagent_span(&agent.id)).collect();
        let start = spans.iter().map(|(start, _)| *start).min()?;
        let tally = model::tally(subagents);
        let running = tally.running;
        let end = if running > 0 { Instant::now() } else { spans.iter().filter_map(|(_, end)| *end).max()? };
        let clock = format_spaced_elapsed(end.saturating_duration_since(start));
        let label = if running > 0 {
            if running == 1 { "Watching 1 worker".to_string() } else { format!("Watching {running} workers") }
        } else {
            tally.settled()
        };
        Some(
            h_flex()
                .flex_none()
                .gap(px(6.))
                .when(running > 0, |line| line.child(dots(t, cx)).child(div().w(px(6.))))
                // Cut off by dove's closing, they wait for Resume: not a finish.
                .when(running == 0 && tally.interrupted > 0, |line| {
                    line.child(Icon::new(IconName::CirclePause).size(px(13.)).text_color(t.warning))
                })
                .when(running == 0 && tally.interrupted == 0, |line| {
                    line.child(Icon::new(IconName::CircleCheck).size(px(13.)).text_color(t.status_done))
                })
                .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(SharedString::from(label)))
                .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(clock))),
        )
    }
}

/// The prompt that started the run: the last user-written prompt before the
/// latest `task` call, else the latest; runtime-injected reminders and dove's
/// own Resume prompt (`GO_ON`) are skipped so resuming never hides the real
/// task prompt.
fn prompt_index(items: &[Item]) -> Option<usize> {
    let task_at = items.iter().rposition(|item| matches!(item, Item::Tool(call) if call.kind == ToolKind::Task));
    let typed = |item: &Item| matches!(item, Item::User { text, .. } if !crate::panes::agent::turns::is_injected(text));
    let substantive = |item: &Item| {
        matches!(
            item,
            Item::User { text, .. } if !crate::panes::agent::turns::is_injected(text) && text.trim() != crate::tasks::GO_ON
        )
    };
    let head = &items[..task_at.unwrap_or(items.len())];
    head.iter()
        .rposition(substantive)
        .or_else(|| items.iter().rposition(substantive))
        .or_else(|| head.iter().rposition(typed))
        .or_else(|| items.iter().rposition(typed))
}

/// `text` trimmed and cut to `max` characters, with an ellipsis when cut.
/// A message sent from the steer box: "You → @worker", its text, and
/// whether it reached the worker yet (or is currently running again).
fn render_steered(ix: usize, steered: &model::Steered, running: bool, t: &Tokens) -> Stateful<Div> {
    let (state, color) = if running {
        ("Running…", t.accent)
    } else if steered.delivered {
        ("Delivered", t.status_done)
    } else {
        ("Sending…", t.text_muted)
    };
    v_flex()
        .id(("orchestration-steered", ix))
        .w_full()
        .gap(px(3.))
        .px(px(12.))
        .py(px(8.))
        .rounded(px(10.))
        .border_1()
        .border_color(t.border)
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .text_size(px(12.))
                .child(div().flex_1().min_w_0().text_color(t.text_secondary).child(steered.heading()))
                .child(div().flex_none().text_color(color).child(state)),
        )
        .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(clip(&steered.text, PROMPT_CHARS)))
}

/// The steer box's placeholder: while the task waits for a free slot it
/// has nothing to steer, and a prompt typed there would be a second task.
fn steer_placeholder(held: bool) -> &'static str {
    if held { "Starts when a slot frees up" } else { "Steer all workers, or @worker to steer one…" }
}

/// The project folder's name: `minecraft-clone`.
fn project_name(cwd: &std::path::Path) -> Option<String> {
    cwd.file_name().map(|name| name.to_string_lossy().into_owned())
}

fn clip(text: &str, max: usize) -> SharedString {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()).into(),
        None => SharedString::from(text.to_string()),
    }
}

/// The working line's three clay dots (`d1`–`d3`), fading in a wave.
fn dots(t: &Tokens, cx: &App) -> AnyElement {
    let cycle = motion::duration(DOTS_CYCLE, cx);
    let accent = t.accent;
    const REST: [f32; 3] = [1., 0.6, 0.333];
    h_flex()
        .flex_none()
        .gap(px(4.))
        .children((0..3u64).map(move |dot| {
            let base = div().size(px(6.)).rounded_full().bg(accent);
            if cycle.is_zero() {
                base.opacity(REST[dot as usize]).into_any_element()
            } else {
                base.with_animation(
                    ElementId::NamedInteger("orchestration-dot".into(), dot),
                    Animation::new(cycle).repeat(),
                    move |dot_el, t| {
                        let phase = (t - dot as f32 / 3.).rem_euclid(1.);
                        let wave = 0.5 + 0.5 * (phase * std::f32::consts::TAU).cos();
                        dot_el.opacity(0.333 + 0.667 * wave)
                    },
                )
                .into_any_element()
            }
        }))
        .into_any_element()
}

impl EventEmitter<PanelEvent> for LeadPanel {}

impl Focusable for LeadPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for LeadPanel {
    fn panel_name(&self) -> &'static str {
        LEAD_PANEL
    }

    fn visible(&self, _: &App) -> bool {
        self.orchestration.is_some() || self.empty
    }

    fn on_added_to(&mut self, _: WeakEntity<gpui_kit::component::dock::TabGroup>, window: &mut Window, cx: &mut Context<Self>) {
        if self.orchestration.is_none() && !self.empty {
            remove_later(&self.deps, cx.entity(), window, cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(LEAD_PANEL)
    }
}

impl Panel for LeadPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(match self.session(cx) {
            Some(session) => SharedString::from(session.read(cx).info().name.to_string()),
            None => SharedString::new_static("Orchestrator"),
        })
    }

    /// The lead's logo and name, then "orchestrator · lead role".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // The project the run is of (its root, not a task's worktree) and
        // its task: the window may show another.
        let role = self.session(cx).map(|session| {
            let project = project_name(self.deps.project.read(cx).root()).unwrap_or_else(|| "this project".into());
            format!("{project} · {}", crate::tasks::title_of(session, cx))
        });
        let session = self.session(cx).map(|session| session.read(cx));
        h_flex()
            .gap(px(8.))
            .min_w_0()
            .overflow_hidden()
            .children(session.map(|session| agent_logo(session.info(), px(22.), &t)))
            .child(div().flex_none().whitespace_nowrap().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(
                session.map_or_else(
                    || SharedString::new_static("Orchestrator"),
                    |session| SharedString::from(session.info().name.to_string()),
                ),
            ))
            .children(role.map(|role| {
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(role)
            }))
    }

    /// The run's cost so far: the lead's and every worker's.
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let session = self.session(cx)?.read(cx);
        let workers: f64 = session.subagents().iter().filter_map(|agent| agent.usage.cost_usd).sum();
        let lead = session.usage().cost_usd;
        if lead.is_none() && workers == 0. {
            return None;
        }
        let t = tokens(cx);
        Some(
            div()
                .flex_none()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(t.pill_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                .child(format_cost(lead.unwrap_or(0.) + workers)),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for LeadPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root =
            v_flex().id("orchestration-lead").track_focus(&self.focus_handle).size_full().font_family(t.ui_font.clone()).text_color(t.text);
        let Some(session) = self.session(cx).cloned() else {
            if !self.empty {
                return root;
            }
            let project = project_name(self.deps.project.read(cx).root()).unwrap_or_else(|| "this project".into());
            return root.items_center().justify_center().px(px(24.)).child(
                div()
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child(format!("No task with agents in {project}: start one to orchestrate it here.")),
            );
        };
        let held = crate::ai::queue::held(&session, cx);
        if held.is_some() != self.held {
            self.held = held.is_some();
            let placeholder = steer_placeholder(self.held);
            self.composer.update(cx, |composer, cx| composer.set_placeholder(placeholder, window, cx));
        }
        // Held for a free slot: its prompt and why it waits, as its chat.
        let body = match held {
            Some(held) => v_flex().w_full().child(crate::panes::agents_panel::held_card(held, &session, &t)),
            None => self.render_body(session.read(cx), &t, window, cx),
        };
        let composer = self.composer.clone();
        root.child(
            div()
                .id("orchestration-lead-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .px(px(18.))
                .pt(px(14.))
                .pb(px(12.))
                .child(body),
        )
        .child(
            div()
                .flex_none()
                .w_full()
                .px(px(18.))
                .pb(px(14.))
                // Esc in the steer box only leaves the box (the next one
                // leaves the view): it never reaches a task's box as Stop.
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                        cx.stop_propagation();
                        this.focus_handle.focus(window, cx);
                    }
                }))
                .child(composer),
        )
    }
}

#[cfg(test)]
mod tests {
    use dove_agents::{Item, ToolCall, ToolKind, ToolStatus};

    use super::{prompt_index, steer_placeholder};

    #[test]
    fn a_held_tasks_steer_box_does_not_invite_a_second_task() {
        assert_eq!(steer_placeholder(true), "Starts when a slot frees up");
        assert!(steer_placeholder(false).starts_with("Steer all workers"));
    }

    #[test]
    fn resume_go_on_does_not_replace_the_original_task_prompt() {
        let task_call = Item::Tool(ToolCall {
            id: "t1".into(),
            title: "task".into(),
            kind: ToolKind::Task,
            status: ToolStatus::Done,
            input: None,
            output: String::new(),
            exit: None,
            duration: None,
            diff: None,
            locations: Vec::new(),
            card: None,
        });
        let items = vec![
            Item::User { id: "u1".into(), text: "Build gta6-rs with 4 workers".into(), attachments: Vec::new() },
            task_call.clone(),
            Item::User { id: "u2".into(), text: crate::tasks::GO_ON.into(), attachments: Vec::new() },
            task_call,
        ];
        assert_eq!(prompt_index(&items), Some(0));
    }
}
