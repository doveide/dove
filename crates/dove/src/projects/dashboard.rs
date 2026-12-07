//! All projects (live), frame 20644: every project at once. Projects with
//! something going on get a card — the question waiting on you with Deny,
//! Open and Allow once, its agents' rings or progress bars, a finished
//! agent's changes to review, its latest agent activity, its build and
//! tests, what it spent — and the quiet ones line up under Idle with "Open
//! or clone a project". Live, Grid and List lay the same projects out
//! differently. Clicking a project switches to it; the flight bar's
//! project chip (or Esc) goes back to the shown one.

use std::{path::PathBuf, rc::Rc};

use dove_agents::ApprovalKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ProjectShell, ProjectSwitcher, avatar,
    model::{self, DashboardView},
    status::{AgentRow, AgentState, ProjectStatus, secs_since},
};
use crate::{
    actions::{CommandPalette, ShowAgents},
    chrome::{
        agent_stack::{AgentStack, AgentStackEvent, agent_logo, format_cost},
        flight_bar::{BlockChip, ChipIcon, FlightBar, key_chip},
        top_strip::{TopStrip, TopStripInfo},
    },
    theme::{Tokens, tokens},
};

/// The frame's cards: 440 × 340 with 30px between them and around.
const CARD_WIDTH: f32 = 440.;
const CARD_HEIGHT: f32 = 340.;
const GUTTER: f32 = 30.;
/// Idle tiles: 290 × 60, 10px apart.
const IDLE_WIDTH: f32 = 290.;
const IDLE_GAP: f32 = 10.;
/// Activity rows on a card.
const EVENTS: usize = 4;
/// The chips of the dashboard's flight bar.
const CHIP_ALL: u64 = 1;
const CHIP_PROJECT: u64 = 2;

pub struct Dashboard {
    shell: WeakEntity<ProjectShell>,
    focus_handle: FocusHandle,
    agent_stack: Entity<AgentStack>,
    _subscriptions: Vec<Subscription>,
}

impl Dashboard {
    pub fn new(shell: WeakEntity<ProjectShell>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let agent_stack = cx.new(AgentStack::new);
        let subscriptions = vec![cx.subscribe_in(&agent_stack, window, |this, _, event: &AgentStackEvent, window, cx| {
            if matches!(event, AgentStackEvent::Open { .. }) {
                this.in_project(Box::new(ShowAgents), window, cx);
            }
        })];
        Self {
            shell,
            focus_handle: cx.focus_handle(),
            agent_stack,
            _subscriptions: subscriptions,
        }
    }

    /// Go back to the shown project and run `action` there.
    fn in_project(&mut self, action: Box<dyn Action>, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| shell.run_in_project(action, window, cx));
        });
    }
}

impl Focusable for Dashboard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Switch to the project at `root` (open it when it is a recent one).
fn go(shell: &WeakEntity<ProjectShell>, root: PathBuf, window: &mut Window, cx: &mut App) {
    let shell = shell.clone();
    window.defer(cx, move |window, cx| {
        let _ = shell.update(cx, |shell, cx| match shell.set.position(&root) {
            Some(ix) => shell.activate(ix, window, cx),
            None => shell.open(root, window, cx),
        });
    });
}

/// Switch to the project at `root`, then do `then` in its workspace.
fn in_project(
    shell: &WeakEntity<ProjectShell>,
    root: PathBuf,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut crate::workspace::Workspace, &mut Window, &mut Context<crate::workspace::Workspace>) + 'static,
) {
    let shell = shell.clone();
    window.defer(cx, move |window, cx| {
        let _ = shell.update(cx, |shell, cx| {
            match shell.set.position(&root) {
                Some(ix) => shell.activate(ix, window, cx),
                None => shell.open(root, window, cx),
            }
            let workspace = shell.shown_workspace().clone();
            workspace.update(cx, |workspace, cx| then(workspace, window, cx));
        });
    });
}

/// Switch to the project at `root` and open `session`'s block there.
fn open_session(shell: &WeakEntity<ProjectShell>, root: PathBuf, session: Entity<crate::agents::AgentSession>, window: &mut Window, cx: &mut App) {
    in_project(shell, root, window, cx, move |workspace, window, cx| workspace.open_session(session, window, cx));
}

/// Switch to the project at `root` and show `session`'s change in its
/// Changes view, where it is reviewed.
fn review_session(shell: &WeakEntity<ProjectShell>, root: PathBuf, session: Entity<crate::agents::AgentSession>, window: &mut Window, cx: &mut App) {
    in_project(shell, root, window, cx, move |workspace, window, cx| {
        workspace.open_agent_changes(session, crate::changes::Who::Everyone, crate::changes::Span::Session, window, cx)
    });
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(shell) = self.shell.upgrade() else {
            return Empty.into_any_element();
        };
        let (statuses, view, shown_ix, project) = {
            let shell = shell.read(cx);
            (shell.statuses.clone(), shell.view, shell.set.active(), shell.shown_project().clone())
        };
        let weak = self.shell.clone();

        let strip = {
            let project_ref = project.read(cx);
            let (bell, clear) = (project.clone(), project.clone());
            TopStrip::new(TopStripInfo {
                crumbs: vec!["Projects".into()],
                notices: project_ref.notices().to_vec(),
                unread: project_ref.unread(),
                on_bell: Rc::new(move |cx| bell.update(cx, |project, cx| project.mark_read(cx))),
                on_clear: Rc::new(move |cx| clear.update(cx, |project, cx| project.clear_notices(cx))),
                right: Vec::new(),
                layout_buttons: false,
            })
        };

        let bar_top = t.dock_bar_bottom + t.dock_bar_height;
        let width = f32::from(window.viewport_size().width) - 2. * GUTTER;
        let body = match view {
            DashboardView::Live => live(&statuses, shown_ix, width, &weak, &t, cx),
            DashboardView::Grid => grid(&statuses, shown_ix, width, &weak, &t, cx),
            DashboardView::List => list_view(&statuses, shown_ix, &weak, &t, cx),
        };

        let shown_name = statuses.get(shown_ix).map(|status| status.name.clone()).unwrap_or_default();
        let bar = {
            let chip = self.shell.clone();
            let input = self.shell.clone();
            FlightBar::new(vec![
                BlockChip {
                    id: EntityId::from(CHIP_ALL),
                    icon: ChipIcon::Lucide(IconName::LayoutGrid),
                    label: "All projects".into(),
                    tooltip: None,
                    active: true,
                    badge: None,
                    live: false,
                    workers: Vec::new(),
                },
                BlockChip {
                    id: EntityId::from(CHIP_PROJECT),
                    icon: ChipIcon::Lucide(IconName::FolderOpen),
                    label: shown_name.clone(),
                    tooltip: Some(format!("Back to {shown_name}").into()),
                    active: false,
                    badge: None,
                    live: false,
                    workers: Vec::new(),
                },
            ])
            .agents(Some(self.agent_stack.clone().into_any_element()))
            .on_chip(move |id, _, _, window, cx| {
                if id == EntityId::from(CHIP_PROJECT) {
                    let shell = chip.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.toggle_dashboard(window, cx));
                    });
                }
            })
            .on_input(move |window, cx| {
                let shell = input.clone();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| shell.run_in_project(Box::new(CommandPalette), window, cx));
                });
            })
        };

        let summary = header_summary(&statuses);
        let view_shell = self.shell.clone();
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(44.))
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(20.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Projects"),
            )
            .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(summary))
            .child(div().flex_1())
            .child(segmented(view, &view_shell, &t))
            .child(
                h_flex()
                    .id("dove-dashboard-switcher-keys")
                    .gap(px(4.))
                    .cursor_pointer()
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ProjectSwitcher), cx))
                    .child(key_chip(crate::actions::secondary_name!(), &t))
                    .child(key_chip("Shift", &t))
                    .child(key_chip("Space", &t)),
            );

        let under_bar = super::overlays(true, window, cx);
        let over_bar = super::overlays(false, window, cx);
        div()
            .id("dove-dashboard")
            .key_context("DoveProjectsDashboard")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(t.window_bg)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .line_height(relative(1.21))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let sheet_open = this
                    .shell
                    .upgrade()
                    .is_some_and(|shell| shell.read(cx).picker_shown(cx));
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() && !sheet_open {
                    let shell = this.shell.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.toggle_dashboard(window, cx));
                    });
                }
            }))
            .child(
                v_flex()
                    .size_full()
                    .child(strip)
                    .child(
                        v_flex()
                            .id("dove-dashboard-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(px(GUTTER))
                            .pt(px(12.))
                            .pb(bar_top + px(GUTTER))
                            .gap(px(16.))
                            .child(header)
                            .child(body),
                    ),
            )
            .children(under_bar)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(t.dock_bar_bottom)
                    .flex()
                    .justify_center()
                    .child(bar),
            )
            .children(over_bar)
            .into_any_element()
    }
}

/// "3 with agents running · 1 needs you · $7.88 today".
fn header_summary(statuses: &[ProjectStatus]) -> String {
    let running = statuses.iter().filter(|status| status.running > 0).count();
    let needs = statuses.iter().filter(|status| status.needs_you > 0).count();
    let today: f64 = statuses.iter().map(|status| status.cost_today).sum();
    let mut parts = vec![match running {
        0 => "No agents running".to_string(),
        n => format!("{n} with agents running"),
    }];
    if needs > 0 {
        parts.push(format!("{needs} needs you"));
    }
    parts.push(format!("{} today", format_cost(today)));
    parts.join(" · ")
}

fn segmented(view: DashboardView, shell: &WeakEntity<ProjectShell>, t: &Tokens) -> impl IntoElement {
    h_flex()
        .flex_none()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(8.))
        .bg(t.well_bg)
        .children(DashboardView::ALL.into_iter().map(|option| {
            let active = option == view;
            let shell = shell.clone();
            div()
                .id(("dove-dashboard-view", option as usize))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .text_size(px(12.))
                .line_height(px(15.))
                .text_color(if active { t.text } else { t.text_muted })
                .when(active, |el| el.bg(t.raised_bg))
                .when(!active, |el| el.cursor_pointer().hover(|style| style.text_color(t.text_secondary)))
                .on_click(move |_, _, cx| {
                    let _ = shell.update(cx, |shell, cx| shell.set_view(option, cx));
                })
                .child(option.label())
        }))
}

/// Which statuses get a card: something needs you or runs or finished, or
/// it is the shown project. Needs-you first, then the shown one, then pill
/// order, then recent.
fn split(statuses: &[ProjectStatus], shown_ix: usize) -> (Vec<usize>, Vec<usize>) {
    let mut busy: Vec<usize> = Vec::new();
    let mut idle: Vec<usize> = Vec::new();
    for (ix, status) in statuses.iter().enumerate() {
        if status.needs_you > 0 || status.busy() || status.open == Some(shown_ix) {
            busy.push(ix);
        } else {
            idle.push(ix);
        }
    }
    busy.sort_by_key(|ix| {
        let status = &statuses[*ix];
        (status.needs_you == 0, status.open != Some(shown_ix), status.open.is_none(), status.open, *ix)
    });
    (busy, idle)
}

fn live(statuses: &Rc<[ProjectStatus]>, shown_ix: usize, width: f32, shell: &WeakEntity<ProjectShell>, t: &Tokens, cx: &App) -> AnyElement {
    let (busy, idle) = split(statuses, shown_ix);
    let columns = (((width + GUTTER) / (CARD_WIDTH + GUTTER)).floor() as usize).max(1);
    let card_width = ((width - GUTTER * (columns - 1) as f32) / columns as f32).max(280.);
    let mut rows = v_flex().w_full().gap(px(GUTTER));
    let mut row = h_flex().w_full().gap(px(GUTTER)).items_start();
    let mut in_row = 0;
    for ix in busy {
        if in_row == columns {
            rows = rows.child(row);
            row = h_flex().w_full().gap(px(GUTTER)).items_start();
            in_row = 0;
        }
        row = row.child(card(&statuses[ix], shown_ix, card_width, shell, t, cx));
        in_row += 1;
    }
    // The idle projects take the rest of the last row, or a row of their own.
    let free = columns - in_row;
    let idle_width = if in_row > 0 && free > 0 {
        free as f32 * card_width + (free - 1) as f32 * GUTTER
    } else {
        width
    };
    let idle_block = idle_section(statuses, &idle, idle_width, shell, t);
    if in_row > 0 && free > 0 {
        row = row.child(idle_block);
        rows = rows.child(row);
    } else {
        if in_row > 0 {
            rows = rows.child(row);
        }
        rows = rows.child(idle_block);
    }
    rows.into_any_element()
}

fn idle_section(statuses: &[ProjectStatus], idle: &[usize], width: f32, shell: &WeakEntity<ProjectShell>, t: &Tokens) -> Div {
    let per_row = (((width + IDLE_GAP) / (IDLE_WIDTH + IDLE_GAP)).floor() as usize).max(1);
    let tile_width = (width - IDLE_GAP * (per_row - 1) as f32) / per_row as f32;
    let mut section = v_flex().flex_none().w(px(width)).gap(px(8.));
    if !idle.is_empty() {
        section = section.child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .child("Idle"),
        );
        let mut grid = h_flex().w_full().flex_wrap().gap(px(IDLE_GAP));
        for ix in idle {
            grid = grid.child(idle_tile(&statuses[*ix], tile_width, shell, t));
        }
        section = section.child(grid);
    }
    section.child(
        h_flex()
            .id("dove-dashboard-open")
            .flex_none()
            .gap(px(8.))
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .border_1()
            .border_dashed()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ProjectSwitcher), cx))
            .child(Icon::new(IconName::Plus).size(px(14.)).text_color(t.text_secondary))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(t.text_secondary)
                    .child("Open or clone a project"),
            ),
    )
}

fn idle_tile(status: &ProjectStatus, width: f32, shell: &WeakEntity<ProjectShell>, t: &Tokens) -> impl IntoElement + use<> {
    let root = status.root.clone();
    let shell = shell.clone();
    h_flex()
        .id(SharedString::from(format!("dove-dashboard-idle-{}", status.root.display())))
        .flex_none()
        .w(px(width))
        .h(px(60.))
        .gap(px(10.))
        .px(px(14.))
        .rounded(px(12.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border)
        .cursor_pointer()
        .hover(|style| style.border_color(t.border_strong))
        .on_click(move |_, window, cx| go(&shell, root.clone(), window, cx))
        .child(avatar::tile(status, 28., t))
        .child(
            v_flex()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(status.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(idle_detail(status)),
                ),
        )
}

fn idle_detail(status: &ProjectStatus) -> String {
    if !status.has_layout {
        return "no blocks yet".into();
    }
    match status.last_change {
        Some(when) => format!("idle · {}", model::ago(when, super::status::now_secs())),
        None => "idle".into(),
    }
}

/// A project's live card.
fn card(status: &ProjectStatus, shown_ix: usize, width: f32, shell: &WeakEntity<ProjectShell>, t: &Tokens, cx: &App) -> impl IntoElement + use<> {
    let shown = status.open == Some(shown_ix);
    let needs = status.agents.iter().find(|agent| agent.approval.is_some()).cloned();
    let (border, border_width, shadow) = if needs.is_some() {
        (
            t.warning,
            1.5,
            BoxShadow::new(px(0.), px(0.), t.warning.opacity(0.2)).blur_radius(px(20.)),
        )
    } else if shown {
        (t.accent.opacity(0.67), 1.5, t.nest_card_shadow.clone())
    } else {
        (t.border_strong, 1., t.nest_card_shadow.clone())
    };
    let root = status.root.clone();
    let click_shell = shell.clone();
    let mut card = v_flex()
        .id(SharedString::from(format!("dove-dashboard-card-{}", status.root.display())))
        .flex_none()
        .w(px(width))
        .h(px(CARD_HEIGHT))
        .gap(px(10.))
        .px(px(16.))
        .py(px(14.))
        .rounded(px(14.))
        .bg(t.panel_bg)
        .border(px(border_width))
        .border_color(border)
        .shadow(vec![shadow])
        .overflow_hidden()
        .cursor_pointer()
        .on_click(move |_, window, cx| go(&click_shell, root.clone(), window, cx))
        .child(card_header(status, shown, t));

    if let Some(agent) = needs {
        card = card.children(approval_block(status, &agent, shell, t));
        card = card.children(status.agents.iter().filter(|agent| agent.state.is_running()).take(3).map(|agent| progress_row(agent, t)));
    } else if !status.agents.is_empty() {
        card = card.child(
            h_flex()
                .gap(px(8.))
                .child(avatar::ring_row(&status.agents, 30., 22., cx, t))
                .child(div().text_size(px(12.)).text_color(t.text_secondary).child(rings_label(status))),
        );
    }
    if status.running == 0
        && let Some(done) = status
            .agents
            .iter()
            .find(|agent| agent.state == AgentState::Done && agent.changes.0 > 0)
    {
        card = card.child(done_block(status, done, shell, t));
    }
    card = card.children(build_line(status, t));
    for (ix, event) in status.events.iter().take(EVENTS).enumerate() {
        let opacity = match ix {
            0 | 1 => 1.,
            2 => 0.7,
            _ => 0.5,
        };
        card = card.child(
            h_flex()
                .flex_none()
                .w_full()
                .h(px(24.))
                .gap(px(8.))
                .opacity(opacity)
                .child(agent_logo(&event.info, px(16.), t))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if ix == 0 { t.text } else { t.text_secondary })
                        .child(event.text.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.line_number)
                        .child(model::short_ago(secs_since(event.time))),
                ),
        );
    }
    if status.agents.is_empty() && status.events.is_empty() {
        card = card.child(
            div()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child("No agents here yet. Start one from the flight bar."),
        );
    }
    card.child(div().flex_1()).child(card_footer(status, shown, shell, t))
}

fn card_header(status: &ProjectStatus, shown: bool, t: &Tokens) -> Div {
    let mut branch = h_flex().gap(px(4.)).min_w_0();
    if let Some(name) = &status.branch {
        branch = branch
            .child(Icon::new(IconName::GitBranch).size(px(11.)).text_color(t.text_muted))
            .child(
                div()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(name.clone()),
            );
    }
    if let Some(dirty) = status.dirty.filter(|dirty| *dirty > 0) {
        branch = branch.child(
            div()
                .flex_none()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.git_modified)
                .child(format!("±{dirty}")),
        );
    }
    if shown {
        branch = branch.child(div().flex_none().text_size(px(11.)).text_color(t.accent).child("· this window"));
    }
    h_flex()
        .flex_none()
        .w_full()
        .gap(px(10.))
        .child(avatar::tile_with_badge(status, 32., 18., t.panel_bg, t))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(status.name.clone()),
                )
                .child(branch),
        )
        .when(status.cost > 0., |row| {
            row.child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(format_cost(status.cost)),
            )
        })
}

/// "5 agents · orchestrating", "planner + 2 workers".
fn rings_label(status: &ProjectStatus) -> String {
    if let Some(lead) = status.agents.iter().find(|agent| agent.workers > 0) {
        return match lead.workers {
            1 => format!("{} + 1 worker", lead.name),
            n => format!("{} + {n} workers", lead.name),
        };
    }
    let count = status.agents.len();
    let noun = if count == 1 { "agent" } else { "agents" };
    let state = if status.running > 0 {
        "working"
    } else if status.agents.iter().any(|agent| agent.state == AgentState::Done) {
        "done"
    } else {
        "idle"
    };
    format!("{count} {noun} · {state}")
}

fn approval_block(status: &ProjectStatus, agent: &AgentRow, shell: &WeakEntity<ProjectShell>, t: &Tokens) -> Option<Div> {
    let approval = agent.approval.clone()?;
    let (deny, allow) = (agent.clone(), agent.clone());
    let (open_shell, root, session) = (shell.clone(), status.root.clone(), agent.session.clone());
    // Dark ink on the amber button in Dusk, as in the frame; light in Ivory.
    let on_warning = if t.dark { t.raised_bg } else { t.on_primary };
    Some(v_flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(t.warning.opacity(0.12))
        .child(
            h_flex()
                .gap(px(8.))
                .child(agent_logo(&agent.info, px(20.), t))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(approval.title.clone()),
                ),
        )
        .when_some(approval.detail.clone(), |block, detail| {
            block.child(
                div()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_secondary)
                    .child(detail.lines().next().unwrap_or_default().to_string()),
            )
        })
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .when(
                    avatar::offers(agent, ApprovalKind::RejectOnce) || avatar::offers(agent, ApprovalKind::RejectAlways),
                    |row| {
                        row.child(avatar::button("dove-dashboard-deny", "Deny", t.raised_bg, t.text, None, false, t).on_click(
                            move |_, _, cx| {
                                cx.stop_propagation();
                                avatar::respond(&deny, ApprovalKind::RejectOnce, cx);
                            },
                        ))
                    },
                )
                .child(avatar::button("dove-dashboard-open", "Open", t.raised_bg, t.text, None, false, t).on_click(
                    move |_, window, cx| {
                        cx.stop_propagation();
                        open_session(&open_shell, root.clone(), session.clone(), window, cx);
                    },
                ))
                .child(div().flex_1())
                .when(avatar::offers(agent, ApprovalKind::AllowOnce), |row| {
                    row.child(avatar::button("dove-dashboard-allow", "Allow once", t.warning, on_warning, None, true, t).on_click(
                        move |_, _, cx| {
                            cx.stop_propagation();
                            avatar::respond(&allow, ApprovalKind::AllowOnce, cx);
                        },
                    ))
                }),
        ))
}


fn progress_row(agent: &AgentRow, t: &Tokens) -> Div {
    let color = avatar::state_color(agent.state, t);
    h_flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .child(agent_logo(&agent.info, px(16.), t))
        .child(
            div()
                .flex_none()
                .w(px(90.))
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                .child(agent.name.clone()),
        )
        .child(div().flex_1().child(progress_bar(agent.progress.unwrap_or(0.), color, 240., t).w_full()))
        .child(
            div()
                .flex_none()
                .w(px(32.))
                .text_right()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_muted)
                .child(match agent.progress {
                    Some(progress) => format!("{}%", (progress * 100.).round() as u32),
                    None => "…".into(),
                }),
        )
}

fn done_block(status: &ProjectStatus, agent: &AgentRow, shell: &WeakEntity<ProjectShell>, t: &Tokens) -> Div {
    let (files, added, removed) = agent.changes;
    let (shell, root, session) = (shell.clone(), status.root.clone(), agent.session.clone());
    v_flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(10.))
        .bg(t.well_bg)
        .child(
            h_flex()
                .gap(px(10.))
                .child(Icon::new(IconName::CircleCheck).size(px(16.)).text_color(t.git_added))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().truncate().text_size(px(12.5)).text_color(t.text).child(agent.name.clone()))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(format!(
                                    "{} · +{added} −{removed} in {files} {} · ready to review",
                                    agent.info.name,
                                    if files == 1 { "file" } else { "files" }
                                )),
                        ),
                ),
        )
        .child(
            h_flex().w_full().child(div().flex_1()).child(
                avatar::button("dove-dashboard-review", "Review diff", t.raised_bg, t.text, None, false, t).on_click(
                    move |_, window, cx| {
                        cx.stop_propagation();
                        review_session(&shell, root.clone(), session.clone(), window, cx);
                    },
                ),
            ),
        )
}

/// The build's or the tests' state, when this project has one.
fn build_line(status: &ProjectStatus, t: &Tokens) -> Option<Div> {
    let mut row = h_flex().flex_none().w_full().gap(px(12.)).text_size(px(12.));
    let mut any = false;
    if let Some(build) = &status.build {
        any = true;
        let label = build.job.label();
        let (icon, color, text) = match (build.success, build.progress) {
            (None, Some((done, Some(total)))) => (IconName::Hammer, t.accent, format!("{label} {done}/{total}")),
            (None, _) => (IconName::Hammer, t.accent, format!("{label} running")),
            (Some(true), _) => (IconName::CircleCheck, t.git_added, format!("{label} passed")),
            (Some(false), _) => (IconName::CircleX, t.danger, format!("{label} failed")),
        };
        row = row.child(
            h_flex()
                .gap(px(6.))
                .text_color(color)
                .child(Icon::new(icon).size(px(13.)))
                .child(text),
        );
    }
    if let Some(tests) = status.tests.filter(|tests| tests.running || tests.failed > 0 || tests.watching) {
        any = true;
        let (color, text) = if tests.running {
            let progress = tests
                .progress
                .map(|(done, total)| format!(" {done}/{total}"))
                .unwrap_or_default();
            (t.accent, format!("tests running{progress}"))
        } else if tests.failed > 0 {
            (t.danger, format!("{} tests failed", tests.failed))
        } else {
            (t.text_secondary, "watching tests".into())
        };
        row = row.child(
            h_flex()
                .gap(px(6.))
                .text_color(color)
                .child(Icon::new(IconName::FlaskConical).size(px(13.)))
                .child(text),
        );
    }
    any.then_some(row)
}

fn card_footer(status: &ProjectStatus, shown: bool, shell: &WeakEntity<ProjectShell>, t: &Tokens) -> Div {
    let left = if status.unseen > 0 && !shown {
        let finished = status
            .agents
            .iter()
            .find(|agent| matches!(agent.state, AgentState::Done | AgentState::Failed))
            .map(|agent| agent.info.name.clone());
        let text = match (status.unseen, finished) {
            (1, Some(name)) => format!("1 new update from {name}"),
            (n, _) => format!("{n} new updates"),
        };
        div().text_size(px(11.5)).text_color(t.accent).child(text)
    } else {
        div()
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child(format!("{} today", format_cost(status.cost_today)))
    };
    let root = status.root.clone();
    let shell = shell.clone();
    h_flex()
        .flex_none()
        .w_full()
        .child(left)
        .child(div().flex_1())
        .child(if shown {
            div()
                .text_size(px(11.5))
                .text_color(t.accent)
                .child("current")
                .into_any_element()
        } else {
            avatar::button(SharedString::from(format!("dove-dashboard-go-{}", status.root.display())), "Open", t.raised_bg, t.text, None, false, t)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    go(&shell, root.clone(), window, cx);
                })
                .into_any_element()
        })
}

/// Grid: every project as a compact card.
fn grid(statuses: &Rc<[ProjectStatus]>, shown_ix: usize, width: f32, shell: &WeakEntity<ProjectShell>, t: &Tokens, cx: &App) -> AnyElement {
    let per_row = (((width + IDLE_GAP) / (IDLE_WIDTH + IDLE_GAP)).floor() as usize).max(1);
    let tile_width = (width - IDLE_GAP * (per_row - 1) as f32) / per_row as f32;
    let (mut order, idle) = split(statuses, shown_ix);
    order.extend(idle);
    let mut grid = h_flex().w_full().flex_wrap().gap(px(IDLE_GAP));
    for ix in order {
        let status = &statuses[ix];
        let root = status.root.clone();
        let click = shell.clone();
        let shown = status.open == Some(shown_ix);
        grid = grid.child(
            v_flex()
                .id(SharedString::from(format!("dove-dashboard-grid-{}", status.root.display())))
                .flex_none()
                .w(px(tile_width))
                .h(px(96.))
                .gap(px(8.))
                .px(px(14.))
                .py(px(12.))
                .rounded(px(12.))
                .bg(t.panel_bg)
                .border_1()
                .border_color(if status.needs_you > 0 {
                    t.warning
                } else if shown {
                    t.accent.opacity(0.67)
                } else {
                    t.border
                })
                .cursor_pointer()
                .on_click(move |_, window, cx| go(&click, root.clone(), window, cx))
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(avatar::tile_with_badge(status, 28., 18., t.panel_bg, t))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(status.name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(11.))
                                        .text_color(t.text_muted)
                                        .child(status.branch.clone().unwrap_or_else(|| "no git".into())),
                                ),
                        )
                        .when(!status.agents.is_empty(), |row| row.child(avatar::ring_row(&status.agents, 26., 18., cx, t))),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(if status.needs_you > 0 { t.warning } else { t.text_muted })
                        .child(line(status)),
                ),
        );
    }
    grid.into_any_element()
}

/// List: one row per project.
fn list_view(statuses: &Rc<[ProjectStatus]>, shown_ix: usize, shell: &WeakEntity<ProjectShell>, t: &Tokens, cx: &App) -> AnyElement {
    let (mut order, idle) = split(statuses, shown_ix);
    order.extend(idle);
    let mut list = v_flex().w_full().gap(px(2.));
    for ix in order {
        let status = &statuses[ix];
        let root = status.root.clone();
        let click = shell.clone();
        list = list.child(
            h_flex()
                .id(SharedString::from(format!("dove-dashboard-row-{}", status.root.display())))
                .w_full()
                .h(px(48.))
                .gap(px(12.))
                .px(px(12.))
                .rounded(px(10.))
                .when(status.needs_you > 0, |row| row.bg(t.warning.opacity(0.08)))
                .cursor_pointer()
                .hover(|style| style.bg(t.hover_bg))
                .on_click(move |_, window, cx| go(&click, root.clone(), window, cx))
                .child(avatar::tile_with_badge(status, 28., 18., t.panel_bg, t))
                .child(
                    div()
                        .flex_none()
                        .w(px(180.))
                        .truncate()
                        .text_size(px(14.))
                        .text_color(t.text)
                        .when(status.open == Some(shown_ix), |el| el.font_weight(FontWeight::MEDIUM))
                        .child(status.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(160.))
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(status.branch.clone().unwrap_or_default()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if status.needs_you > 0 { t.warning } else { t.text_muted })
                        .child(line(status)),
                )
                .children(build_line(status, t).map(|line| line.w_auto()))
                .when(!status.agents.is_empty(), |row| row.child(avatar::ring_row(&status.agents, 26., 18., cx, t)))
                .child(
                    div()
                        .flex_none()
                        .w(px(56.))
                        .text_right()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .when(status.cost > 0., |el| el.child(format_cost(status.cost))),
                ),
        );
    }
    list.into_any_element()
}

/// One line on a project: what needs you, what its agents do, else idle.
fn line(status: &ProjectStatus) -> String {
    if let Some(agent) = status.agents.iter().find(|agent| agent.state == AgentState::NeedsYou) {
        let ask = agent
            .approval
            .as_ref()
            .map(|approval| approval.title.clone())
            .unwrap_or_else(|| agent.activity.to_string());
        return format!("{} · {ask}", agent.info.name);
    }
    if let Some(agent) = status.agents.iter().find(|agent| agent.state == AgentState::Working) {
        return format!("{} · {}", agent.info.name, agent.activity);
    }
    if let Some(agent) = status.agents.first() {
        return format!("{} · {}", agent.info.name, agent.activity);
    }
    idle_detail(status)
}

/// A 4px progress track `width` wide, filled to `fraction` in `color`.
pub(super) fn progress_bar(fraction: f32, color: Hsla, width: f32, t: &Tokens) -> Div {
    div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(4.))
        .rounded(px(2.))
        .bg(t.border)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(px(width * fraction.clamp(0., 1.)))
                .rounded(px(2.))
                .bg(color),
        )
}
