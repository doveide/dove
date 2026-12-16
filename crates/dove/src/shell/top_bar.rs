//! The top bar (frame "Dove IDE · Code view", layer "Top bar"): the dove
//! mark (dove's menu), the project chip, the four views (Code, Agents,
//! Changes, Run) with what waits in them and Binary while the project has a
//! binary open, the command field (Ctrl K), the
//! branch chip, the settings gear and the window's buttons. Its empty space
//! drags the window.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Placement,
    button::{Button, ButtonVariants as _},
    menu::DropdownMenu as _,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{CommandPalette, OpenSettings, ShowAgentsView, ShowBinaryView, ShowBranches, ShowChangesView, ShowCodeView, ShowRunView},
    app_menu,
    chrome::top_strip::{caption_buttons, leading_inset, window_moves},
    kit::{self, Control as _, Segmented, Tone},
    lean, motion,
    projects::ProjectSwitcher,
    shell::popups::{Anchors, Popup, ShellPopups, Slot, probe},
    theme::{Tokens, tokens, with_alpha},
};

/// The bar's height and the space between its parts.
pub const HEIGHT: Pixels = px(44.);
const GAP: Pixels = px(10.);
/// The command field's width (376 since the bell came in).
const FIELD_WIDTH: Pixels = px(376.);
const FIELD_PLACEHOLDER: &str = "Search files, run a command, or ask AI";

/// The views the bar switches between: four, and Binary while the project
/// has a binary open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewTab {
    Code,
    Agents,
    Changes,
    Run,
    Binary,
}

impl ViewTab {
    const ALL: [ViewTab; 5] = [ViewTab::Code, ViewTab::Agents, ViewTab::Changes, ViewTab::Run, ViewTab::Binary];

    /// The tabs the bar shows: Binary only with a binary open.
    pub fn shown(binary: bool) -> &'static [ViewTab] {
        if binary { &Self::ALL } else { &Self::ALL[..4] }
    }

    fn label(self) -> &'static str {
        match self {
            ViewTab::Code => "Code",
            ViewTab::Agents => "Agents",
            ViewTab::Changes => "Changes",
            ViewTab::Run => "Run",
            ViewTab::Binary => "Binary",
        }
    }

    fn icon(self) -> IconName {
        match self {
            ViewTab::Code => IconName::FileText,
            ViewTab::Agents => IconName::Bot,
            ViewTab::Changes => IconName::GitBranch,
            ViewTab::Run => IconName::Play,
            ViewTab::Binary => IconName::Binary,
        }
    }

    /// The design draws each glyph at its own size (layer "views").
    fn icon_size(self) -> f32 {
        match self {
            ViewTab::Code => 13.,
            ViewTab::Agents => 19.,
            ViewTab::Changes => 14.,
            ViewTab::Run => 15.,
            ViewTab::Binary => 14.,
        }
    }

    fn action(self) -> Box<dyn Action> {
        match self {
            ViewTab::Code => Box::new(ShowCodeView),
            ViewTab::Agents => Box::new(ShowAgentsView),
            ViewTab::Changes => Box::new(ShowChangesView),
            ViewTab::Run => Box::new(ShowRunView),
            ViewTab::Binary => Box::new(ShowBinaryView),
        }
    }
}

/// What the bar shows; the workspace fills it in each frame.
pub struct TopBarInfo {
    /// The open project's name, its letter and tile colour. None without one.
    pub project: Option<(SharedString, SharedString, Hsla)>,
    /// The view shown, when it is one of the bar's.
    pub view: Option<ViewTab>,
    /// The project has a binary open: the Binary tab shows.
    pub binary: bool,
    /// Tasks waiting on you (the Agents tab's tag).
    pub needs_you: usize,
    /// Changed files (the Changes tab's count).
    pub changes: usize,
    /// The checked-out branch.
    pub branch: Option<SharedString>,
    /// The palette's input while Ctrl K is open: it takes the field's place.
    pub input: Option<AnyElement>,
    /// Where the command field was laid out, for the palette to hang under.
    pub field_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The popups the bar's items open, where those items sit, and the
    /// one open.
    pub popups: WeakEntity<ShellPopups>,
    pub anchors: Rc<Anchors>,
    pub open: Option<Popup>,
    /// The Settings page is shown: the gear stays lifted.
    pub settings_page: bool,
    /// No project to show them yet (the first launch, the start screen):
    /// the four views are dimmed and can't be picked.
    pub views_off: bool,
}

#[derive(IntoElement)]
pub struct TopBar {
    info: TopBarInfo,
}

impl TopBar {
    pub fn new(info: TopBarInfo) -> Self {
        Self { info }
    }
}

/// The dove mark: a 20px tile, the button for dove's menu. The one-colour
/// mark on a light tile (`t.mark_bg`) in both themes, as the light frames
/// draw it too (169979).
fn mark(t: &Tokens, window: &mut Window, cx: &mut App) -> impl IntoElement {
    // The menu takes focus on the press that opens it, so what had focus is
    // noted first for its items to act there, and forgotten when it closes.
    let button = window.use_keyed_state("top-bar-mark-button", cx, |_, cx| cx.focus_handle()).read(cx).clone();
    let before = window.use_keyed_state("top-bar-mark-focus", cx, |_, _| None::<FocusHandle>);
    let (note, forget) = (before.clone(), before.clone());
    div()
        .flex_none()
        .capture_any_mouse_down(move |event, window, cx| {
            if event.button == MouseButton::Left {
                let focused = window.focused(cx);
                note.update(cx, |before, _| *before = focused);
            }
        })
        .child(
            Button::new("dove-mark")
                .track_focus(&button)
                .ghost()
                .rounded(px(6.))
                .size(px(20.))
                .p_0()
                .tooltip("Menu")
                .accessibility_label("Dove menu")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(6.))
                        .bg(t.mark_bg)
                        .child(kit::dove_mark(13.36, kit::Ground::Light)),
                )
                .dropdown_menu(move |menu, window, cx| {
                    let focused = before.read(cx).clone();
                    app_menu::mark_menu(menu, focused, &button, window, cx)
                })
                .on_open_change(move |open, _, cx| {
                    if !open {
                        forget.update(cx, |before, _| *before = None);
                    }
                }),
        )
}

/// The project chip: its tile, name and a chevron ("No project" without
/// one); it opens the project picker (lighter while it is open).
fn project_chip(project: Option<(SharedString, SharedString, Hsla)>, open: bool, slot: Slot, t: &Tokens) -> impl IntoElement {
    let hover = t.veil(0x14);
    let name = match &project {
        Some((name, _, _)) => format!("Project: {name}"),
        None => "No project".to_string(),
    };
    div()
        .id("top-bar-project")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .pt(px(4.))
        .pb(px(4.))
        .pl(px(5.))
        .pr(px(8.))
        .rounded(px(7.))
        .bg(if open { t.veil(0x1f) } else { t.veil(0x0d) })
        .cursor_pointer()
        .when(!open, |this| this.hover(move |this| this.bg(hover)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ProjectSwitcher), cx))
        .control(accesskit::Role::Button, name, t)
        .aria_expanded(open)
        .when(!open, |this| {
            this.managed_tooltip(|window, cx| Tooltip::new("Switch project").action(&ProjectSwitcher, None).build(window, cx))
        })
        .child(probe(slot))
        .map(|this| match project {
            Some((name, letter, color)) => this
                .child(kit::avatar(letter, color, 20.).rounded(px(5.)).text_size(px(10.5)))
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name)),
            None => this.child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("No project")),
        })
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
}

/// The command field: Ctrl K's home. While the palette is open its input
/// sits here. A narrow window (`crate::narrow`) shortens it to its icon and
/// keys (`compact`), then to a search button (`button`); open, it takes
/// its full width again.
fn command_field(
    input: Option<AnyElement>,
    keys: Option<SharedString>,
    compact: bool,
    button: bool,
    slot: Slot,
    t: &Tokens,
) -> impl IntoElement {
    let open = input.is_some();
    let hover = t.veil(0x12);
    let (compact, button) = (compact && !open, button && !open);
    kit::field(t)
        .id("top-bar-field")
        .relative()
        // A narrow window, or a large text size (the whole window zooms),
        // takes the room from the field first, down to its search icon;
        // then from the branch chip.
        .flex_shrink(100.)
        .min_w(px(32.))
        .map(|this| {
            if button {
                this.flex_none().w(px(30.)).justify_center().px_0()
            } else if compact {
                this.flex_none().h(px(28.)).px(px(9.)).gap(px(6.))
            } else {
                this.w(FIELD_WIDTH).h(px(30.)).pl(px(11.)).pr(px(6.))
            }
        })
        .when(button, |this| this.h(px(30.)))
        .overflow_hidden()
        .when(open, |this| this.bg(t.shade(0x40)).border_color(with_alpha(t.blue, 0xe5)))
        .when(!open, |this| {
            this.cursor_text()
                .hover(move |this| this.bg(hover))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(CommandPalette), cx))
                .control(accesskit::Role::Button, FIELD_PLACEHOLDER, t)
        })
        .when_some(keys.clone().filter(|_| !open), |this, keys| this.aria_keyshortcuts(keys))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(probe(slot))
        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
        // The key chip wraps out of sight (the line clips) once the field
        // has no room for it whole.
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex_wrap()
                .items_center()
                .gap_x(px(9.))
                .overflow_hidden()
                .when(!compact && !button, |this| {
                    this.child(match input {
                        Some(input) => div().flex_1().min_w_0().child(input),
                        None => div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text_muted).child(FIELD_PLACEHOLDER),
                    })
                })
                // The design's key chips print in the secondary ink.
                .when_some(keys.filter(|_| !button), |this, keys| this.child(kit::kbd(keys, t).text_color(t.text_secondary))),
        )
}

/// The branch chip: the checked-out branch; it opens the branch menu.
fn branch_chip(branch: SharedString, slot: Slot, t: &Tokens) -> impl IntoElement {
    let hover = t.veil(0x14);
    div()
        .id("top-bar-branch")
        .relative()
        .flex()
        .flex_shrink(1.)
        .min_w(px(34.))
        .max_w(px(260.))
        .overflow_hidden()
        .items_center()
        .gap(px(6.))
        .pt(px(4.))
        .pb(px(4.))
        .pl(px(9.))
        .pr(px(10.))
        .rounded(px(7.))
        .bg(t.veil(0x0d))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowBranches), cx))
        .control(accesskit::Role::Button, format!("Branch: {branch}"), t)
        .child(probe(slot))
        .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text_secondary).child(branch))
}

/// How far the gear turns while hovered, and how long the turn takes.
const SPIN_DEGREES: f32 = 75.;
const SPIN: Duration = Duration::from_millis(300);

/// The gear's hover turn: where it started from, towards which end, since
/// when.
#[derive(Default)]
struct Spin {
    hovered: bool,
    from: f32,
    since: Option<Instant>,
}

/// The gear's angle, `elapsed` into a turn of `duration` from `from` to
/// `to` degrees, eased out (fast, then settling).
fn spin_angle(from: f32, to: f32, elapsed: Duration, duration: Duration) -> f32 {
    let progress = if duration.is_zero() { 1. } else { (elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.) };
    let eased = 1. - (1. - progress).powi(3);
    from + (to - from) * eased
}

impl Spin {
    fn angle(&self, duration: Duration) -> f32 {
        let to = if self.hovered { SPIN_DEGREES } else { 0. };
        self.since.map_or(to, |since| spin_angle(self.from, to, since.elapsed(), duration))
    }
}

/// The bell: it opens the notifications ([`crate::notify::centre`]). A
/// yellow count says how many things need you; a blue dot that others are
/// unread. Paused, it says so ("Paused for 1 hour").
fn bell_button(popups: WeakEntity<ShellPopups>, open: bool, slot: Slot, t: &Tokens, cx: &App) -> impl IntoElement {
    let lifted = t.veil(0x1f);
    let needs = crate::notify::needs_count(cx);
    let unread = crate::notify::unread_count(cx);
    let now = chrono::Local::now();
    let paused = crate::notify::paused_until(now).map(|until| crate::notify::pause_label(until, now));
    let paused_chip = paused.is_some();
    let mut name = "Notifications".to_string();
    if needs > 0 {
        name.push_str(&format!(", {needs} need you"));
    } else if unread > 0 {
        name.push_str(&format!(", {unread} unread"));
    }
    if let Some(paused) = &paused {
        name.push_str(&format!(", {paused}"));
    }
    div()
        .id("top-bar-bell")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(7.))
        .cursor_pointer()
        .map(|this| match &paused {
            Some(_) => this.h(px(24.)).pl(px(8.)).pr(px(9.)).bg(lifted),
            None => this.size(px(30.)).when(open, |this| this.bg(lifted)),
        })
        .hover(move |this| this.bg(lifted))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .control(accesskit::Role::Button, name, t)
        .aria_expanded(open)
        .on_click(move |_, window, cx| {
            let _ = popups.update(cx, |popups, cx| popups.toggle(Popup::Notifications, window, cx));
        })
        .when(!open, |this| this.managed_tooltip_at(Placement::Bottom, |window, cx| Tooltip::new("Notifications").build(window, cx)))
        .child(probe(slot))
        .child(Icon::new(if paused.is_some() { IconName::BellOff } else { IconName::Bell }).size(px(16.)).text_color(t.text_secondary))
        .when_some(paused, |this, label| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(label)))
        .when(needs > 0, |this| {
            this.child(
                div()
                    .absolute()
                    .top(px(-2.))
                    .left(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(14.))
                    .min_w(px(16.))
                    .px(px(4.))
                    .rounded(px(7.))
                    .bg(t.yellow)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.chrome_bg)
                    .child(if needs > 9 { "9+".to_string() } else { needs.to_string() }),
            )
        })
        .when(needs == 0 && unread > 0, |this| {
            // On the bell itself, also when the chip says it's paused.
            let dot = div().absolute().size(px(7.)).rounded_full().bg(t.blue);
            this.child(if paused_chip { dot.top(px(2.)).left(px(19.)) } else { dot.top(px(5.)).right(px(5.)) })
        })
}

/// Compact top-bar pill shown when a newer Dove release is available.
fn update_pill(version: String, t: &Tokens) -> impl IntoElement {
    let label = format!("Update {version}");
    div()
        .id("top-bar-update")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(24.))
        .px(px(9.))
        .rounded(px(12.))
        .bg(with_alpha(t.blue, 0x1f))
        .border_1()
        .border_color(with_alpha(t.blue, 0x4d))
        .cursor_pointer()
        .control(accesskit::Role::Button, format!("Dove {version} is available"), t)
        .hover(|this| this.bg(with_alpha(t.blue, 0x2e)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, window, cx| super::updates::open_available_update(window, cx))
        .child(Icon::new(IconName::CircleArrowUp).size(px(13.)).text_color(t.blue))
        .child(div().text_size(px(11.5)).line_height(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.blue).child(label))
}

/// The settings gear: it opens the quick settings popover. Hovered, it
/// says so with the full page's shortcut, and turns a little (not under
/// reduced motion or the lean look).
fn settings_button(
    popups: WeakEntity<ShellPopups>,
    open: bool,
    page: bool,
    slot: Slot,
    t: &Tokens,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    // Hovered, open, or on the Settings page alike: the design's lifted gear.
    let lifted = t.veil(0x1f);
    let spin = window.use_keyed_state("top-bar-settings-spin", cx, |_, _| Spin::default());
    let duration = if lean::is_on(cx) { Duration::ZERO } else { motion::duration(SPIN, cx) };
    let angle = if duration.is_zero() { 0. } else { spin.read(cx).angle(duration) };
    let turning = spin.read(cx).since.is_some_and(|since| since.elapsed() < duration);
    if turning {
        window.request_animation_frame();
    }
    let keys = crate::palette::keys_for(&OpenSettings, cx);
    let attention = super::updates::has_attention(cx);
    let update_note = super::updates::gear_note(cx);
    // The tooltip takes the button's own hover listener; the turn listens
    // on a wrapper of the same size.
    let button = div()
        .id("top-bar-settings")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(30.))
        .rounded(px(7.))
        .cursor_pointer()
        .when(open || page, |this| this.bg(lifted))
        .control(accesskit::Role::Button, "Quick settings", t)
        .aria_expanded(open)
        .hover(move |this| this.bg(lifted))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let _ = popups.update(cx, |popups, cx| popups.toggle(Popup::Settings, window, cx));
        })
        .when(!open, |this| {
            this.managed_tooltip_at(Placement::Bottom, move |window, cx| {
                let keys = keys.clone();
                let update_note = update_note.clone();
                Tooltip::element(move |_, cx| {
                    let t = tokens(cx);
                    // The design pads this two-line tip 6/10, two pixels
                    // more than the one-line tips Tooltip draws.
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .py(px(2.))
                        .px(px(2.))
                        .line_height(px(15.))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Quick settings"))
                        .when_some(update_note.clone(), |this, note| this.child(div().text_size(px(11.5)).text_color(t.blue).child(note)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().text_size(px(11.5)).text_color(t.text_secondary).child("All settings"))
                                .when_some(keys.clone(), |this, keys| {
                                    this.child(
                                        div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_secondary).child(keys),
                                    )
                                }),
                        )
                })
                .build(window, cx)
            })
        })
        .child(probe(slot))
        .child(Icon::new(IconName::Settings).size(px(19.)).text_color(t.text_secondary).rotate(radians(angle.to_radians())))
        .when(attention, |this| this.child(div().absolute().top(px(5.)).right(px(5.)).size(px(7.)).rounded_full().bg(t.blue)));
    div().id("top-bar-settings-turn").flex_none().child(button).on_hover(move |hovered, _, cx| {
        let hovered = *hovered;
        spin.update(cx, |spin, cx| {
            if spin.hovered != hovered {
                spin.from = spin.angle(duration);
                spin.hovered = hovered;
                spin.since = Some(Instant::now());
                cx.notify();
            }
        });
    })
}

impl RenderOnce for TopBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let TopBarInfo {
            project,
            view,
            binary,
            needs_you,
            changes,
            branch,
            input,
            field_bounds,
            popups,
            anchors,
            open,
            settings_page,
            views_off,
        } = self.info;
        // A narrow window (`crate::narrow`): the Agents tag is its count, the
        // tabs then lose their labels, the field shrinks and the branch
        // chip leaves. A fifth tab (Binary) needs the room sooner.
        let fit = crate::narrow::Fit::of_tabs(window, binary);
        let tabs = ViewTab::shown(binary);
        let selected = view.and_then(|view| tabs.iter().position(|tab| *tab == view));
        let views = tabs.iter().fold(Segmented::new("top-bar-views").large().name("Views"), |control, tab| {
            let trailing = match tab {
                ViewTab::Agents if needs_you > 0 => Some(
                    kit::tag(
                        if fit.compact_bar {
                            needs_you.to_string()
                        } else if needs_you == 1 {
                            "1 needs you".to_string()
                        } else {
                            format!("{needs_you} need you")
                        },
                        Tone::Needs,
                        &t,
                    )
                    .into_any_element(),
                ),
                ViewTab::Changes if changes > 0 => Some(kit::count(changes.to_string(), &t).into_any_element()),
                _ => None,
            };
            let (label, tooltip) = if fit.icon_tabs { ("", Some(SharedString::from(tab.label()))) } else { (tab.label(), None) };
            control.item_with(label, Some(tab.icon()), trailing, tooltip).icon_size(tab.icon_size())
        });
        let views = views.selected(selected).on_select(move |ix, window, cx| {
            if let Some(tab) = tabs.get(ix) {
                window.dispatch_action(tab.action(), cx);
            }
        });
        let captions = caption_buttons(window, cx, &t);
        let bar = window_moves(
            div().id("top-bar").flex().flex_none().items_center().w_full().h(HEIGHT).bg(t.chrome_bg),
            "top-bar-drag",
            window,
            cx,
        );
        let client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        bar.child(
            div()
                .id("top-bar-content")
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap(GAP)
                .pl(leading_inset(window) - px(2.))
                .when(!cfg!(target_family = "wasm"), |this| this.window_control_area(WindowControlArea::Drag))
                .when(cfg!(target_os = "linux") && client_decorated, |this| {
                    this.on_mouse_down(MouseButton::Right, |event, window, _| window.show_window_menu(event.position))
                })
                .child(mark(&t, window, cx))
                .child(project_chip(project, open == Some(Popup::ProjectPicker), anchors.project.clone(), &t))
                .child(kit::vertical_divider(18., &t))
                .child(
                    div()
                        .relative()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(views_off, |this| this.opacity(0.3))
                        .child(views)
                        .when(views_off, |this| this.child(div().absolute().inset_0().occlude())),
                )
                .child(div().flex_1().min_w(px(0.)))
                .child(command_field(
                    input,
                    crate::palette::keys_for(&CommandPalette, cx),
                    fit.short_field,
                    fit.icon_tabs,
                    field_bounds,
                    &t,
                ))
                .child(div().flex_1().min_w(px(0.)))
                .when_some(branch.filter(|_| !fit.compact_bar), |this, branch| this.child(branch_chip(branch, anchors.branch.clone(), &t)))
                .when_some(super::updates::newer_version(cx).filter(|_| !fit.compact_bar), |this, version| {
                    this.child(update_pill(version, &t))
                })
                .child(bell_button(popups.clone(), open == Some(Popup::Notifications), anchors.bell.clone(), &t, cx))
                .child(settings_button(popups, open == Some(Popup::Settings), settings_page, anchors.settings.clone(), &t, window, cx))
                .when(captions.is_none(), |this| this.pr(px(14.))),
        )
        // The window's buttons sit 10px apart, as the bar's other parts do.
        .children(captions.map(|captions| captions.gap(GAP).pl(GAP)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn the_binary_tab_shows_only_with_a_binary_open() {
        assert!(!ViewTab::shown(false).contains(&ViewTab::Binary));
        assert_eq!(ViewTab::shown(true).last(), Some(&ViewTab::Binary), "it comes after Run");
        assert_eq!(&ViewTab::shown(true)[..4], ViewTab::shown(false), "the four keep their places");
    }

    #[test]
    fn the_gear_turns_eased_and_stops_at_the_end() {
        let turn = Duration::from_millis(300);
        assert_eq!(spin_angle(0., 75., Duration::ZERO, turn), 0.);
        assert_eq!(spin_angle(0., 75., Duration::from_millis(900), turn), 75.);
        // Eased out: past half way at half the time.
        assert!(spin_angle(0., 75., Duration::from_millis(150), turn) > 37.5);
        // Leaving mid-turn goes back from where it is.
        assert_eq!(spin_angle(40., 0., turn, turn), 0.);
        assert_eq!(spin_angle(40., 0., Duration::ZERO, turn), 40.);
        // No motion: straight to the end.
        assert_eq!(spin_angle(0., 75., Duration::ZERO, Duration::ZERO), 75.);
    }
}
