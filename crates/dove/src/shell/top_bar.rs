//! The top bar (frame "Dove IDE · Code view", layer "Top bar"): the dove
//! mark (dove's menu), the project chip, the four views (Code, Agents,
//! Changes, Run) with what waits in them, the command field (Ctrl K), the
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
    actions::{CommandPalette, OpenSettings, ShowAgentsView, ShowBranches, ShowChangesView, ShowCodeView, ShowRunView},
    app_menu, lean, motion,
    chrome::top_strip::{caption_buttons, leading_inset, window_moves},
    kit::{self, Segmented, Tone},
    projects::ProjectSwitcher,
    shell::popups::{Anchors, Popup, ShellPopups, Slot, probe},
    theme::{Tokens, tokens, with_alpha},
};

/// The bar's height and the space between its parts.
pub const HEIGHT: Pixels = px(44.);
const GAP: Pixels = px(10.);
/// The command field's width.
const FIELD_WIDTH: Pixels = px(420.);
const FIELD_PLACEHOLDER: &str = "Search files, run a command, or ask AI";

/// The four views the bar switches between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewTab {
    Code,
    Agents,
    Changes,
    Run,
}

impl ViewTab {
    const ALL: [ViewTab; 4] = [ViewTab::Code, ViewTab::Agents, ViewTab::Changes, ViewTab::Run];

    fn label(self) -> &'static str {
        match self {
            ViewTab::Code => "Code",
            ViewTab::Agents => "Agents",
            ViewTab::Changes => "Changes",
            ViewTab::Run => "Run",
        }
    }

    fn icon(self) -> IconName {
        match self {
            ViewTab::Code => IconName::FileText,
            ViewTab::Agents => IconName::Bot,
            ViewTab::Changes => IconName::GitBranch,
            ViewTab::Run => IconName::Play,
        }
    }

    /// The design draws each glyph at its own size (layer "views").
    fn icon_size(self) -> f32 {
        match self {
            ViewTab::Code => 13.,
            ViewTab::Agents => 19.,
            ViewTab::Changes => 14.,
            ViewTab::Run => 15.,
        }
    }

    fn action(self) -> Box<dyn Action> {
        match self {
            ViewTab::Code => Box::new(ShowCodeView),
            ViewTab::Agents => Box::new(ShowAgentsView),
            ViewTab::Changes => Box::new(ShowChangesView),
            ViewTab::Run => Box::new(ShowRunView),
        }
    }
}

/// What the bar shows; the workspace fills it in each frame.
pub struct TopBarInfo {
    /// The open project's name, its letter and tile colour. None without one.
    pub project: Option<(SharedString, SharedString, Hsla)>,
    /// The view shown, when it is one of the four.
    pub view: Option<ViewTab>,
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

/// The mark is ink on a light tile in the dark theme, and the other way
/// round in the light one.
fn tile_mark(t: &Tokens) -> &'static str {
    if t.dark {
        "brand/dove-mark-ink.png"
    } else {
        "brand/dove-mark-cream.png"
    }
}

/// The dove mark: a 20px tile, the button for dove's menu.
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
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(6.))
                        .bg(t.mark_bg)
                        .child(img(tile_mark(t)).w(px(14.)).h(px(13.2))),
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

/// The project chip: its tile, name and a chevron; it opens the project
/// picker (lighter while it is open).
fn project_chip(name: SharedString, letter: SharedString, color: Hsla, open: bool, slot: Slot, t: &Tokens) -> impl IntoElement {
    let hover = t.veil(0x14);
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
        .when(!open, |this| {
            this.managed_tooltip(|window, cx| Tooltip::new("Switch project").action(&ProjectSwitcher, None).build(window, cx))
        })
        .child(probe(slot))
        .child(kit::avatar(letter, color, 20.).rounded(px(5.)).text_size(px(10.5)))
        .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
}

/// The command field: Ctrl K's home. While the palette is open its input
/// sits here.
fn command_field(input: Option<AnyElement>, keys: Option<SharedString>, slot: Slot, t: &Tokens) -> impl IntoElement {
    let open = input.is_some();
    let hover = t.veil(0x12);
    kit::field(t)
        .id("top-bar-field")
        .relative()
        // A narrow window, or a large text size (the whole window zooms),
        // takes the room from the field first, down to its search icon;
        // then from the branch chip.
        .flex_shrink(100.)
        .min_w(px(32.))
        .w(FIELD_WIDTH)
        .overflow_hidden()
        .h(px(30.))
        .pl(px(11.))
        .pr(px(6.))
        .when(open, |this| this.bg(t.shade(0x40)).border_color(with_alpha(t.blue, 0xe5)))
        .when(!open, |this| {
            this.cursor_text()
                .hover(move |this| this.bg(hover))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(CommandPalette), cx))
        })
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
                .child(match input {
                    Some(input) => div().flex_1().min_w_0().child(input),
                    None => div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(t.text_muted)
                        .child(FIELD_PLACEHOLDER),
                })
                // The design's key chips print in the secondary ink.
                .when_some(keys, |this, keys| this.child(kit::kbd(keys, t).text_color(t.text_secondary))),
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
        .hover(move |this| this.bg(lifted))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let _ = popups.update(cx, |popups, cx| popups.toggle(Popup::Settings, window, cx));
        })
        .when(!open, |this| {
            this.managed_tooltip_at(Placement::Bottom, move |window, cx| {
                let keys = keys.clone();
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
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().text_size(px(11.5)).text_color(t.text_secondary).child("All settings"))
                                .when_some(keys.clone(), |this, keys| {
                                    this.child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_secondary).child(keys))
                                }),
                        )
                })
                .build(window, cx)
            })
        })
        .child(probe(slot))
        .child(Icon::new(IconName::Settings).size(px(19.)).text_color(t.text_secondary).rotate(radians(angle.to_radians())));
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
        let TopBarInfo { project, view, needs_you, changes, branch, input, field_bounds, popups, anchors, open, settings_page } = self.info;
        let selected = view.and_then(|view| ViewTab::ALL.iter().position(|tab| *tab == view));
        let views = ViewTab::ALL.iter().fold(Segmented::new("top-bar-views").large(), |control, tab| {
            let trailing = match tab {
                ViewTab::Agents if needs_you > 0 => Some(
                    kit::tag(
                        if needs_you == 1 { "1 needs you".to_string() } else { format!("{needs_you} need you") },
                        Tone::Needs,
                        &t,
                    )
                    .into_any_element(),
                ),
                ViewTab::Changes if changes > 0 => Some(kit::count(changes.to_string(), &t).into_any_element()),
                _ => None,
            };
            control.item_with(tab.label(), Some(tab.icon()), trailing, None).icon_size(tab.icon_size())
        });
        let views = views.selected(selected).on_select(|ix, window, cx| {
            window.dispatch_action(ViewTab::ALL[ix].action(), cx);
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
                .when_some(project, |this, (name, letter, color)| {
                    this.child(project_chip(name, letter, color, open == Some(Popup::ProjectPicker), anchors.project.clone(), &t))
                        .child(kit::vertical_divider(18., &t))
                        .child(div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(views))
                })
                .child(div().flex_1().min_w(px(0.)))
                .child(command_field(input, crate::palette::keys_for(&CommandPalette, cx), field_bounds, &t))
                .child(div().flex_1().min_w(px(0.)))
                .when_some(branch, |this, branch| this.child(branch_chip(branch, anchors.branch.clone(), &t)))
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
