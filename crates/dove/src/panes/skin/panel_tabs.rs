//! The bottom panel's tabs (frames "Dove IDE · Code view", "Terminal ·
//! interactions" and "Code tab · empty, loading and error states"): 36px on
//! the chrome's fill; Terminal, Problems with its count and Output, then
//! after a divider the agents' terminals with their role's mark and how
//! their run is going ("waiting for you", a check, "failed"); + (new
//! terminals, shells and tasks) and maximize at the right. The shown tab is
//! underlined (in the agent's colour for an agent's terminal, red when its
//! run failed); a double-click on the tabs maximizes the panel and the same
//! again restores it. With no terminal open, a Terminal tab still offers to
//! start one.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Placement,
    dock::{BasePanelView, ClosePanel, DockArea, DockPlacement, PanelHandle, PanelId, TabGroupContext},
    kbd::Kbd,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::menus::{self, MenuSlot, with_keys};
use crate::{
    actions::{
        BuildProject, CheckProject, MaximizeBottomPanel, NewTerminal, RunProject, SplitDown, SplitRight, TestProject, ToggleTerminalDock,
    },
    kit::{self, Btn, Control as _, MenuItem, Role},
    palette::keys_for,
    panes::{
        problems::{self, ProblemsPanel},
        terminal::{self, RunStatus, ShellState, TerminalPanel},
    },
    theme::tokens,
    workspace::Workspace,
};

/// What one tab shows.
enum Look {
    /// A shell of yours: "Terminal", or its shell's name while it starts or
    /// after it exited.
    Shell {
        label: SharedString,
        state: ShellState,
    },
    /// An agent's run.
    Agent {
        name: SharedString,
        role: Role,
        status: RunStatus,
    },
    Problems(usize),
    /// A tab with a count after its name (the Binary view's "Breakpoints 1").
    Counted(SharedString, usize),
    Other(SharedString),
}

fn look(panel: &std::sync::Arc<dyn BasePanelView>, shells: usize, cx: &App) -> Look {
    let view = panel.view();
    if let Ok(terminal) = view.clone().downcast::<TerminalPanel>() {
        let terminal = terminal.read(cx);
        return match terminal.agent_run(cx) {
            Some(run) => Look::Agent { name: terminal.service_label(), role: run.role, status: run.status },
            None => {
                let state = terminal.shell_state(cx);
                let label = match state {
                    ShellState::Running if shells == 1 => "Terminal".into(),
                    _ => terminal.shell_name(cx).unwrap_or_else(|| "Terminal".into()),
                };
                Look::Shell { label, state }
            }
        };
    }
    if view.clone().downcast::<ProblemsPanel>().is_ok() {
        let (errors, warnings) = problems::counts(cx);
        return Look::Problems(errors + warnings);
    }
    if let Ok(tool) = view.clone().downcast::<crate::pages::binary::bottom::ToolPanel>()
        && let Some(count) = tool.read(cx).count()
    {
        return Look::Counted(tool.read(cx).tool().label().into(), count);
    }
    Look::Other(
        PanelHandle::of(panel).and_then(|handle| handle.tab_name(cx)).unwrap_or_else(|| SharedString::new_static(panel.panel_name(cx))),
    )
}

/// The "no terminals" cover: whether this group shows it, and when it does.
#[derive(Default)]
struct Cover {
    /// The Terminal tab is picked while no terminal is open.
    shown: bool,
    /// How many terminals the group had last frame.
    terminals: usize,
}

fn cover_state(group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Entity<Cover> {
    window.use_keyed_state(ElementId::NamedInteger("dove-panel-cover".into(), group.node().as_u64()), cx, |_, _| Cover::default())
}

fn terminals(group: &TabGroupContext, _: &App) -> usize {
    group.panels().iter().filter(|panel| panel.view().downcast::<TerminalPanel>().is_ok()).count()
}

/// Whether the group shows the "no terminals" cover instead of its panel:
/// its Terminal tab is picked with none open, as it is when the last
/// terminal closes.
pub(super) fn covered(group: &TabGroupContext, window: &mut Window, cx: &mut App) -> bool {
    let count = terminals(group, cx);
    let cover = cover_state(group, window, cx);
    cover.update(cx, |cover, _| {
        if count > 0 {
            cover.shown = false;
        } else if cover.terminals > 0 {
            cover.shown = true;
        }
        cover.terminals = count;
        cover.shown
    })
}

/// The strip of one bottom-panel group.
pub(super) fn render(
    group: &TabGroupContext,
    area: &WeakEntity<DockArea>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let node = group.node();
    terminal::warm_up_shells();
    let cover = cover_state(group, window, cx);
    let menu = menus::slot(ElementId::NamedInteger("dove-panel-menu".into(), node.as_u64()), window, cx);
    // The Binary view's bottom panel (frame A3): its fixed tabs have no ✕,
    // the shown one is filled, and it has no + (its terminal is one of
    // its fixed tabs).
    let binary = super::is_binary(area, cx);
    let covered = cover.read(cx).shown && terminals(group, cx) == 0;
    let shown = (!covered).then(|| group.active_panel().map(|panel| panel.panel_id(cx))).flatten();
    let (maximized, in_bottom) = area
        .upgrade()
        .map(|area| {
            let area = area.read(cx);
            let in_bottom = area.layout(DockPlacement::Bottom).is_some_and(|tree| tree.find_node(node).is_some());
            (area.arrangement().bottom_maximized, in_bottom)
        })
        .unwrap_or_default();
    let shells = group
        .panels()
        .iter()
        .filter(|panel| panel.view().downcast::<TerminalPanel>().is_ok_and(|terminal| terminal.read(cx).agent_run(cx).is_none()))
        .count();

    let mut plain = Vec::new();
    let mut agents = Vec::new();
    for (ix, panel) in group.panels().iter().enumerate() {
        if !panel.visible(cx) {
            continue;
        }
        let look = look(panel, shells, cx);
        let id = panel.panel_id(cx);
        let selected = shown == Some(id);
        let hovered = window.use_keyed_state(ElementId::NamedInteger("dove-panel-tab-hover".into(), id.as_u64()), cx, |_, _| false);
        let ends = TabEnds { id, hovered, workspace: workspace.clone(), menu: menu.clone() };
        // The Binary view's tabs draw no ✕ (frame A3); its Show commands bring
        // back one closed from its menu.
        let closable = panel.closable(cx) && !binary;
        let tab = render_tab(group, ix, &look, selected, (binary, closable), &cover, &ends, cx);
        match look {
            Look::Agent { .. } => agents.push(tab),
            _ => plain.push(tab),
        }
    }
    // With no terminal open, the bottom panel's Terminal tab still starts
    // one (a side dock's group is no terminal panel).
    if in_bottom && shells == 0 && agents.is_empty() {
        plain.push(placeholder_tab(&cover, covered, cx));
    }

    div()
        .id(("dove-panel-bar", node.as_u64() as usize))
        .flex()
        .flex_none()
        .items_center()
        .h(t.panel_bar())
        .w_full()
        .pl(px(4.))
        .pr(px(8.))
        .bg(t.chrome_bg)
        .on_click({
            let workspace = workspace.clone();
            move |event, window, cx| {
                if event.click_count() == 2 {
                    let _ = workspace.update(cx, |workspace, cx| workspace.toggle_bottom_maximized(window, cx));
                }
            }
        })
        .child(
            div()
                .id(("dove-panel-tabs", node.as_u64() as usize))
                .flex()
                .items_center()
                .h_full()
                .min_w_0()
                .overflow_x_scroll()
                .children(plain)
                .when(!agents.is_empty(), |this| this.child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.veil(0x1a))).children(agents)),
        )
        .child(div().flex_1())
        .when(!binary, |this| this.child(new_button(node.as_u64() as usize, workspace, &menu, cx)))
        .when(in_bottom, |this| this.child(maximize_button(node.as_u64() as usize, maximized, workspace, cx)))
        .children(menus::overlay(&menu, cx))
        .into_any_element()
}

/// What a tab needs for its ✕ and its right-click menu.
struct TabEnds {
    id: PanelId,
    /// Whether the pointer is over the tab: its ✕ shows then (and on the
    /// shown tab), so the others hug their label as in the design.
    hovered: Entity<bool>,
    workspace: WeakEntity<Workspace>,
    menu: Entity<MenuSlot>,
}

#[allow(clippy::too_many_arguments)] // why: a tab needs its group, its look, whether it is shown, the view it is in and its ends.
fn render_tab(
    group: &TabGroupContext,
    ix: usize,
    look: &Look,
    selected: bool,
    (binary, closable): (bool, bool),
    cover: &Entity<Cover>,
    ends: &TabEnds,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let label = match look {
        Look::Shell { label, .. } | Look::Other(label) | Look::Counted(label, _) => label.clone(),
        Look::Agent { name, .. } => name.clone(),
        Look::Problems(_) => "Problems".into(),
    };
    let show_close = (selected || *ends.hovered.read(cx)) && closable;
    let (underline, filled) = match look {
        Look::Agent { status: RunStatus::Failed, .. } => (t.red, true),
        Look::Agent { role, .. } => (role.color(&t), true),
        _ => (t.text, false),
    };
    div()
        .id(("dove-panel-tab", ix))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .h_full()
        .px(px(11.))
        .when(selected && (filled || binary), |tab| tab.bg(t.veil(0x0a)))
        .text_size(px(12.5))
        .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .text_color(if selected { t.text } else { t.text_secondary })
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|tab| tab.text_color(t.text))
        .map(|tab| {
            let label = match look {
                Look::Shell { label, state: ShellState::Starting } => format!("{label}, starting"),
                Look::Shell { label, state: ShellState::Exited(code) } if *code != 0 => format!("{label}, exited with {code}"),
                Look::Shell { label, .. } | Look::Other(label) => label.to_string(),
                Look::Agent { name, status, .. } => match status {
                    RunStatus::Waiting => format!("{name}, waiting for you"),
                    RunStatus::Failed => format!("{name}, failed"),
                    RunStatus::Finished => format!("{name}, finished"),
                    RunStatus::Running => format!("{name}, working"),
                },
                Look::Problems(count) => format!("Problems, {count}"),
                Look::Counted(label, count) => format!("{label}, {count}"),
            };
            // The shown tab is the bar's Tab stop.
            if selected { tab.control(accesskit::Role::Tab, label, &t) } else { tab.role(accesskit::Role::Tab).aria_label(label) }
        })
        .aria_selected(selected)
        .map(|tab| match look {
            Look::Shell { label, state } => tab.when_some(state_icon(*state, &t), |tab, icon| tab.child(icon)).child(label.clone()),
            Look::Agent { name, role, status } => {
                tab.child(kit::role_icon(*role, if *role == Role::Reviewer { 15. } else { 13. }, &t)).child(name.clone()).map(|tab| {
                    match status {
                        RunStatus::Waiting => tab
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.yellow).child("waiting for you")),
                        RunStatus::Failed => {
                            tab.child(div().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.red).child("failed"))
                        }
                        RunStatus::Finished => tab.child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green)),
                        RunStatus::Running => tab,
                    }
                })
            }
            Look::Problems(count) => tab
                .child("Problems")
                .child(div().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.text_muted).child(count.to_string())),
            Look::Counted(label, count) => tab
                .child(label.clone())
                .child(div().text_size(px(11.5)).font_weight(FontWeight::NORMAL).text_color(t.text_muted).child(count.to_string())),
            Look::Other(name) => tab.child(name.clone()),
        })
        .when(selected, |tab| tab.child(div().absolute().left_0().right_0().bottom_0().h(px(2.)).bg(underline)))
        .on_click({
            let group = group.clone();
            let cover = cover.clone();
            move |event, window, cx| {
                if event.click_count() == 1 {
                    cover.update(cx, |cover, cx| {
                        cover.shown = false;
                        cx.notify();
                    });
                    group.select_tab(ix, window, cx);
                }
            }
        })
        .on_hover({
            let hovered = ends.hovered.clone();
            move |inside, _, cx| {
                hovered.update(cx, |hovered, cx| {
                    if hovered != inside {
                        *hovered = *inside;
                        cx.notify();
                    }
                })
            }
        })
        .when(show_close, |tab| tab.child(close_button(ix, &label, ends, cx)))
        .on_mouse_down(MouseButton::Right, {
            let (id, workspace, slot) = (ends.id, ends.workspace.clone(), ends.menu.clone());
            move |event, window, cx| {
                cx.stop_propagation();
                let items = tab_menu(id, &workspace, cx);
                menus::open(&slot, id.as_u64(), items, event.position + TAB_MENU_OFFSET, Anchor::TopLeft, TAB_MENU_WIDTH, window, cx);
            }
        })
        .into_any_element()
}

/// A tab's right-click menu's width, and where it opens from the pointer.
const TAB_MENU_WIDTH: f32 = 220.;
const TAB_MENU_OFFSET: Point<Pixels> = Point { x: px(4.), y: px(14.) };

/// A tab's ✕, as the editor tabs' (16px, a 14px X, lit under the pointer).
fn close_button(ix: usize, label: &SharedString, ends: &TabEnds, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let (id, workspace) = (ends.id, ends.workspace.clone());
    div()
        .id(("dove-panel-tab-close", ix))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded(px(4.))
        .role(accesskit::Role::Button)
        .aria_label(format!("Close {label}"))
        .text_color(t.text_muted)
        .hover(|style| style.bg(t.veil(0x14)).text_color(t.text))
        .child(Icon::new(IconName::X).size(px(14.)))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            super::close_panel(&workspace, id, window, cx);
        })
}

/// A bottom-panel tab's right-click menu: close it, or split its block
/// with a new terminal.
fn tab_menu(id: PanelId, workspace: &WeakEntity<Workspace>, cx: &App) -> Vec<MenuItem> {
    let close = workspace.clone();
    let split = |side: Placement| {
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |workspace, cx| workspace.split_beside(Some(id), side, window, cx));
        }
    };
    vec![
        with_keys(MenuItem::new("Close"), keys_for(&ClosePanel, cx)).on_select(move |window, cx| {
            super::close_panel(&close, id, window, cx);
        }),
        MenuItem::separator(),
        with_keys(MenuItem::new("Split right"), keys_for(&SplitRight, cx)).on_select(split(Placement::Right)),
        with_keys(MenuItem::new("Split down"), keys_for(&SplitDown, cx)).on_select(split(Placement::Bottom)),
    ]
}

/// The spinner of a shell that is starting, the warning of one that
/// exited badly.
fn state_icon(state: ShellState, t: &crate::theme::Tokens) -> Option<AnyElement> {
    match state {
        ShellState::Starting => Some(kit::spinner(13., t.text_secondary).into_any_element()),
        ShellState::Exited(code) if code != 0 => {
            Some(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element())
        }
        _ => None,
    }
}

/// The Terminal tab shown while no terminal is open.
fn placeholder_tab(cover: &Entity<Cover>, selected: bool, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let cover = cover.clone();
    div()
        .id("dove-panel-tab-terminal")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h_full()
        .px(px(11.))
        .text_size(px(12.5))
        .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .text_color(if selected { t.text } else { t.text_secondary })
        .cursor_pointer()
        .control(accesskit::Role::Tab, "Terminal", &t)
        .aria_selected(selected)
        .child("Terminal")
        .when(selected, |tab| tab.child(div().absolute().left_0().right_0().bottom_0().h(px(2.)).bg(t.text)))
        .on_click(move |_, _, cx| {
            cover.update(cx, |cover, cx| {
                cover.shown = true;
                cx.notify();
            })
        })
        .into_any_element()
}

/// The + button's tag in the bar's [`menus::MenuSlot`].
const MENU_NEW: u64 = 0;

/// +: a terminal, one in each shell this PC has, the project's tasks. Its
/// menu opens upward, its right edge on the button's.
fn new_button(key: usize, workspace: &WeakEntity<Workspace>, menu: &Entity<MenuSlot>, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let workspace = workspace.clone();
    let pressed = menus::is_open(menu, MENU_NEW, cx);
    let slot = menu.clone();
    div()
        .id(("dove-panel-new", key))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(px(6.))
        .cursor_pointer()
        .control(accesskit::Role::Button, "New terminal or task", &t)
        .aria_expanded(pressed)
        .map(|button| if pressed { button.bg(t.veil(0x14)) } else { button.hover(|style| style.bg(t.veil(0x0f))) })
        .child(menus::probe(menu, MENU_NEW, cx))
        .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_secondary))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let mut items = vec![
                with_keys(MenuItem::new("New terminal").icon(IconName::Terminal), keys_for(&ToggleTerminalDock, cx))
                    .on_select(|window, cx| window.dispatch_action(Box::new(NewTerminal), cx)),
            ];
            let shells = terminal::shells();
            if !shells.is_empty() {
                items.push(MenuItem::separator());
                items.push(MenuItem::section("Shells"));
                for (ix, shell) in shells.iter().enumerate() {
                    let workspace = workspace.clone();
                    let row = MenuItem::new(shell.name.clone());
                    let row = if ix == 0 { row.detail("default") } else { row };
                    items.push(row.on_select(move |window, cx| {
                        let shell = terminal::shells()[ix].clone();
                        let _ = workspace.update(cx, |workspace, cx| workspace.new_terminal_with(shell, window, cx));
                    }));
                }
            }
            let task = |label: &'static str, action: fn() -> Box<dyn Action>, cx: &App| {
                with_keys(MenuItem::new(label), keys_for(action().as_ref(), cx))
                    .on_select(move |window, cx| window.dispatch_action(action(), cx))
            };
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Run a task").icon(IconName::Play).submenu(vec![
                task("Build", || Box::new(BuildProject), cx),
                task("Check", || Box::new(CheckProject), cx),
                task("Test", || Box::new(TestProject), cx),
                task("Run", || Box::new(RunProject), cx),
            ]));
            let settings = workspace.clone();
            items.push(MenuItem::new("Terminal settings…").icon(IconName::Settings).on_select(move |window, cx| {
                let _ = settings
                    .update(cx, |workspace, cx| workspace.open_settings_page(crate::settings::registry::Page::Terminal, window, cx));
            }));
            let button = menus::trigger(&slot, MENU_NEW, cx);
            menus::open(&slot, MENU_NEW, items, button.top_right(), Anchor::BottomRight, 250., window, cx);
        })
}

/// Maximize: the bottom panel takes the editor's height; the same again
/// restores it.
fn maximize_button(key: usize, maximized: bool, workspace: &WeakEntity<Workspace>, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let workspace = workspace.clone();
    div()
        .id(("dove-panel-max", key))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(28.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(5.))
                .when(maximized, |this| this.bg(t.veil(0x1f)))
                .hover(|this| this.bg(t.veil(0x14)))
                .child(
                    Icon::new(if maximized { IconName::Minimize2 } else { IconName::Maximize2 }).size(px(17.)).text_color(if maximized {
                        t.text
                    } else {
                        t.text_secondary
                    }),
                ),
        )
        .cursor_pointer()
        .control(accesskit::Role::Button, if maximized { "Restore size" } else { "Maximize" }, &t)
        // Under the button, its right edge on the button's (it sits at the
        // panel's right edge), with Ctrl Shift J.
        .managed_tooltip_aligned(gpui_kit::component::Placement::Bottom, gpui_kit::base::Align::End, move |window, cx| {
            Tooltip::new(if maximized { "Restore size" } else { "Maximize" })
                .key_binding(Kbd::global_binding_for_action(&MaximizeBottomPanel, window))
                .build(window, cx)
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = workspace.update(cx, |workspace, cx| workspace.toggle_bottom_maximized(window, cx));
        })
}

/// "No terminals open": one button to start, and the commands you ran most.
pub(super) fn render_cover(group: &TabGroupContext, workspace: &WeakEntity<Workspace>, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let commands = terminal::frequent_commands(2);
    let key = group.node().as_u64() as usize;
    let workspace_new = workspace.clone();
    div()
        .id(("dove-panel-cover", key))
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .bg(t.panel_bg)
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("No terminals open"))
        .child(
            Btn::new("dove-cover-new", "New terminal")
                .primary()
                .large()
                .icon(IconName::Plus)
                .kbd(crate::palette::keys_for(&crate::actions::ToggleTerminalDock, cx).unwrap_or_default())
                .on_click(move |_, window, cx| {
                    let _ = workspace_new.update(cx, |workspace, cx| workspace.new_terminal_here(window, cx));
                }),
        )
        .when(!commands.is_empty(), |this| {
            this.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Run again:"))
                    .children(commands.into_iter().enumerate().map(|(ix, command)| {
                        let workspace = workspace.clone();
                        let run = command.clone();
                        div()
                            .id(("dove-cover-again", ix))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .bg(t.veil(0x0f))
                            .hover(|chip| chip.bg(t.veil(0x1a)))
                            .cursor_pointer()
                            .control(accesskit::Role::Button, format!("Run again: {command}"), &t)
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(command)
                            .on_click(move |_, window, cx| {
                                let command = run.clone();
                                let _ = workspace.update(cx, |workspace, cx| workspace.run_in_new_terminal(command, window, cx));
                            })
                    })),
            )
        })
        .into_any_element()
}
