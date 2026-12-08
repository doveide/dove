//! `Settings · Desktop dock` (`design/dove-settings-desktop-dock-ivory.png`,
//! frame 19138): when the dock shows, how it snaps and stacks, what it does
//! on a double-click, approvals and notifications, its size and the glass's
//! opacity. Two rows the frame has no room for are added where they belong:
//! Position (the snap point on this monitor, also set by dragging) and
//! Agents (which agents get an avatar). Every change is saved to
//! `settings.json` and applied to the dock at once. Where there is no dock
//! (macOS, Linux) the page is only `Notify me when`, for the system
//! notifications ([`super::notices`]), with a line and Open Settings when
//! macOS was told not to show dove's.

use std::{rc::Rc, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    DesktopDock, platform,
    settings::{DockAgents, DockSettings, DockSize, DoubleClick, NotifyOn, ShowDock},
    snap::{Placement, SnapPoint},
};
use crate::{
    motion,
    permissions::{self, Action, Permission, Permissions, Status},
    theme::{Tokens, tokens},
};

// The frame's sizes.
const ROW_TITLE: f32 = 13.5;
const SEG_PAD: f32 = 2.;
const SEG_GAP: f32 = 2.;
const SEG_PAD_X: f32 = 12.;
const SEG_PAD_Y: f32 = 5.;
const SEG_RADIUS: f32 = 7.;
const TRACK_RADIUS: f32 = 9.;
const TOGGLE_W: f32 = 34.;
const TOGGLE_H: f32 = 20.;
const KNOB: f32 = 16.;
/// The position picker: a small screen with the eight snap points.
const PICKER_W: f32 = 64.;
const PICKER_H: f32 = 40.;
const PICKER_DOT: f32 = 8.;
const ROW_IN: Duration = Duration::from_millis(200);

const SHOW_LABELS: &[&str] = &["Always", "While agents run", "Off"];
const SHOWS: [ShowDock; 3] = [ShowDock::Always, ShowDock::WhileAgentsRun, ShowDock::Off];
const DOUBLE_LABELS: &[&str] = &["Last size", "Maximized", "Agents manager"];
const DOUBLES: [DoubleClick; 3] = [DoubleClick::LastSize, DoubleClick::Maximized, DoubleClick::AgentsManager];
const AGENT_LABELS: &[&str] = &["All", "Running", "Leads only"];
const AGENTS: [DockAgents; 3] = [DockAgents::All, DockAgents::Running, DockAgents::Leads];
const SIZE_LABELS: &[&str] = &["Compact", "Comfortable"];
const SIZES: [DockSize; 2] = [DockSize::Compact, DockSize::Comfortable];

/// The segmented controls, for their measured spans.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Show,
    Double,
    Agents,
    Size,
}

impl Choice {
    const ALL: [Choice; 4] = [Choice::Show, Choice::Double, Choice::Agents, Choice::Size];

    fn labels(self) -> &'static [&'static str] {
        match self {
            Choice::Show => SHOW_LABELS,
            Choice::Double => DOUBLE_LABELS,
            Choice::Agents => AGENT_LABELS,
            Choice::Size => SIZE_LABELS,
        }
    }

    fn selected(self, settings: &DockSettings) -> usize {
        let find = |position: Option<usize>| position.unwrap_or(0);
        match self {
            Choice::Show => find(SHOWS.iter().position(|show| *show == settings.show)),
            Choice::Double => find(DOUBLES.iter().position(|double| *double == settings.double_click)),
            Choice::Agents => find(AGENTS.iter().position(|agents| *agents == settings.agents)),
            Choice::Size => find(SIZES.iter().position(|size| *size == settings.size)),
        }
    }

    fn apply(self, ix: usize, settings: &mut DockSettings) {
        match self {
            Choice::Show => settings.show = SHOWS[ix],
            Choice::Double => settings.double_click = DOUBLES[ix],
            Choice::Agents => settings.agents = AGENTS[ix],
            Choice::Size => settings.size = SIZES[ix],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Switch {
    Snap,
    OnTop,
    Approvals,
    WindowsNotifications,
}

impl Switch {
    fn get(self, settings: &DockSettings) -> bool {
        match self {
            Switch::Snap => settings.snap,
            Switch::OnTop => settings.on_top,
            Switch::Approvals => settings.approvals,
            Switch::WindowsNotifications => settings.windows_notifications,
        }
    }

    fn flip(self, settings: &mut DockSettings) {
        let value = match self {
            Switch::Snap => &mut settings.snap,
            Switch::OnTop => &mut settings.on_top,
            Switch::Approvals => &mut settings.approvals,
            Switch::WindowsNotifications => &mut settings.windows_notifications,
        };
        *value = !*value;
    }
}

/// The "Notify me when" chips.
const NOTIFY_CHIPS: [(&str, fn(&mut NotifyOn) -> &mut bool); 4] = [
    ("needs you", |notify| &mut notify.needs_you),
    ("done", |notify| &mut notify.done),
    ("failed", |notify| &mut notify.failed),
    ("every edit", |notify| &mut notify.every_edit),
];

pub struct DesktopDockPage {
    /// The measured `(left, width)` of each option, by [`Choice`].
    spans: Vec<Option<Rc<[(Pixels, Pixels)]>>>,
    /// Bumped each time the page is shown, to replay the rows' entrance.
    generation: u64,
    /// Redraws when the Notifications permission changes.
    _permissions: Option<Subscription>,
}

impl DesktopDockPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let _permissions = Permissions::global(cx).map(|permissions| cx.observe(&permissions, |_, _, cx| cx.notify()));
        Self {
            spans: vec![None; Choice::ALL.len()],
            generation: 0,
            _permissions,
        }
    }

    /// The page was opened: replay the entrance.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        cx.notify();
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut DockSettings)) {
        DesktopDock::update_settings(change, cx);
        cx.notify();
    }

    fn spans(&mut self, choice: Choice, window: &Window, t: &Tokens) -> Rc<[(Pixels, Pixels)]> {
        let ix = Choice::ALL.iter().position(|candidate| *candidate == choice).unwrap_or(0);
        self.spans[ix]
            .get_or_insert_with(|| measure(choice.labels(), window, t))
            .clone()
    }

    fn render_choice(&mut self, choice: Choice, settings: &DockSettings, window: &Window, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let selected = choice.selected(settings);
        let spans = self.spans(choice, window, t);
        let thumb = spans.clone();
        let highlight = if t.dark { t.hover_bg } else { t.panel_bg };
        let shadow = t.shadow.opacity(0.47);
        let id = choice as usize;
        h_flex()
            .relative()
            .flex_none()
            .p(px(SEG_PAD))
            .gap(px(SEG_GAP))
            .rounded(px(TRACK_RADIUS))
            .bg(t.raised_bg)
            .child(
                div()
                    .absolute()
                    .top(px(SEG_PAD))
                    .bottom(px(SEG_PAD))
                    .rounded(px(SEG_RADIUS))
                    .bg(highlight)
                    .shadow(vec![BoxShadow {
                        color: shadow,
                        offset: point(px(0.), px(1.)),
                        blur_radius: px(3.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .with_spring(
                        ("dock-seg-thumb", id),
                        SpringAnimation::new(motion::spring_move()).to(selected as f32),
                        move |thumb_el, position| {
                            let Some(last) = thumb.len().checked_sub(1) else {
                                return thumb_el;
                            };
                            let position = position.clamp(0., last as f32);
                            let low = position.floor() as usize;
                            let high = (low + 1).min(last);
                            let fraction = position - low as f32;
                            let (left0, width0) = thumb[low];
                            let (left1, width1) = thumb[high];
                            thumb_el
                                .left(left0 + (left1 - left0) * fraction)
                                .w(width0 + (width1 - width0) * fraction)
                        },
                    ),
            )
            .children(choice.labels().iter().enumerate().map(|(option, label)| {
                let active = option == selected;
                let width = spans.get(option).map_or(px(0.), |span| span.1);
                let hover = t.text_secondary;
                div()
                    .id(ElementId::NamedInteger("dock-seg".into(), (id * 8 + option) as u64))
                    .relative()
                    .w(width)
                    .py(px(SEG_PAD_Y))
                    .flex()
                    .justify_center()
                    .text_size(t.row_size)
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { t.text } else { t.text_muted })
                    .when(!active, |segment| {
                        segment
                            .cursor_pointer()
                            .hover(move |style| style.text_color(hover))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.change(cx, |settings| choice.apply(option, settings))
                            }))
                    })
                    .child(*label)
            }))
            .into_any_element()
    }

    fn render_switch(&self, switch: Switch, settings: &DockSettings, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let on = switch.get(settings);
        let track_off = t.line_number;
        let track_on = t.accent;
        let knob = if t.dark { t.text } else { t.on_primary };
        let travel = TOGGLE_W - KNOB - 4.;
        div()
            .id(("dock-switch", switch as usize))
            .relative()
            .flex_none()
            .w(px(TOGGLE_W))
            .h(px(TOGGLE_H))
            .rounded(px(TOGGLE_H / 2.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.change(cx, |settings| switch.flip(settings))))
            .with_spring(
                ("dock-switch-knob", switch as usize),
                SpringAnimation::new(motion::spring_move()).to(on),
                move |track, phase| {
                    track.bg(phase.interpolate_clamped(track_off, track_on)).child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(2. + travel * phase.0.clamp(0., 1.)))
                            .size(px(KNOB))
                            .rounded_full()
                            .bg(knob),
                    )
                },
            )
            .into_any_element()
    }

    fn render_chips(&self, settings: &DockSettings, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mut notify = settings.notify;
        h_flex()
            .flex_none()
            .gap(px(6.))
            .children(NOTIFY_CHIPS.iter().enumerate().map(|(ix, (label, field))| {
                let on = *field(&mut notify);
                let field = *field;
                let hover = if on { t.accent.opacity(0.2) } else { t.hover_bg };
                div()
                    .id(("dock-notify", ix))
                    .flex_none()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(20.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .map(|chip| {
                        if on {
                            chip.bg(t.accent.opacity(0.12)).text_color(t.accent)
                        } else {
                            chip.border_1().border_color(t.border_strong).text_color(t.text_secondary)
                        }
                    })
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.change(cx, |settings| {
                            let value = field(&mut settings.notify);
                            *value = !*value;
                        })
                    }))
                    .child(*label)
            }))
            .into_any_element()
    }

    fn render_opacity(&self, settings: &DockSettings, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let step = |id: &'static str, icon: IconName, up: bool, cx: &mut Context<Self>| {
            let hover = t.text;
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .text_color(t.text_secondary)
                .hover(move |style| style.text_color(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.change(cx, |settings| settings.opacity = settings.stepped_opacity(up))
                }))
                .child(Icon::new(icon).size(px(13.)))
        };
        h_flex()
            .flex_none()
            .gap(px(8.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(TRACK_RADIUS))
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border_strong)
            .child(step("dock-opacity-down", IconName::Minus, false, cx))
            .child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(format!("{} %", settings.opacity)),
            )
            .child(step("dock-opacity-up", IconName::Plus, true, cx))
            .into_any_element()
    }

    /// A small screen with the eight snap points; the dock's is lit.
    fn render_position(&self, settings: &DockSettings, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let monitor = DesktopDock::monitor_id(cx);
        let current = monitor.as_deref().map(|id| settings.placement(id));
        let mut screen = div()
            .relative()
            .flex_none()
            .w(px(PICKER_W))
            .h(px(PICKER_H))
            .rounded(px(SEG_RADIUS))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border);
        let inset = 5.;
        for (ix, point) in SnapPoint::ALL.into_iter().enumerate() {
            let (fx, fy) = point.fractions();
            let lit = current == Some(Placement::Snapped(point));
            let x = inset + (PICKER_W - 2. - 2. * inset - PICKER_DOT) * fx;
            let y = inset + (PICKER_H - 2. - 2. * inset - PICKER_DOT) * fy;
            let (w, h) = if point.is_vertical() { (PICKER_DOT * 0.75, PICKER_DOT * 1.6) } else { (PICKER_DOT * 1.6, PICKER_DOT * 0.75) };
            let hover = t.text_secondary;
            let monitor = monitor.clone();
            screen = screen.child(
                div()
                    .id(("dock-position", ix))
                    .absolute()
                    .left(px(x + (PICKER_DOT - w) / 2.))
                    .top(px(y + (PICKER_DOT - h) / 2.))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(2.))
                    .bg(if lit { t.accent } else { t.text_muted.opacity(0.5) })
                    .when(!lit, |dot| dot.cursor_pointer().hover(move |style| style.bg(hover)))
                    .when_some(monitor.filter(|_| !lit), |dot, monitor| {
                        dot.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let monitor = monitor.clone();
                            this.change(cx, move |settings| {
                                settings.monitor = Some(monitor.clone());
                                settings.positions.insert(monitor, Placement::Snapped(point));
                            })
                        }))
                    }),
            );
        }
        screen.into_any_element()
    }

    /// The cards of the dock's own settings.
    fn dock_cards(&mut self, settings: &DockSettings, chips: AnyElement, window: &Window, t: &Tokens, cx: &mut Context<Self>) -> Vec<Div> {
        let show = self.render_choice(Choice::Show, settings, window, t, cx);
        let snap = self.render_switch(Switch::Snap, settings, t, cx);
        let position = self.render_position(settings, t, cx);
        let on_top = self.render_switch(Switch::OnTop, settings, t, cx);
        let double = self.render_choice(Choice::Double, settings, window, t, cx);
        let approvals = self.render_switch(Switch::Approvals, settings, t, cx);
        let agents = self.render_choice(Choice::Agents, settings, window, t, cx);
        let windows = self.render_switch(Switch::WindowsNotifications, settings, t, cx);
        let size = self.render_choice(Choice::Size, settings, window, t, cx);
        let opacity = self.render_opacity(settings, t, cx);
        vec![
            card(t)
                .child(row(
                    "Show the desktop dock",
                    Some("Appears when you minimize Dove while agents are running."),
                    show,
                    false,
                    t,
                ))
                .child(row(
                    "Snap",
                    Some("Magnet to screen corners and edge centres. Left and right edges turn it vertical."),
                    snap,
                    false,
                    t,
                ))
                .child(row(
                    "Position",
                    Some("Where it sits on this monitor. Drag the dock to put it anywhere."),
                    position,
                    false,
                    t,
                ))
                .child(row(
                    "Stay on top",
                    Some("Keep it above other windows, except full-screen apps and games."),
                    on_top,
                    false,
                    t,
                ))
                .child(row("Double-click opens", None, double, true, t)),
            card(t)
                .child(row(
                    "Approvals in the dock",
                    Some("Answer Allow / Deny right from the dock without opening Dove."),
                    approvals,
                    false,
                    t,
                ))
                .child(row(
                    "Agents",
                    Some("Which agents get an avatar and a row: Flock workers too, only those at work, or sessions only."),
                    agents,
                    false,
                    t,
                ))
                .child(row("Notify me when", None, chips, false, t))
                .child(row(
                    "Also show Windows notifications",
                    Some("Use the Windows notification centre when the dock is hidden behind a full-screen app."),
                    windows,
                    true,
                    t,
                )),
            card(t)
                .child(row("Size", None, size, false, t))
                .child(row(
                    "Opacity",
                    Some("How much of the desktop shows through the glass."),
                    opacity,
                    true,
                    t,
                )),
        ]
    }
}

/// `(left, width)` of each option inside its track, measured from the
/// labels so the highlight can slide between them.
fn measure(labels: &[&str], window: &Window, t: &Tokens) -> Rc<[(Pixels, Pixels)]> {
    let label_font = Font {
        weight: FontWeight::MEDIUM,
        ..font(t.ui_font.clone())
    };
    let mut left = px(SEG_PAD);
    labels
        .iter()
        .map(|label| {
            let run = TextRun {
                len: label.len(),
                font: label_font.clone(),
                color: t.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text_width = window
                .text_system()
                .shape_line(SharedString::from(*label), t.row_size, &[run], None)
                .width();
            let width = px(f32::from(text_width).ceil() + 2. * SEG_PAD_X);
            let span = (left, width);
            left += width + px(SEG_GAP);
            span
        })
        .collect()
}

/// A settings row: title, optional description, and its control.
fn row(title: &'static str, description: Option<&'static str>, control: AnyElement, last: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(20.))
        .py(px(12.))
        .px(px(16.))
        .items_center()
        .when(!last, |row| row.border_b_1().border_color(t.border))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(ROW_TITLE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(title),
                )
                .children(description.map(|description| {
                    div()
                        .text_size(t.row_size)
                        .line_height(px(18.))
                        .text_color(t.text_muted)
                        .child(description)
                })),
        )
        .child(div().flex_none().child(control))
}

/// "Notifications are off for dove" under `Notify me when`, with Open
/// Settings: macOS was told no, so none would show.
fn notifications_off(t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(20.))
        .py(px(10.))
        .px(px(16.))
        .items_center()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .child(Icon::new(IconName::CircleAlert).size(px(14.)).text_color(t.warning))
                .child(div().text_size(t.row_size).text_color(t.text).child("Notifications are off for dove")),
        )
        .child(permissions::button(Permission::Notifications, Action::OpenSettings, t))
}

fn card(t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .rounded(t.radius_popover)
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .overflow_hidden()
}

impl Render for DesktopDockPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let settings = DesktopDock::settings(cx);
        let chips = self.render_chips(&settings, &t, cx);
        let cards = if platform::supported() {
            self.dock_cards(&settings, chips, window, &t, cx)
        } else {
            let off = Permissions::global(cx)
                .is_some_and(|permissions| permissions.read(cx).status(Permission::Notifications) == Status::Denied);
            vec![card(&t)
                .child(row(
                    "Notify me when",
                    Some("Sends a system notification while Dove is in the background. Click it to open the agent."),
                    chips,
                    !off,
                    &t,
                ))
                .when(off, |card| card.child(notifications_off(&t)))]
        };
        let generation = self.generation;
        v_flex()
            .w_full()
            .gap(px(16.))
            .children(cards.into_iter().enumerate().map(|(ix, card)| {
                let delay = motion::stagger(ix, cx);
                let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
                div()
                    .relative()
                    .w_full()
                    .child(card)
                    .with_animation(
                        ElementId::NamedInteger("dock-settings-card".into(), (generation << 8) | ix as u64),
                        Animation::new(total),
                        move |card, t| {
                            let t = motion::delayed(t, delay, total);
                            let eased = 1. - (1. - t).powi(5);
                            card.opacity(eased).top(px(4. * (1. - eased)))
                        },
                    )
            }))
    }
}
