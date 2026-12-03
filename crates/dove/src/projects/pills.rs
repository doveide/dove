//! The open projects at the start of the top strip (frame 21023): one pill
//! per project — its lettered tile, a ring for its agents' progress (amber
//! while one needs you), a count badge for what needs you or what finished
//! while it was in the background, the shown one outlined and idle ones
//! dimmed — then `+` (the Projects sheet). Hovering a pill peeks at the
//! project: its branch, agents and cost, the question waiting on you with
//! Deny / Allow once, and its agents' progress. Click switches, Ctrl+click
//! opens the project in a window of its own, middle-click closes it, and
//! the right-click menu has all three.
//!
//! The toasts at the bottom right say when an agent in another project
//! finished or needs you (with Switch), and how a clone is coming along.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use dove_agents::ApprovalKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    menu::{ContextMenuExt as _, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ProjectShell, avatar, model, sheet::progress_bar, status::ProjectStatus};
use crate::{
    chrome::{agent_stack::{agent_logo, format_cost}, flight_bar::bounds_recorder},
    desktop_dock::ring::{Sweep, ring},
    motion,
    theme::{Tokens, tokens},
};

/// A hover this long opens the peek; leaving for this long closes it.
const PEEK_OPEN: Duration = Duration::from_millis(320);
const PEEK_CLOSE: Duration = Duration::from_millis(180);
const PEEK_WIDTH: f32 = 380.;
/// Agents the peek lists.
const PEEK_AGENTS: usize = 4;
/// The toasts' place: in from the right, and above the flight bar (frame
/// 21023: 134px off the window's bottom with the bar 72px up).
const TOAST_RIGHT: f32 = 20.;
const TOAST_ABOVE_BAR: f32 = 62.;
const TOAST_WIDTH: f32 = 380.;

/// The peek's hover state.
#[derive(Default)]
pub struct PeekState {
    /// The hovered pill and where it is (window coordinates).
    target: Option<(usize, Bounds<Pixels>)>,
    shown: bool,
    on_pill: bool,
    on_card: bool,
    task: Option<Task<()>>,
}

impl ProjectShell {
    fn pill_hover(&mut self, ix: usize, hovered: bool, bounds: Option<Bounds<Pixels>>, cx: &mut Context<Self>) {
        self.menu_hold.hover(hovered);
        // A pill's menu is open, or closed with the pointer still on it.
        if hovered && !self.menu_hold.allows_card(Instant::now()) {
            return;
        }
        if hovered {
            self.peek.on_pill = true;
            if let Some(bounds) = bounds {
                self.peek.target = Some((ix, bounds));
            }
            if self.peek.shown {
                self.peek.task = None;
                cx.notify();
            } else {
                self.peek.task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PEEK_OPEN).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.peek.on_pill && this.menu_hold.allows_card(Instant::now()) {
                            this.peek.shown = true;
                            cx.notify();
                        }
                    });
                }));
            }
        } else if self.peek.target.is_some_and(|(target, _)| target == ix) {
            self.peek.on_pill = false;
            self.schedule_peek_close(cx);
        }
    }

    fn card_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.peek.on_card = hovered;
        if !hovered {
            self.schedule_peek_close(cx);
        }
    }

    fn schedule_peek_close(&mut self, cx: &mut Context<Self>) {
        self.peek.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PEEK_CLOSE).await;
            let _ = this.update(cx, |this, cx| {
                if !this.peek.on_pill && !this.peek.on_card {
                    this.peek = PeekState::default();
                    cx.notify();
                }
            });
        }));
    }

    /// A click on a pill or peek: switch, or (Ctrl) a window of its own.
    fn pill_clicked(&mut self, ix: usize, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = PeekState::default();
        if secondary {
            let root = self.set.roots()[ix].clone();
            self.open_in_new_window(root, window, cx);
        } else {
            self.activate(ix, window, cx);
        }
        cx.notify();
    }

    /// A pill's menu opened: the peek closes and stays away (see
    /// [`MenuHold`](crate::chrome::menu_hold::MenuHold)). The menu's
    /// generation, for [`Self::pill_menu_closed`].
    fn pill_menu_opened(&mut self, cx: &mut Context<Self>) -> u64 {
        let generation = self.menu_hold.opened();
        self.peek = PeekState::default();
        cx.notify();
        generation
    }

    fn pill_menu_closed(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.menu_hold.is_menu_open() {
            self.menu_hold.closed(generation, Instant::now());
            cx.notify();
        }
    }
}

/// The pills, `+` and the separator before the crumbs.
pub fn render(shell: &Entity<ProjectShell>, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let this = shell.read(cx);
    let weak = shell.downgrade();
    let shown = (!this.dashboard_shown).then(|| this.set.active());
    let only_one = this.projects.len() == 1;
    let mut row = h_flex()
        .id("dove-project-pills")
        .flex_none()
        .h_full()
        .gap(px(4.))
        .pl(px(2.))
        .pr(px(6.))
        // Clicks here are for the pills, not for dragging the window.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for (ix, root) in this.set.roots().iter().enumerate() {
        let Some(status) = this.statuses.get(ix).filter(|status| model::same_path(&status.root, root)) else {
            continue;
        };
        row = row.child(pill(ix, status, shown == Some(ix), only_one, &weak, &t, cx));
    }
    let plus = weak.clone();
    row.child(
        div()
            .id("dove-project-add")
            .flex_none()
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .tooltip(|window, cx| Tooltip::new(concat!("Open or clone a project (", crate::actions::secondary_name!(), "+Shift+Space)")).build(window, cx))
            .on_click(move |_, window, cx| {
                let _ = plus.update(cx, |shell, cx| shell.toggle_sheet(window, cx));
            })
            .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.text_muted)),
    )
    // The separator before the crumbs; with no project there are none.
    .when(!this.projects.is_empty(), |row| row.child(div().flex_none().w(px(1.)).h(px(18.)).bg(t.border_strong)))
    .into_any_element()
}

fn pill(
    ix: usize,
    status: &ProjectStatus,
    shown: bool,
    only_one: bool,
    shell: &WeakEntity<ProjectShell>,
    t: &Tokens,
    cx: &App,
) -> impl IntoElement + use<> {
    // Read by the hover handler only (where the peek opens): recorded
    // without asking for a frame, as the slot is new each render.
    let slot: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
    let idle = !shown && !status.busy() && status.needs_you == 0;
    let ring_color = if status.needs_you > 0 { t.warning } else { t.accent };
    let arc = (status.running > 0).then(|| match status.progress {
        Some(progress) => Sweep::Fraction(progress),
        None if cx.reduce_motion() => Sweep::Still,
        None => Sweep::Spin(spin_epoch()),
    });
    let tile = avatar::tile(status, 24., t)
        .when(shown, |tile| tile.border_2().border_color(t.text))
        .when(idle, |tile| tile.opacity(0.55));
    let badge = avatar::project_badge(status, t).map(|(count, color)| {
        div()
            .absolute()
            .left(px(18.))
            .top(px(-5.))
            .child(avatar::badge(count, color, 16., t.panel_bg, t))
    });
    let (hover, click, middle, right) = (shell.clone(), shell.clone(), shell.clone(), shell.clone());
    let hover_slot = slot.clone();
    let menu_shell = shell.clone();
    let root = status.root.clone();
    let name = status.name.clone();
    div()
        .id(("dove-project-pill", ix))
        .relative()
        .flex_none()
        .size(px(30.))
        .cursor_pointer()
        .children(arc.map(|arc| ring(px(30.), arc, ring_color, gpui_kit::transparent_black())))
        .child(div().absolute().left(px(3.)).top(px(3.)).child(tile))
        .children(badge)
        .child(bounds_recorder(slot))
        .on_hover(move |hovered: &bool, _, cx| {
            let bounds = hover_slot.get();
            let _ = hover.update(cx, |shell, cx| shell.pill_hover(ix, *hovered, bounds, cx));
        })
        .on_click(move |event, window, cx| {
            let secondary = event.modifiers().secondary(cx);
            let _ = click.update(cx, |shell, cx| shell.pill_clicked(ix, secondary, window, cx));
        })
        .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
            cx.stop_propagation();
            let _ = middle.update(cx, |shell, cx| shell.close(ix, window, cx));
        })
        // The menu opens on this press: the peek goes at once.
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            let _ = right.update(cx, |shell, cx| shell.pill_menu_opened(cx));
        })
        .context_menu(move |menu, _, cx| {
            // However it opened (a long press too), and until it closes or
            // makes way for another, the peek stays away.
            let Ok(generation) = menu_shell.update(cx, |shell, cx| shell.pill_menu_opened(cx)) else {
                return menu;
            };
            let (dismissed, released) = (menu_shell.clone(), menu_shell.clone());
            cx.subscribe_self(move |_, _: &DismissEvent, cx| {
                let _ = dismissed.update(cx, |shell, cx| shell.pill_menu_closed(generation, cx));
            })
            .detach();
            cx.on_release(move |_, cx| {
                let _ = released.update(cx, |shell, cx| shell.pill_menu_closed(generation, cx));
            })
            .detach();
            let (switch, new_window, close) = (menu_shell.clone(), menu_shell.clone(), menu_shell.clone());
            let root = root.clone();
            menu.item(
                PopupMenuItem::new(format!("Switch to {name}"))
                    .icon(IconName::ArrowRightLeft)
                    .disabled(shown)
                    .on_click(move |_, window, cx| {
                        let _ = switch.update(cx, |shell, cx| shell.activate(ix, window, cx));
                    }),
            )
            .item(
                PopupMenuItem::new("Open in new window")
                    .icon(IconName::AppWindow)
                    .disabled(only_one)
                    .on_click(move |_, window, cx| {
                        let root = root.clone();
                        let _ = new_window.update(cx, |shell, cx| shell.open_in_new_window(root, window, cx));
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Close project")
                    .icon(IconName::X)
                    .on_click(move |_, window, cx| {
                        let _ = close.update(cx, |shell, cx| shell.close(ix, window, cx));
                    }),
            )
        })
}

/// One clock for every spinning ring, so they turn together.
fn spin_epoch() -> Instant {
    static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    *EPOCH
}

/// The peek card under the hovered pill.
pub fn peek(shell: &Entity<ProjectShell>, cx: &App) -> Option<AnyElement> {
    let this = shell.read(cx);
    let (ix, bounds) = this.peek.target.filter(|_| this.peek.shown)?;
    let status = this.statuses.get(ix)?.clone();
    let t = tokens(cx);
    let weak = shell.downgrade();
    let left = (bounds.left() - px(35.)).max(px(8.));
    let top = bounds.bottom() + px(12.);

    let mut header = h_flex()
        .w_full()
        .gap(px(10.))
        .child(avatar::tile(&status, 26., &t))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.5))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(status.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(14.))
                        .text_color(t.text_muted)
                        .child(summary(&status)),
                ),
        );
    if let Some(dirty) = status.dirty.filter(|dirty| *dirty > 0) {
        header = header.child(
            div()
                .flex_none()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.git_modified)
                .child(format!("±{dirty}")),
        );
    }

    let needs = status
        .agents
        .iter()
        .find(|agent| agent.approval.is_some())
        .cloned()
        .map(|agent| {
            let (deny, allow) = (agent.clone(), agent.clone());
            let title = agent.approval.as_ref().map(|approval| approval.title.clone()).unwrap_or_default();
            v_flex()
                .w_full()
                .gap(px(7.))
                .px(px(10.))
                .py(px(9.))
                .rounded(px(10.))
                .bg(t.warning.opacity(0.10))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(agent_logo(&agent.info, px(18.), &t))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(title),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .when(avatar::offers(&agent, ApprovalKind::RejectOnce) || avatar::offers(&agent, ApprovalKind::RejectAlways), |row| {
                            row.child(
                                avatar::button("dove-peek-deny", "Deny", t.panel_bg, t.text, Some(t.border_strong), false, &t)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        avatar::respond(&deny, ApprovalKind::RejectOnce, cx);
                                    }),
                            )
                        })
                        .child(div().flex_1())
                        .when(avatar::offers(&agent, ApprovalKind::AllowOnce), |row| {
                            row.child(
                                avatar::button("dove-peek-allow", "Allow once", t.primary, t.on_primary, None, true, &t)
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        avatar::respond(&allow, ApprovalKind::AllowOnce, cx);
                                    }),
                            )
                        }),
                )
        });

    let reduce = cx.reduce_motion();
    let agents = status.agents.iter().take(PEEK_AGENTS).map(|agent| {
        let since = agent
            .session
            .read(cx)
            .turn_started()
            .unwrap_or_else(|| agent.session.read(cx).started_at());
        h_flex()
            .w_full()
            .gap(px(8.))
            .child(avatar::ringed(
                &agent.info,
                26.,
                18.,
                avatar::sweep(agent, reduce, since),
                avatar::state_color(agent.state, &t),
                &t,
            ))
            .child(
                div()
                    .flex_none()
                    .max_w(px(120.))
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text)
                    .child(agent.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(agent.activity.clone()),
            )
            .children(agent.progress.map(|progress| {
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_secondary)
                    .child(format!("{}%", (progress * 100.).round() as u32))
            }))
    });

    let (hover, click) = (weak.clone(), weak);
    let card = v_flex()
        .id("dove-project-peek")
        .w(px(PEEK_WIDTH))
        .gap(px(9.))
        .px(px(14.))
        .py(px(12.))
        .rounded(px(14.))
        .backdrop_blur(t.popover_blur)
        .bg(t.popover_bg)
        .border_1()
        .border_color(t.glass_border)
        .shadow(vec![t.popover_shadow.clone()])
        .font_family(t.ui_font.clone())
        .occlude()
        .cursor_pointer()
        .on_hover(move |hovered: &bool, _, cx| {
            let _ = hover.update(cx, |shell, cx| shell.card_hover(*hovered, cx));
        })
        .on_click(move |event, window, cx| {
            let secondary = event.modifiers().secondary(cx);
            let _ = click.update(cx, |shell, cx| shell.pill_clicked(ix, secondary, window, cx));
        })
        .child(header)
        .children(needs)
        .children(agents)
        .when(status.agents.is_empty(), |card| {
            card.child(div().text_size(px(12.)).text_color(t.text_muted).child(idle_line(&status)))
        })
        .child(
            div()
                .w_full()
                .pt(px(2.))
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(concat!("Click to switch · ", crate::actions::secondary_name!(), "+click opens a new window")),
        );
    Some(
        div()
            .absolute()
            .left(left)
            .top(top)
            .child(card.with_spring(
                ("dove-project-peek-in", ix as u64),
                SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                |card, shown| card.top(px(-6.) * (1. - shown)).opacity(shown.clamp(0., 1.)),
            ))
            .into_any_element(),
    )
}

/// "main · 3 agents · $4.12 · building 142/388".
fn summary(status: &ProjectStatus) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(branch) = &status.branch {
        parts.push(branch.to_string());
    }
    match status.agents.len() {
        0 => {}
        1 => parts.push("1 agent".into()),
        n => parts.push(format!("{n} agents")),
    }
    if status.cost > 0. {
        parts.push(format_cost(status.cost).to_string());
    }
    if let Some(build) = &status.build {
        parts.push(match (build.success, build.progress) {
            (None, Some((done, Some(total)))) => format!("{} {done}/{total}", build.job.label().to_lowercase()),
            (None, _) => format!("{} running", build.job.label().to_lowercase()),
            (Some(true), _) => format!("{} passed", build.job.label().to_lowercase()),
            (Some(false), _) => format!("{} failed", build.job.label().to_lowercase()),
        });
    }
    if let Some(tests) = status.tests {
        if tests.running {
            parts.push("tests running".into());
        } else if tests.failed > 0 {
            parts.push(format!("{} tests failed", tests.failed));
        }
    }
    parts.join(" · ")
}

fn idle_line(status: &ProjectStatus) -> String {
    match status.last_change {
        Some(when) => format!("No agents · last change {}", model::ago(when, super::status::now_secs())),
        None => "No agents yet".into(),
    }
}

/// The toasts over the bottom right: agents in other projects, clones.
pub fn toasts(shell: &Entity<ProjectShell>, cx: &App) -> Option<AnyElement> {
    let this = shell.read(cx);
    if this.toasts.is_empty() && this.clones.is_empty() {
        return None;
    }
    let t = tokens(cx);
    let bar_top = t.dock_bar_bottom + t.dock_bar_height;
    let mut column = v_flex().gap(px(8.)).items_end();
    for job in this.clones.iter().map(super::clone::CloneJob::view) {
        column = column.child(
            toast_card(&t)
                .child(
                    div()
                        .flex_none()
                        .size(px(30.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(9.))
                        .bg(t.raised_bg)
                        .child(Icon::new(IconName::Download).size(px(15.)).text_color(t.text_secondary)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(toast_title(format!("Cloning {}", job.name), &t))
                        .child(progress_bar(job.progress, t.accent, 236., &t))
                        .child(toast_detail(format!("{} · {}%", job.phase, (job.progress * 100.).round() as u32), &t)),
                ),
        );
    }
    let weak = shell.downgrade();
    for (ix, toast) in this.toasts.iter().enumerate() {
        let status = this.statuses.iter().find(|status| model::same_path(&status.root, &toast.root));
        let logo = toast.session.upgrade().map(|session| session.read(cx).info().clone());
        let root = toast.root.clone();
        let switch = weak.clone();
        let mut tile = div().relative().flex_none().size(px(30.));
        if let Some(status) = status {
            tile = tile.child(avatar::tile(status, 30., &t));
        }
        if let Some(info) = logo {
            tile = tile.child(
                div()
                    .absolute()
                    .left(px(16.))
                    .top(px(16.))
                    .rounded_full()
                    .border_2()
                    .border_color(t.panel_bg)
                    .child(agent_logo(&info, px(16.), &t)),
            );
        }
        column = column.child(
            toast_card(&t)
                .id(("dove-project-toast", ix))
                .child(tile)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(toast_title(toast.title.to_string(), &t))
                        .child(toast_detail(toast.detail.to_string(), &t)),
                )
                .child(
                    avatar::button(("dove-project-toast-switch", ix), "Switch", t.panel_bg, t.text, Some(t.border_strong), false, &t)
                        .on_click(move |_, window, cx| {
                            let root = root.clone();
                            let _ = switch.update(cx, |shell, cx| {
                                if let Some(ix) = shell.set.position(&root) {
                                    shell.activate(ix, window, cx);
                                } else {
                                    shell.open(root, window, cx);
                                }
                            });
                        }),
                )
                .with_spring(
                    ("dove-project-toast-in", toast.born.elapsed().as_nanos() as u64 ^ toast.session.entity_id().as_u64()),
                    SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                    |card, shown| card.left(px(24.) * (1. - shown)).opacity(shown.clamp(0., 1.)),
                ),
        );
    }
    Some(
        div()
            .absolute()
            .right(px(TOAST_RIGHT))
            .bottom(bar_top + px(TOAST_ABOVE_BAR))
            .child(column)
            .into_any_element(),
    )
}

fn toast_card(t: &Tokens) -> Div {
    h_flex()
        .relative()
        .w(px(TOAST_WIDTH))
        .gap(px(10.))
        .px(px(14.))
        .py(px(12.))
        .rounded(px(14.))
        .backdrop_blur(t.popover_blur)
        .bg(t.popover_bg)
        .border_1()
        .border_color(t.glass_border)
        .shadow(vec![t.popover_shadow.clone()])
        .font_family(t.ui_font.clone())
        .occlude()
}

fn toast_title(text: String, t: &Tokens) -> Div {
    div()
        .truncate()
        .text_size(px(13.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text)
        .child(text)
}

fn toast_detail(text: String, t: &Tokens) -> Div {
    div()
        .truncate()
        .text_size(px(11.5))
        .line_height(px(14.))
        .text_color(t.text_muted)
        .child(text)
}
