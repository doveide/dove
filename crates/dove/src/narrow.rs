//! Narrow windows (frames "Narrow window · Code view at 1024 × 700",
//! "Agents panel slides over", "Agents board at 1024" and the sheet
//! "Narrow windows · how the layout adapts"): nothing hides behind a menu
//! as the window gets smaller. Panes turn into rails with the same icons
//! and open over the editor when you need them.
//!
//! - [`Fit`] says what each width asks for; every surface that adapts reads
//!   it from the window ([`Fit::of`]).
//! - The Code view's Files sidebar (under 1200 px) and agents panel (under
//!   1100 px) leave their docks for rails at the window's edges
//!   ([`left_rail`], [`agents_rail`]); a click on a rail opens its pane over
//!   the editor ([`sidebar_over`], [`agents_over`]), and the pane's pin keeps
//!   it docked anyway. The workspace owns which is railed and which is open
//!   (`workspace::code_layout`).

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{DockPlacement, NodeId},
    kbd::Kbd,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::MaximizeAgentsPanel,
    kit::{self, Control as _, MenuItem, Role},
    panes::{sidebar::SidebarTab, skin::menus},
    tasks,
    theme::{Tokens, with_alpha},
    workspace::Workspace,
};

/// Below these widths (the window's, in px) each part of the layout adapts.
const SIDEBAR_RAIL_BELOW: f32 = 1200.;
const AGENTS_RAIL_BELOW: f32 = 1100.;
const SHORT_FIELD_BELOW: f32 = 1240.;
const COMPACT_BAR_BELOW: f32 = 1100.;
const ICON_TABS_BELOW: f32 = 880.;
const BOARD_TABS_BELOW: f32 = 1200.;

/// A rail's width (each sits beside a 1px hairline).
pub const RAIL_WIDTH: Pixels = px(44.);
/// The panes that open over the editor from a rail.
pub const SIDEBAR_OVER_WIDTH: Pixels = px(264.);
pub const AGENTS_OVER_WIDTH: Pixels = px(344.);

/// What a window this wide shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fit {
    /// The Files sidebar is a rail of icons; a click opens it over the editor.
    pub sidebar_rail: bool,
    /// The agents panel is a rail with the count of what needs you; it
    /// slides over, or can stay open.
    pub agents_rail: bool,
    /// The top bar's command field is only its icon and Ctrl K (its words
    /// would show cut to a letter or two).
    pub short_field: bool,
    /// The branch chip leaves the top bar; the status bar keeps the
    /// branch, the agents, the line and the language.
    pub compact_bar: bool,
    /// The view tabs keep their icons and counts; search becomes a button;
    /// the status bar keeps the branch and what needs you.
    pub icon_tabs: bool,
    /// The Agents board shows one column at a time, picked above a grid.
    pub board_tabs: bool,
}

impl Fit {
    pub fn for_width(width: Pixels) -> Self {
        let width = f32::from(width);
        Self {
            sidebar_rail: width < SIDEBAR_RAIL_BELOW,
            agents_rail: width < AGENTS_RAIL_BELOW,
            short_field: width < SHORT_FIELD_BELOW,
            compact_bar: width < COMPACT_BAR_BELOW,
            icon_tabs: width < ICON_TABS_BELOW,
            board_tabs: width < BOARD_TABS_BELOW,
        }
    }

    /// What `window`, at its width now, shows.
    pub fn of(window: &Window) -> Self {
        Self::for_width(window.viewport_size().width)
    }
}

/// Which railed pane is open over the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    Sidebar,
    Agents,
}

/// What the agents panel's header needs to know of where the panel is: it
/// slides over a narrow window's editor now (its pin docks it), it is
/// pinned in a narrow window (its pin sends it back to the rail), or it
/// takes the whole Code view; where Settings › Layout has it sit, and its
/// group in a side dock, which its header drags it out of.
#[derive(Clone, Copy, Default)]
pub struct AgentsPin {
    pub sliding: bool,
    pub pinned: bool,
    pub maximized: bool,
    pub place: Option<DockPlacement>,
    pub docked: Option<NodeId>,
}

impl Global for AgentsPin {}

/// The agents panel's pin, when the window is narrow enough to have one:
/// "Keep the panel open" while it slides over, lit while it is pinned.
pub fn agents_pin(t: &Tokens, cx: &App) -> Option<AnyElement> {
    let pin = cx.try_global::<AgentsPin>().copied().unwrap_or_default();
    if !pin.sliding && !pin.pinned {
        return None;
    }
    let label = if pin.pinned { "Let the panel slide over the editor" } else { "Keep the panel open" };
    let hover = t.surface_hover;
    Some(
        div()
            .id("agents-panel-pin")
            .flex()
            .flex_none()
            .items_center()
            .py(px(3.))
            .px(px(4.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(pin.pinned, |this| this.bg(t.surface_active))
            .hover(move |this| this.bg(hover))
            .control(gpui_kit::accesskit::Role::Button, label, t)
            .aria_toggled(if pin.pinned { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False })
            .managed_tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
            .on_click(|_, window, cx| {
                cx.stop_propagation();
                with_workspace(window, cx, |workspace, window, cx| workspace.pin_agents_panel(window, cx));
            })
            .child(Icon::new(IconName::PanelLeft).size(px(15.)).text_color(t.text_secondary))
            .into_any_element(),
    )
}

/// The menu of the agents panel's Move button.
const PLACE_MENU: u64 = 1;
const PLACE_MENU_WIDTH: f32 = 220.;

/// The agents panel's Move: a menu of where it can sit.
pub fn agents_move(t: &Tokens, window: &mut Window, cx: &mut App) -> AnyElement {
    let slot = menus::slot("agents-panel-place".into(), window, cx);
    let open = menus::is_open(&slot, PLACE_MENU, cx);
    let hover = t.surface_hover;
    let button = div()
        .id("agents-panel-move")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(px(5.))
        .cursor_pointer()
        .when(open, |this| this.bg(t.surface_active))
        .hover(move |this| this.bg(hover))
        .control(gpui_kit::accesskit::Role::Button, "Move the panel", t)
        .aria_expanded(open)
        .managed_tooltip(|window, cx| Tooltip::new("Move the panel").build(window, cx))
        .child(menus::probe(&slot, PLACE_MENU, cx))
        .child(Icon::new(IconName::Move).size(px(15.)).text_color(t.text_secondary));
    let overlay = menus::overlay(&slot, cx);
    div()
        .flex_none()
        .child(button.on_click(move |_, window, cx| {
            cx.stop_propagation();
            let place = cx.try_global::<AgentsPin>().and_then(|pin| pin.place);
            let mut items = vec![MenuItem::section("Agents panel sits")];
            for (label, icon, to) in [
                ("On the right", IconName::PanelRight, DockPlacement::Right),
                ("On the left", IconName::PanelLeft, DockPlacement::Left),
                ("In the editor area", IconName::LayoutGrid, DockPlacement::Center),
            ] {
                items.push(MenuItem::new(label).icon(icon).check_icon(place == Some(to)).on_select(move |window, cx| {
                    with_workspace(window, cx, move |workspace, window, cx| workspace.set_agents_place(to, window, cx));
                }));
            }
            let at = menus::trigger(&slot, PLACE_MENU, cx);
            let corner = point(at.right(), at.bottom() + px(4.));
            menus::open(&slot, PLACE_MENU, items, corner, Anchor::TopRight, PLACE_MENU_WIDTH, window, cx);
        }))
        .children(overlay)
        .into_any_element()
}

/// The agents panel's group while it sits at a side of the editor, which its
/// header drags it out of.
pub fn agents_docked(cx: &App) -> Option<NodeId> {
    cx.try_global::<AgentsPin>().and_then(|pin| pin.docked)
}

/// Whether the agents panel takes the whole Code view.
pub fn agents_maximized(cx: &App) -> bool {
    cx.try_global::<AgentsPin>().is_some_and(|pin| pin.maximized)
}

/// The agents panel's Maximize: it takes the whole Code view; the same
/// again gives the editor its room back.
pub fn agents_maximize(t: &Tokens, cx: &App) -> AnyElement {
    let maximized = agents_maximized(cx);
    let (label, icon) = if maximized { ("Restore size", IconName::Minimize2) } else { ("Maximize", IconName::Maximize2) };
    let hover = t.surface_hover;
    div()
        .id("agents-panel-maximize")
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(px(5.))
        .cursor_pointer()
        .when(maximized, |this| this.bg(t.surface_active))
        .hover(move |this| this.bg(hover))
        .control(gpui_kit::accesskit::Role::Button, label, t)
        .managed_tooltip(move |window, cx| {
            Tooltip::new(label).key_binding(Kbd::global_binding_for_action(&MaximizeAgentsPanel, window)).build(window, cx)
        })
        .on_click(|_, window, cx| {
            cx.stop_propagation();
            with_workspace(window, cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
        })
        .child(Icon::new(icon).size(px(16.)).text_color(if maximized { t.text } else { t.text_secondary }))
        .into_any_element()
}

/// Run `then` on the window's workspace once the current update is done.
fn with_workspace(window: &mut Window, cx: &mut App, then: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| then(workspace, window, cx));
    });
}

/// A rail's square button: 34px, radius 8, lit while `on`.
fn rail_button(id: impl Into<ElementId>, icon: IconName, icon_size: f32, on: bool, label: SharedString, t: &Tokens) -> Stateful<Div> {
    let hover = t.surface_hover;
    let tip = label.clone();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(34.))
        .rounded(px(8.))
        .cursor_pointer()
        .when(on, |this| this.bg(t.surface_active))
        .when(!on, |this| this.hover(move |this| this.bg(hover)))
        .control(gpui_kit::accesskit::Role::Button, label, t)
        .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(Icon::new(icon).size(px(icon_size)).text_color(if on { t.text } else { t.text_muted }))
}

fn tab_icon(tab: SidebarTab) -> (IconName, f32) {
    match tab {
        SidebarTab::Files => (IconName::FolderOpen, 14.),
        SidebarTab::Search => (IconName::Search, 14.),
        SidebarTab::Outline => (IconName::ListChecks, 15.),
    }
}

/// The Files sidebar as a rail ("left rail", 44px): Files, Search and
/// Outline, the one shown lit; each opens the sidebar over the editor on
/// its tab, and the panel button at the foot keeps it docked.
pub fn left_rail(tab: SidebarTab, open: bool, t: &Tokens) -> impl IntoElement {
    div()
        .id("narrow-left-rail")
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .w(RAIL_WIDTH)
        .h_full()
        .gap(px(4.))
        .py(px(8.))
        .px(px(5.))
        .bg(t.chrome_bg)
        .role(gpui_kit::accesskit::Role::Toolbar)
        .aria_label("Files, Search and Outline")
        .children(SidebarTab::ALL.into_iter().map(|each| {
            let (icon, size) = tab_icon(each);
            let label: SharedString = if open && each == tab { format!("Close {}", each.label()).into() } else { each.label().into() };
            rail_button(("narrow-rail-tab", each as usize), icon, size, each == tab, label, t).on_click(move |_, window, cx| {
                cx.stop_propagation();
                with_workspace(window, cx, move |workspace, window, cx| workspace.toggle_sidebar_over(each, window, cx));
            })
        }))
        .child(div().flex_1())
        .child(
            rail_button("narrow-rail-pin", IconName::PanelLeft, 15., false, "Keep the sidebar open beside the editor".into(), t).on_click(
                |_, window, cx| {
                    cx.stop_propagation();
                    with_workspace(window, cx, |workspace, window, cx| workspace.pin_sidebar(window, cx));
                },
            ),
        )
}

/// The agents panel as a rail ("agents rail", 44px): the bot (the panel
/// slides over), the count of the project's (at `root`) tasks that need
/// you, the shown task's agents by role, and Ask AI at the foot.
pub fn agents_rail(root: &std::path::Path, open: bool, cx: &App) -> impl IntoElement {
    let t = crate::theme::tokens(cx);
    let needs = tasks::counts_of(Some(root), cx).needs;
    let roles: Vec<(Role, SharedString)> = crate::panes::agents_panel::shown_task(cx)
        .map(|task| {
            task.agents
                .iter()
                .map(|agent| (agent.role, SharedString::from(format!("{}: {}", agent.role.label(), agent.activity))))
                .collect()
        })
        .unwrap_or_default();
    let open_panel = |_: &ClickEvent, window: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        with_workspace(window, cx, |workspace, window, cx| workspace.toggle_agents_over(window, cx));
    };
    div()
        .id("narrow-agents-rail")
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .w(RAIL_WIDTH)
        .h_full()
        .gap(px(6.))
        .py(px(8.))
        .px(px(5.))
        .bg(t.chrome_bg)
        .role(gpui_kit::accesskit::Role::Toolbar)
        .aria_label("Agents")
        .child(
            rail_button(
                "narrow-rail-agents",
                IconName::Bot,
                19.,
                open,
                if open { "Close the agents panel" } else { "Agents panel" }.into(),
                &t,
            )
            .on_click(open_panel),
        )
        .when(needs > 0, |this| {
            this.child(
                div()
                    .id("narrow-rail-needs")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .h(px(16.))
                    .min_w(px(18.))
                    .px(px(5.))
                    .rounded(px(8.))
                    .bg(t.yellow)
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.chrome_bg)
                    .role(gpui_kit::accesskit::Role::Status)
                    .aria_label(if needs == 1 { "1 task needs you".to_string() } else { format!("{needs} tasks need you") })
                    .child(needs.to_string()),
            )
        })
        .when(!roles.is_empty(), |this| this.child(div().flex_none().h(px(0.))))
        .children(roles.into_iter().enumerate().map(|(ix, (role, label))| {
            let hover = with_alpha(role.color(&t), 0x3a);
            div()
                .id(("narrow-rail-agent", ix))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(7.))
                .bg(with_alpha(role.color(&t), 0x24))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .control(gpui_kit::accesskit::Role::Button, label.clone(), &t)
                .managed_tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .on_click(open_panel)
                .child(kit::role_icon(role, if role == Role::Worker { 13. } else { 15. }, &t))
        }))
        .child(div().flex_1())
        .child(
            div()
                .id("narrow-rail-ask")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .control(gpui_kit::accesskit::Role::Button, "Ask AI", &t)
                .managed_tooltip(|window, cx| Tooltip::new("Ask AI").build(window, cx))
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    with_workspace(window, cx, |workspace, window, cx| workspace.ask_from_rail(window, cx));
                })
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple)),
        )
}

/// The sidebar over the editor, right of its rail: the pane's own drawing
/// at 264px with a shadow over the editor.
pub fn sidebar_over(view: AnyView, t: &Tokens) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(RAIL_WIDTH + px(1.))
        .w(SIDEBAR_OVER_WIDTH)
        .bg(t.chrome_bg)
        .shadow(vec![side_shadow(12., t)])
        .occlude()
        .child(view)
}

/// The agents panel sliding over the editor, left of its rail (344px, its
/// shadow cast left: `#000000a0 -12,0 r40`).
pub fn agents_over(view: AnyView, t: &Tokens) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(RAIL_WIDTH + px(1.))
        .w(AGENTS_OVER_WIDTH)
        .bg(t.chrome_bg)
        .shadow(vec![side_shadow(-12., t)])
        .occlude()
        .child(view)
}

fn side_shadow(x: f32, t: &Tokens) -> BoxShadow {
    let mut shadow = t.drop_shadow(0., 40., 0xa0);
    shadow.offset = point(px(x), px(0.));
    shadow
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn each_width_adapts_as_the_sheet_draws_it() {
        let wide = Fit::for_width(px(1440.));
        assert_eq!(wide, Fit::default(), "1440 and wider: everything side by side");
        let about_1280 = Fit::for_width(px(1280.));
        assert_eq!(about_1280, Fit::default(), "about 1280: the panes get narrower, nothing moves");
        let about_1100 = Fit::for_width(px(1180.));
        assert!(about_1100.sidebar_rail && !about_1100.agents_rail, "about 1100: only Files becomes a rail");
        assert!(
            about_1100.board_tabs && about_1100.short_field && !about_1100.compact_bar,
            "about 1100: the field is its icon and keys, the branch stays"
        );
        let frame = Fit::for_width(px(1024.));
        assert!(frame.sidebar_rail && frame.agents_rail && frame.compact_bar, "the 1024 × 700 frame: both rails, the short field");
        assert!(!frame.icon_tabs, "1024 still names the view tabs");
        let about_960 = Fit::for_width(px(960.));
        assert!(about_960.agents_rail && about_960.compact_bar);
        let about_800 = Fit::for_width(px(800.));
        assert!(about_800.icon_tabs, "about 800: the tabs keep icons and counts");
    }
}
