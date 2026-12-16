//! An editor group's tab bar (frames "Dove IDE · Code view" and "Editor
//! tabs · interactions"): 38px on the chrome's fill, the shown tab filled
//! like the editor under it; a file's icon, its name, the mark of the agent
//! that changed it, and ✕ on the shown or hovered tab; Split and ⋯ at the
//! right. A right-click opens the tab's menu, the agent's mark a card with
//! Keep all and Review, ✕ on a file with an agent's unkept changes asks
//! first, and a dragged tab shows where it lands with a blue line.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Placement,
    dock::{BasePanelView, ClosePanel, DockArea, DockPlacement, DragPanel, NodeId, PanelHandle, PanelId, TabGroupContext},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    drop,
    menus::{self, MenuSlot, with_keys},
};
use crate::{
    actions::{
        FocusBlock1, FocusBlock2, FocusBlock3, FocusBlock4, FocusBlock5, FocusBlock6, FocusBlock7, FocusBlock8, FocusBlock9, SplitDown,
        SplitRight,
    },
    agents::AgentSession,
    kit::{self, Btn, Control as _, MenuItem, Role},
    palette::keys_for,
    panes::{file::FilePanel, file_icon},
    tasks::{self, FileAgent},
    theme::tokens,
    workspace::Workspace,
};

/// A tab's side padding and the space between its parts.
const TAB_PAD: Pixels = px(12.);
const TAB_GAP: Pixels = px(7.);
/// The narrowest a tab shrinks to before the strip scrolls.
const TAB_MIN_WIDTH: Pixels = px(72.);

/// The tabs pinned with "Pin tab": they keep a pin instead of ✕ and stay
/// when the others close.
#[derive(Default)]
struct Pins(HashSet<PanelId>);

impl Global for Pins {}

pub(super) fn is_pinned(panel: PanelId, cx: &App) -> bool {
    cx.try_global::<Pins>().is_some_and(|pins| pins.0.contains(&panel))
}

fn toggle_pin(panel: PanelId, cx: &mut App) {
    let pins = cx.default_global::<Pins>();
    if !pins.0.remove(&panel) {
        pins.0.insert(panel);
    }
    cx.refresh_windows();
}

/// What the bar knows about one tab.
struct TabInfo {
    ix: usize,
    id: PanelId,
    panel: Arc<dyn BasePanelView>,
    /// The file it shows, for a file tab.
    file: Option<PathBuf>,
    dirty: bool,
    /// The agents with unkept changes in the file.
    agents: Vec<FileAgent>,
}

impl TabInfo {
    fn of(group: &TabGroupContext, ix: usize, cx: &mut App) -> Self {
        let panel = group.panels()[ix].clone();
        let file = panel.view().downcast::<FilePanel>().ok();
        let (path, dirty) = match &file {
            Some(file) => {
                let file = file.read(cx);
                (Some(file.path().to_path_buf()), file.is_dirty())
            }
            None => (None, false),
        };
        let agents = path.as_deref().map(|path| tasks::agents_in_file(path, cx)).unwrap_or_default();
        Self { ix, id: panel.panel_id(cx), panel, file: path, dirty, agents }
    }

    /// The agent whose mark the tab shows: the first with unkept changes.
    fn agent(&self) -> Option<&FileAgent> {
        self.agents.iter().find(|agent| agent.counts.is_some_and(|counts| counts.added + counts.removed > 0) || agent.editing)
    }

    fn name(&self, cx: &App) -> SharedString {
        match &self.file {
            Some(path) => path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into(),
            None => PanelHandle::of(&self.panel)
                .and_then(|handle| handle.tab_name(cx))
                .unwrap_or_else(|| SharedString::new_static(self.panel.panel_name(cx))),
        }
    }
}

/// "+18 −2".
pub(super) fn counts_label(agent: &FileAgent) -> Option<SharedString> {
    let counts = agent.counts?;
    Some(format!("+{} \u{2212}{}", counts.added, counts.removed).into())
}

fn lines(agent: &FileAgent) -> usize {
    agent.counts.map_or(0, |counts| counts.added + counts.removed)
}

/// What `agent` left to keep in the tab's file, as the card and the close
/// question say it: "2 changes", the file pane's count of its changes;
/// "3 changed lines" until the pane has placed them.
fn pending(tab: &TabInfo, agent: &FileAgent, cx: &App) -> String {
    let changes = tab.panel.view().downcast::<FilePanel>().ok().map_or(0, |file| file.read(cx).agent_changes_of(&agent.agent));
    match changes {
        0 => format!("{} changed lines", lines(agent)),
        1 => "1 change".to_string(),
        changes => format!("{changes} changes"),
    }
}

/// Per-group state the bar keeps between frames.
#[derive(Default)]
pub(super) struct BarState {
    hovered: Option<usize>,
    /// The tab whose agent card is open.
    card: Option<PanelId>,
    /// The tab whose ✕ asked about its agent's changes.
    confirm: Option<PanelId>,
    /// Where a tab dragged over the bar would land.
    insert: Option<usize>,
    /// Where each tab was drawn last frame, for the cards that hang under
    /// one.
    bounds: Rc<RefCell<HashMap<PanelId, Bounds<Pixels>>>>,
    /// Where the bar itself was drawn, for the menus that hang under it.
    frame: Rc<Cell<Bounds<Pixels>>>,
    /// Where Split ▾ and ⋯ were drawn: the tabs get the rest of the bar.
    tools: Rc<Cell<Bounds<Pixels>>>,
    /// Where the +N button of the tabs that don't fit was drawn.
    overflow: Rc<Cell<Bounds<Pixels>>>,
}

/// A tab not drawn last frame is taken to be this wide.
const TAB_GUESS: Pixels = px(110.);
/// The room the +N button takes.
const OVERFLOW_WIDTH: Pixels = px(56.);

/// Which tabs (their widths, in order) the bar shows in `room`: every one
/// when they fit, else as many as fit from the left with room for the +N
/// button, the shown tab (`shown`) always among them in place of the last
/// that would have fitted.
fn fitting(widths: &[Pixels], shown: Option<usize>, room: Pixels) -> Vec<bool> {
    let total: Pixels = widths.iter().copied().sum();
    if total <= room {
        return vec![true; widths.len()];
    }
    let room = room - OVERFLOW_WIDTH;
    let mut fits = vec![false; widths.len()];
    let mut used = px(0.);
    for (ix, width) in widths.iter().enumerate() {
        if used + *width > room {
            break;
        }
        used += *width;
        fits[ix] = true;
    }
    if let Some(shown) = shown.filter(|shown| !fits[*shown]) {
        while let Some(last) = fits.iter().rposition(|fit| *fit) {
            if used + widths[shown] <= room {
                break;
            }
            fits[last] = false;
            used -= widths[last];
        }
        fits[shown] = true;
    }
    fits
}

fn state(group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Entity<BarState> {
    window.use_keyed_state(ElementId::NamedInteger("dove-editor-bar".into(), group.node().as_u64()), cx, |_, _| BarState::default())
}

/// Where Ctrl W on tab `panel` must ask first, as its ✕ does: the bar to
/// open "… has Worker's changes" in, when an agent's changes to its file
/// are not kept (frame 18697 "Closing a tab with unkept changes").
pub(super) fn close_asks(group: &TabGroupContext, panel: PanelId, window: &mut Window, cx: &mut App) -> Option<Entity<BarState>> {
    let ix = group.panels().iter().position(|shown| shown.panel_id(cx) == panel)?;
    TabInfo::of(group, ix, cx).agent().filter(|agent| lines(agent) > 0)?;
    Some(state(group, window, cx))
}

/// Open the close question for tab `panel` in `bar` (see [`close_asks`]).
pub(super) fn ask_close(bar: &Entity<BarState>, panel: PanelId, cx: &mut App) {
    bar.update(cx, |state, cx| {
        state.confirm = Some(panel);
        state.card = None;
        cx.notify();
    });
}

/// The bar of one editor group.
pub(super) fn render(
    group: &TabGroupContext,
    area: &WeakEntity<DockArea>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let node = group.node();
    let state = state(group, window, cx);
    let menu = menus::slot(ElementId::NamedInteger("dove-editor-menu".into(), node.as_u64()), window, cx);
    let frame = state.read(cx).frame.clone();
    if !cx.has_active_drag() && state.read(cx).insert.is_some() {
        state.update(cx, |state, _| state.insert = None);
    }
    let shown = group.active_panel().map(|panel| panel.panel_id(cx));
    let mut tabs: Vec<TabInfo> = Vec::with_capacity(group.panels().len());
    for ix in 0..group.panels().len() {
        if group.panels()[ix].visible(cx) {
            tabs.push(TabInfo::of(group, ix, cx));
        }
    }
    let count = tabs.len();
    // The group being typed in has a blue line on top, when there are
    // splits to tell apart.
    let focused = group.active_panel().is_some_and(|panel| panel.focus_handle(cx).contains_focused(window, cx));
    let split = area
        .upgrade()
        .and_then(|area| area.read(cx).layout(DockPlacement::Center).map(|tree| tree.root().clone()))
        .is_some_and(|root| count_groups(&root) > 1);

    // Tabs that don't fit the bar go into the +N list ("Too many file
    // tabs"), measured as they were drawn last frame.
    let (bar_width, tools_width) = {
        let bar = state.read(cx);
        (bar.frame.get().size.width, bar.tools.get().size.width)
    };
    let fits = if bar_width > px(0.) {
        let drawn = state.read(cx).bounds.borrow().clone();
        let widths: Vec<Pixels> = tabs.iter().map(|tab| drawn.get(&tab.id).map_or(TAB_GUESS, |bounds| bounds.size.width)).collect();
        let shown_at = tabs.iter().position(|tab| Some(tab.id) == shown);
        // The bar's right padding and the drop room past the last tab.
        fitting(&widths, shown_at, bar_width - tools_width - px(8.) - px(16.))
    } else {
        vec![true; count]
    };
    let mut strip = Vec::with_capacity(count);
    for (position, tab) in tabs.iter().enumerate() {
        if fits[position] {
            let selected = Some(tab.id) == shown;
            strip.push(render_tab(group, tab, position, count, selected, &state, &menu, workspace, window, cx));
        }
    }
    // Newest first: tabs open at the end.
    let hidden: Vec<&TabInfo> = tabs.iter().zip(&fits).filter(|(_, fit)| !**fit).map(|(tab, _)| tab).rev().collect();
    // A binary document's own controls (Compare's), left of ⋯.
    let doc_tools = tabs
        .iter()
        .find(|tab| Some(tab.id) == shown)
        .and_then(|tab| crate::pages::binary::document::bar_tools(&tab.panel.view(), window, cx));

    let mut bar = div()
        .id(("dove-editor-bar", node.as_u64() as usize))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(t.editor_bar())
        .w_full()
        .pr(px(8.))
        .bg(t.chrome_bg)
        .child({
            let frame = frame.clone();
            canvas(move |bounds, _, _| frame.set(bounds), |_, _, _, _| {}).absolute().size_full()
        })
        .child(div().id(("dove-editor-tabs", node.as_u64() as usize)).flex().h_full().min_w_0().overflow_x_scroll().children(strip))
        .when(!hidden.is_empty(), |bar| bar.child(overflow_button(group, &hidden, &state, workspace, &menu, cx)))
        .child(drop_end(group, count, &state, cx))
        .child({
            let tools = state.read(cx).tools.clone();
            div()
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .when(split_shown(tabs.iter().find(|tab| Some(tab.id) == shown), area, cx), |tools| {
                    tools.child(split_button(
                        group,
                        tabs.iter().find(|tab| Some(tab.id) == shown),
                        area,
                        workspace,
                        &menu,
                        frame.clone(),
                        cx,
                    ))
                })
                // 8px before ⋯ (frame C1).
                .children(doc_tools.map(|tools| div().flex().flex_none().items_center().mr(px(8.)).child(tools)))
                .child(more_button(group, &tabs, workspace, &menu, frame, cx))
                .child(canvas(move |bounds, _, _| tools.set(bounds), |_, _, _, _| {}).absolute().size_full())
        })
        .on_drag_move::<DragPanel>({
            let state = state.clone();
            move |event, _, cx| {
                drop::over_bar(node, event.bounds.contains(&event.event.position), cx);
                if !event.bounds.contains(&event.event.position) && state.read(cx).insert.is_some() {
                    state.update(cx, |state, cx| {
                        state.insert = None;
                        cx.notify();
                    });
                }
            }
        });
    if focused && split {
        bar = bar.child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(t.blue));
    }
    // The agent card and the close question hang under their tab.
    let open = state.read(cx);
    let (card, confirm) = (open.card, open.confirm);
    if let Some(tab) = card.and_then(|id| tabs.iter().find(|tab| tab.id == id)) {
        bar = bar.child(agent_card(tab, &state, workspace, cx));
    }
    if let Some(tab) = confirm.and_then(|id| tabs.iter().find(|tab| tab.id == id)) {
        bar = bar.child(close_confirm(tab, &state, workspace, cx));
    }
    bar.children(menus::overlay(&menu, cx)).into_any_element()
}

fn count_groups(node: &gpui_kit::component::dock::PaneNode) -> usize {
    use gpui_kit::component::dock::PaneRef;
    match node.kind() {
        PaneRef::Split { children, .. } => children.iter().map(count_groups).sum(),
        PaneRef::Tabs { .. } => 1,
    }
}

/// What a tab shows after its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabEnd {
    Close,
    Pin,
    Unsaved,
}

/// As common editors do: an unsaved tab keeps its dot, shown or not, until
/// the pointer is on it; then it offers ✕ (a pinned one its pin). A shown,
/// saved tab offers ✕; any other saved tab shows nothing.
fn tab_end(selected: bool, hovered: bool, pinned: bool, dirty: bool) -> Option<TabEnd> {
    if dirty && !hovered {
        Some(TabEnd::Unsaved)
    } else if pinned {
        Some(TabEnd::Pin)
    } else if selected || hovered {
        Some(TabEnd::Close)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)] // why: one tab needs its group, its place among the shown tabs, the bar's state and its menu.
fn render_tab(
    group: &TabGroupContext,
    tab: &TabInfo,
    position: usize,
    count: usize,
    selected: bool,
    state: &Entity<BarState>,
    menu: &Entity<MenuSlot>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let ix = tab.ix;
    let id = tab.id;
    let (hovered, insert, drawn) = {
        let bar = state.read(cx);
        (bar.hovered == Some(ix), bar.insert, bar.bounds.clone())
    };
    let pinned = is_pinned(id, cx);
    let name = tab.name(cx);
    let drag = group.is_draggable().then(|| group.drag_panel(ix, cx)).flatten();
    let agent = tab.agent();
    let end = tab_end(selected, hovered, pinned, tab.dirty);

    let icon: AnyElement = match &tab.file {
        Some(path) => div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(16.))
            // A file still being read turns a loader instead.
            .child(
                tab.panel
                    .view()
                    .downcast::<FilePanel>()
                    .ok()
                    .and_then(|file| file.read(cx).loading_icon(&t))
                    .unwrap_or_else(|| file_icon(path, t.text_muted, &t).size(px(14.)).into_any_element()),
            )
            .into_any_element(),
        None => Empty.into_any_element(),
    };
    let title: AnyElement = match (&tab.file, PanelHandle::of(&tab.panel)) {
        (None, Some(handle)) => div().min_w_0().overflow_hidden().child(handle.title(window, cx)).into_any_element(),
        _ => div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name.clone()).into_any_element(),
    };

    // Settings › Appearance › Show which agent touched a file.
    let mark = agent.filter(|_| t.agent_labels).map(|agent| {
        let size = if agent.role == Role::Reviewer { 15. } else { 13. };
        let state = state.clone();
        div().id(("dove-tab-agent", ix)).flex_none().child(kit::role_icon(agent.role, size, &t)).on_hover(move |inside, _, cx| {
            state.update(cx, |state, cx| {
                if *inside {
                    state.card = Some(id);
                }
                cx.notify();
            })
        })
    });

    let close =
        div().id(("dove-tab-close", ix)).flex().flex_none().items_center().justify_center().size(px(16.)).rounded(px(4.)).map(|close| {
            match end {
                Some(TabEnd::Pin) => close.child(Icon::new(IconName::Pin).size(px(12.)).text_color(t.text_muted)),
                Some(TabEnd::Close) => {
                    let workspace = workspace.clone();
                    let state = state.clone();
                    let asks = agent.is_some_and(|agent| lines(agent) > 0);
                    close
                        .role(accesskit::Role::Button)
                        .aria_label(format!("Close {name}"))
                        .text_color(t.text_muted)
                        .hover(|style| style.bg(t.veil(0x14)).text_color(t.text))
                        .child(Icon::new(IconName::X).size(px(14.)))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            if asks {
                                state.update(cx, |state, cx| {
                                    state.confirm = Some(id);
                                    state.card = None;
                                    cx.notify();
                                });
                            } else {
                                super::close_panel(&workspace, id, window, cx);
                            }
                        })
                }
                Some(TabEnd::Unsaved) | None => close.child(div().size(px(7.)).rounded_full().bg(t.text_secondary)),
            }
        });
    // A tab neither shown, hovered, pinned nor unsaved keeps no room for its
    // ✕: it hugs its icon, name and mark (frame "Dove IDE · Code view").
    let close = end.is_some().then_some(close);

    let line_left = insert == Some(position);
    let line_right = position + 1 == count && insert == Some(count);
    let menu_tab = MenuTab::of(tab, group, cx);
    let workspace_menu = workspace.clone();
    let slot = menu.clone();

    div()
        .id(("dove-tab", ix))
        .relative()
        .flex()
        .flex_none()
        .min_w(TAB_MIN_WIDTH)
        .h_full()
        .items_center()
        .gap(TAB_GAP)
        .px(TAB_PAD)
        .when(selected, |tab| tab.bg(t.panel_bg))
        .when(!selected && hovered, |tab| tab.bg(t.veil(0x0f)))
        .text_size(px(13.))
        .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
        .text_color(if selected { t.text } else { t.text_secondary })
        .cursor_pointer()
        // The shown tab is the bar's one Tab stop; Ctrl Tab moves between them.
        .map(|this| {
            let label = match (tab.dirty, pinned) {
                (true, true) => format!("{name}, unsaved, pinned"),
                (true, false) => format!("{name}, unsaved"),
                (false, true) => format!("{name}, pinned"),
                (false, false) => name.to_string(),
            };
            if selected { this.control(accesskit::Role::Tab, label, &t) } else { this.role(accesskit::Role::Tab).aria_label(label) }
        })
        .aria_selected(selected)
        .child(icon)
        .child(title)
        .children(mark)
        .children(close)
        .when(line_left, |tab| tab.child(insert_line().left(px(-1.)).bg(t.blue)))
        .when(line_right, |tab| tab.child(insert_line().right(px(-1.)).bg(t.blue)))
        .child({
            canvas(
                move |bounds, _, _| {
                    drawn.borrow_mut().insert(id, bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        })
        .on_hover({
            let state = state.clone();
            move |inside, _, cx| {
                state.update(cx, |state, cx| {
                    if *inside {
                        state.hovered = Some(ix);
                        if state.card.is_some_and(|card| card != id) {
                            state.card = None;
                        }
                    } else if state.hovered == Some(ix) {
                        state.hovered = None;
                    }
                    cx.notify();
                })
            }
        })
        .on_click({
            let group = group.clone();
            move |event, window, cx| {
                if event.click_count() == 1 {
                    group.select_tab(ix, window, cx);
                }
            }
        })
        .on_mouse_up(MouseButton::Middle, {
            let workspace = workspace.clone();
            move |_, window, cx| {
                if !pinned {
                    super::close_panel(&workspace, id, window, cx);
                }
            }
        })
        .when_some(drag, |this, drag| {
            let ghost = drop::GhostTab::of(tab.file.clone(), name.clone());
            let node = group.node();
            this.on_drag(drag, move |drag, offset, _, cx| {
                cx.stop_propagation();
                drop::tab_drag_started(node, cx);
                drag.set_drag_offset(offset);
                drag.set_preview_size(drop::GHOST_SIZE);
                let ghost = ghost.clone().grabbed_at(offset);
                cx.new(|_| ghost)
            })
        })
        .when(group.is_droppable(), |this| {
            let group = group.clone();
            let moving = state.clone();
            this.on_drag_move::<DragPanel>(move |event, _, cx| {
                if !event.bounds.contains(&event.event.position) {
                    return;
                }
                let middle = event.bounds.left() + event.bounds.size.width / 2.;
                let at = if event.event.position.x < middle { position } else { position + 1 };
                moving.update(cx, |state, cx| {
                    if state.insert != Some(at) {
                        state.insert = Some(at);
                        cx.notify();
                    }
                });
            })
            .on_drop({
                let state = state.clone();
                move |drag: &DragPanel, window, cx| {
                    let at = state.update(cx, |state, _| state.insert.take()).unwrap_or(position);
                    // Base counts the slot among every panel, hidden ones too.
                    group.drop_panel(drag.clone(), Some(at.min(group.panels().len())), true, window, cx);
                }
            })
        })
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            let items = tab_menu(&menu_tab, &workspace_menu, cx);
            let at = event.position + TAB_MENU_OFFSET;
            menus::open(&slot, id.as_u64(), items, at, Anchor::TopLeft, TAB_MENU_WIDTH, window, cx);
        })
        .into_any_element()
}

/// The blue line where a dragged tab lands.
fn insert_line() -> Div {
    div().absolute().top(px(4.)).w(px(2.)).h(px(30.)).rounded(px(1.))
}

/// The room past the last tab: a tab dropped there goes to the end.
fn drop_end(group: &TabGroupContext, count: usize, state: &Entity<BarState>, cx: &App) -> impl IntoElement {
    let node = group.node();
    let _ = cx;
    div().id(("dove-editor-tab-end", node.as_u64() as usize)).flex_1().min_w(px(16.)).h_full().when(group.is_droppable(), |this| {
        let moving = state.clone();
        let group = group.clone();
        let panels = group.panels().len();
        this.on_drag_move::<DragPanel>(move |event, _, cx| {
            if event.bounds.contains(&event.event.position) {
                moving.update(cx, |state, cx| {
                    if state.insert != Some(count) {
                        state.insert = Some(count);
                        cx.notify();
                    }
                });
            }
        })
        .on_drop(move |drag: &DragPanel, window, cx| {
            // Past its own last tab, a tab moves to the end; one from
            // elsewhere is appended.
            let ix = (drag.source() == node).then(|| panels.saturating_sub(1));
            group.drop_panel(drag.clone(), ix, false, window, cx);
        })
    })
}

/// What a tab's menu acts on.
#[derive(Clone)]
struct MenuTab {
    id: PanelId,
    file: Option<PathBuf>,
    pinned: bool,
    /// Every tab of the group, in order, with whether it is saved.
    group: Vec<(PanelId, bool)>,
    splittable: bool,
    agent: Option<(Entity<AgentSession>, Arc<str>, Role, Option<SharedString>)>,
}

impl MenuTab {
    fn of(tab: &TabInfo, group: &TabGroupContext, cx: &App) -> Self {
        let tabs = group
            .panels()
            .iter()
            .map(|panel| {
                let saved = panel.view().downcast::<FilePanel>().map_or(true, |file| !file.read(cx).is_dirty());
                (panel.panel_id(cx), saved)
            })
            .collect::<Vec<_>>();
        Self {
            id: tab.id,
            file: tab.file.clone(),
            pinned: is_pinned(tab.id, cx),
            // A file opens again beside its group; another pane splits off.
            splittable: tabs.len() > 1 || tab.file.is_some(),
            group: tabs,
            agent: tab.agent().map(|agent| (agent.session.clone(), agent.agent.clone(), agent.role, counts_label(agent))),
        }
    }

    fn closable(&self, cx: &App) -> impl Iterator<Item = (usize, PanelId, bool)> {
        let pins: Vec<bool> = self.group.iter().map(|(id, _)| is_pinned(*id, cx)).collect();
        self.group.clone().into_iter().enumerate().filter(move |(ix, _)| !pins[*ix]).map(|(ix, (id, saved))| (ix, id, saved))
    }
}

fn h_row(gap: Pixels) -> Div {
    div().flex().items_center().gap(gap).whitespace_nowrap()
}

/// The tags of the bar's own buttons in its [`menus::MenuSlot`]; a tab's
/// menu is tagged with its panel's id.
const MENU_SPLIT: u64 = u64::MAX;
const MENU_MORE: u64 = u64::MAX - 1;
const MENU_HIDDEN: u64 = u64::MAX - 2;
/// The +N list's width.
const HIDDEN_MENU_WIDTH: f32 = 260.;
/// The menus' widths.
const TAB_MENU_WIDTH: f32 = 270.;
/// A tab's menu hangs just below and right of the pointer, clear of its tip.
const TAB_MENU_OFFSET: Point<Pixels> = Point { x: px(4.), y: px(14.) };
const BAR_MENU_WIDTH: f32 = 300.;

/// Where Split ▾'s and ⋯'s menus hang: their top right corner 10px in from
/// the bar's right end, at its bottom.
fn bar_menu_corner(bar: Bounds<Pixels>) -> Point<Pixels> {
    point(bar.right() - px(10.), bar.bottom())
}

/// A tab's right-click menu.
fn tab_menu(tab: &MenuTab, workspace: &WeakEntity<Workspace>, cx: &App) -> Vec<MenuItem> {
    let id = tab.id;
    let at = tab.group.iter().position(|(panel, _)| *panel == id).unwrap_or(0);
    let others: Vec<PanelId> = tab.closable(cx).filter(|(_, panel, _)| *panel != id).map(|(_, panel, _)| panel).collect();
    let right: Vec<PanelId> = tab.closable(cx).filter(|(ix, _, _)| *ix > at).map(|(_, panel, _)| panel).collect();
    let saved: Vec<PanelId> = tab.closable(cx).filter(|(_, _, saved)| *saved).map(|(_, panel, _)| panel).collect();
    let close_many = |ids: Vec<PanelId>| {
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            let ids = ids.clone();
            let _ = workspace.update(cx, |workspace, cx| workspace.close_panels(ids, window, cx));
        }
    };
    let split = |placement: Placement| {
        let workspace = workspace.clone();
        move |window: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |workspace, cx| workspace.split_tab(id, placement, window, cx));
        }
    };
    let mut items = vec![
        with_keys(MenuItem::new("Close"), keys_for(&ClosePanel, cx)).disabled(tab.pinned).on_select(close_many(vec![id])),
        MenuItem::new("Close others").disabled(others.is_empty()).on_select(close_many(others)),
        MenuItem::new("Close to the right").disabled(right.is_empty()).on_select(close_many(right)),
        MenuItem::new("Close saved").disabled(saved.is_empty()).on_select(close_many(saved)),
        MenuItem::separator(),
        with_keys(MenuItem::new("Split right"), keys_for(&SplitRight, cx)).disabled(!tab.splittable).on_select(split(Placement::Right)),
        MenuItem::new("Split down").disabled(!tab.splittable).on_select(split(Placement::Bottom)),
        MenuItem::separator(),
        MenuItem::new(if tab.pinned { "Unpin tab" } else { "Pin tab" }).on_select(move |_, cx| toggle_pin(id, cx)),
    ];
    let Some(path) = tab.file.clone() else {
        return items;
    };
    let workspace_window = workspace.clone();
    let window_path = path.clone();
    items.insert(
        7,
        MenuItem::new("Open in new window").on_select(move |window, cx| {
            let source = workspace_window.upgrade().and_then(|workspace| workspace.read(cx).open_file_panel(&window_path, cx));
            if let Some(source) = source {
                super::file_window::open(source, window.bounds().size, cx);
            }
        }),
    );
    let copy = path.clone();
    let reveal = path.clone();
    let workspace_reveal = workspace.clone();
    items.push(
        MenuItem::new("Copy path")
            .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string_lossy().into_owned()))),
    );
    items.push(MenuItem::new("Reveal in Files").on_select(move |window, cx| {
        let _ = workspace_reveal.update(cx, |workspace, cx| workspace.pin_files(&reveal, window, cx));
    }));
    items.push(MenuItem::separator());
    if let Some((session, agent, role, counts)) = tab.agent.clone() {
        let workspace = workspace.clone();
        let row = MenuItem::new(format!("Show {}'s changes", role.label())).role(role);
        let row = match counts {
            Some(counts) => row.detail(counts),
            None => row,
        };
        items.push(row.on_select(move |window, cx| {
            let (session, agent) = (session.clone(), agent.clone());
            let _ = workspace.update(cx, |workspace, cx| workspace.show_agent_changes(session, agent, window, cx));
        }));
    }
    let workspace = workspace.clone();
    items.push(MenuItem::new("Ask AI about this file").ai().on_select(move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| workspace.ask_about_file(&path, window, cx));
    }));
    items
}

/// A bar button (Split ▾, ⋯): ghost until hovered, pressed while its menu
/// is open.
fn bar_button(id: ElementId, pressed: bool, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .map(|button| if pressed { button.bg(t.veil(0x14)) } else { button.hover(|style| style.bg(t.veil(0x0f))) })
}

/// Whether the bar offers Split: always, but over a binary document only
/// when it splits and isn't split already (frames A2 and A5).
fn split_shown(shown: Option<&TabInfo>, area: &WeakEntity<DockArea>, cx: &App) -> bool {
    match shown.and_then(|tab| crate::pages::binary::document::splits(&tab.panel.view(), cx)) {
        None => true,
        Some(false) => false,
        Some(true) => !area
            .upgrade()
            .and_then(|area| area.read(cx).layout(DockPlacement::Center).map(|tree| count_groups(tree.root()) > 1))
            .unwrap_or(false),
    }
}

/// Split ▾: split this group, join the splits, the task's chat or a
/// terminal beside it.
fn split_button(
    group: &TabGroupContext,
    shown: Option<&TabInfo>,
    area: &WeakEntity<DockArea>,
    workspace: &WeakEntity<Workspace>,
    menu: &Entity<MenuSlot>,
    bar: Rc<Cell<Bounds<Pixels>>>,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let node = group.node();
    let shown_id = shown.map(|tab| tab.id);
    let splittable = group.panels().len() > 1 || shown.is_some_and(|tab| tab.file.is_some());
    let task = shown.and_then(|tab| tab.agents.first()).map(|agent| agent.session.clone());
    let joinable = area
        .upgrade()
        .and_then(|area| area.read(cx).layout(DockPlacement::Center).map(|tree| count_groups(tree.root()) > 1))
        .unwrap_or(false);
    let workspace = workspace.clone();
    let slot = menu.clone();
    bar_button(ElementId::NamedInteger("dove-editor-split".into(), node.as_u64()), menus::is_open(menu, MENU_SPLIT, cx), cx)
        .gap(px(6.))
        .h(px(23.))
        .px(px(8.))
        .child(Icon::new(IconName::Columns2).size(px(15.)).text_color(t.text_secondary))
        .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Split"))
        .control(accesskit::Role::Button, "Split", &t)
        .aria_expanded(menus::is_open(menu, MENU_SPLIT, cx))
        .on_click(move |_, window, cx| {
            let run = |f: fn(&mut Workspace, PanelId, NodeId, &mut Window, &mut Context<Workspace>)| {
                let workspace = workspace.clone();
                move |window: &mut Window, cx: &mut App| {
                    let Some(id) = shown_id else { return };
                    let _ = workspace.update(cx, |workspace, cx| f(workspace, id, node, window, cx));
                }
            };
            let chat = task.clone();
            let workspace_chat = workspace.clone();
            let items = vec![
                with_keys(MenuItem::new("Split right").icon(IconName::Columns2), keys_for(&SplitRight, cx))
                    .disabled(!splittable)
                    .on_select(run(|w, id, _, window, cx| w.split_tab(id, Placement::Right, window, cx))),
                // Ctrl K Ctrl \ is the palette's chord for it.
                with_keys(MenuItem::new("Split down"), keys_for(&SplitDown, cx))
                    .disabled(!splittable)
                    .on_select(run(|w, id, _, window, cx| w.split_tab(id, Placement::Bottom, window, cx))),
                MenuItem::new("Join splits").disabled(!joinable).on_select(run(|w, _, node, window, cx| w.join_splits(node, window, cx))),
                MenuItem::separator(),
                MenuItem::new("Open the task's chat in a split").ai().disabled(chat.is_none()).on_select(move |window, cx| {
                    let Some(session) = chat.clone() else { return };
                    let _ = workspace_chat.update(cx, |workspace, cx| workspace.open_chat_in_split(session, node, window, cx));
                }),
                MenuItem::new("Open a terminal in a split")
                    .icon(IconName::Terminal)
                    .on_select(run(|w, id, _, window, cx| w.terminal_in_split(id, window, cx))),
            ];
            menus::open(&slot, MENU_SPLIT, items, bar_menu_corner(bar.get()), Anchor::TopRight, BAR_MENU_WIDTH, window, cx);
        })
}

/// +N ▾: the tabs that don't fit the bar, newest first, and closing the
/// ones you haven't touched (neither edited nor changed by an agent).
fn overflow_button(
    group: &TabGroupContext,
    hidden: &[&TabInfo],
    state: &Entity<BarState>,
    workspace: &WeakEntity<Workspace>,
    menu: &Entity<MenuSlot>,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let node = group.node();
    let rows: Vec<(usize, SharedString, Option<SharedString>)> =
        hidden.iter().map(|tab| (tab.ix, tab.name(cx), tab.agent().map(|agent| SharedString::new_static(agent.role.label())))).collect();
    let untouched: Vec<PanelId> = hidden
        .iter()
        .filter(|tab| !tab.dirty && !is_pinned(tab.id, cx) && !tab.agent().is_some_and(|agent| lines(agent) > 0 || agent.editing))
        .map(|tab| tab.id)
        .collect();
    let label: SharedString = format!("+{}", hidden.len()).into();
    let at = state.read(cx).overflow.clone();
    let (group, workspace, slot) = (group.clone(), workspace.clone(), menu.clone());
    let open = menus::is_open(menu, MENU_HIDDEN, cx);
    div()
        .id(ElementId::NamedInteger("dove-editor-hidden".into(), node.as_u64()))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h_full()
        .px(px(10.))
        .bg(t.veil(if open { 0x1f } else { 0x14 }))
        .hover(|this| this.bg(t.veil(0x1f)))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(t.text)
        .control(accesskit::Role::Button, format!("{} more tabs open but not shown", hidden.len()), &t)
        .child(label)
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_secondary))
        .child({
            let at = at.clone();
            canvas(move |bounds, _, _| at.set(bounds), |_, _, _, _| {}).absolute().size_full()
        })
        .on_click(move |_, window, cx| {
            let mut items = vec![MenuItem::header("Open but not shown", None)];
            for (ix, name, role) in &rows {
                let row = MenuItem::new(name.clone()).icon(IconName::FileText);
                let row = match role {
                    Some(role) => row.detail(role.clone()),
                    None => row,
                };
                let (group, ix) = (group.clone(), *ix);
                items.push(row.on_select(move |window, cx| group.select_tab(ix, window, cx)));
            }
            items.push(MenuItem::separator());
            let (close, workspace) = (untouched.clone(), workspace.clone());
            items.push(MenuItem::new("Close the ones you haven't touched").icon(IconName::X).disabled(close.is_empty()).on_select(
                move |window, cx| {
                    let ids = close.clone();
                    let _ = workspace.update(cx, |workspace, cx| workspace.close_panels(ids, window, cx));
                },
            ));
            let button = at.get();
            let corner = point(button.left() - px(16.), button.bottom() + px(6.));
            menus::open(&slot, MENU_HIDDEN, items, corner, Anchor::TopLeft, HIDDEN_MENU_WIDTH, window, cx);
        })
}

/// ⋯: every tab of the group, the recently closed ones, Close all and
/// Close saved.
fn more_button(
    group: &TabGroupContext,
    tabs: &[TabInfo],
    workspace: &WeakEntity<Workspace>,
    menu: &Entity<MenuSlot>,
    bar: Rc<Cell<Bounds<Pixels>>>,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    let node = group.node();
    let root = workspace.upgrade().map(|workspace| workspace.read(cx).project_root(cx));
    let shown = group.active_panel().map(|panel| panel.panel_id(cx));
    let rows: Vec<(usize, SharedString, Option<SharedString>, Option<Role>, bool)> = tabs
        .iter()
        .map(|tab| {
            let role = tab.agent().map(|agent| agent.role);
            let detail = match (role, &tab.file) {
                (Some(role), _) => Some(SharedString::new_static(role.label())),
                (None, Some(path)) => parent_label(path, root.as_deref()),
                _ => None,
            };
            (tab.ix, tab.name(cx), detail, role, shown == Some(tab.id))
        })
        .collect();
    let all: Vec<PanelId> = tabs.iter().map(|tab| tab.id).filter(|id| !is_pinned(*id, cx)).collect();
    let saved: Vec<PanelId> = tabs.iter().filter(|tab| !tab.dirty && !is_pinned(tab.id, cx)).map(|tab| tab.id).collect();
    // The shown pane's own tools (a disassembly's Run, a profile's Refresh) lead the menu.
    let tools = group.active_panel().and_then(|panel| crate::panes::tools_of(&panel.view(), cx));
    let shown_view = group.active_panel().map(|panel| panel.view());
    let group = group.clone();
    let workspace = workspace.clone();
    let slot = menu.clone();
    bar_button(ElementId::NamedInteger("dove-editor-more".into(), node.as_u64()), menus::is_open(menu, MENU_MORE, cx), cx)
        .justify_center()
        .size(px(28.))
        .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_secondary))
        .control(accesskit::Role::Button, "All tabs and more", &t)
        .aria_expanded(menus::is_open(menu, MENU_MORE, cx))
        .on_click(move |_, window, cx| {
            // A binary document with its own menu shows only that (a
            // function's, state 22).
            if let Some(items) = shown_view.as_ref().and_then(|view| crate::pages::binary::document::menu(view, window, cx)) {
                let width = crate::pages::binary::menu::WIDTH;
                menus::open(&slot, MENU_MORE, items, bar_menu_corner(bar.get()), Anchor::TopRight, width, window, cx);
                return;
            }
            let mut items = Vec::new();
            if let Some(tools) = &tools {
                for (ix, tool) in tools.iter().enumerate() {
                    let all = tools.clone();
                    let item = MenuItem::new(tool.label).icon(tool.icon);
                    let item = match tool.checked {
                        Some(checked) => item.checked(checked()),
                        None => item,
                    };
                    items.push(item.on_select(move |window, cx| (all[ix].run)(window, cx)));
                }
                items.push(MenuItem::separator());
            }
            items.push(MenuItem::section(format!("Open in this split \u{b7} {}", rows.len())));
            for (position, (ix, name, detail, role, current)) in rows.iter().enumerate() {
                let row = match role {
                    Some(role) => MenuItem::new(name.clone()).role(*role),
                    None => MenuItem::new(name.clone()).icon(IconName::FileText),
                };
                // The tab that is shown: its icon blue.
                let row = if *current { row.current() } else { row };
                let row = match detail {
                    Some(detail) => row.detail(detail.clone()),
                    None => row,
                };
                let group = group.clone();
                let ix = *ix;
                items.push(with_keys(row, tab_keys(position, cx)).on_select(move |window, cx| group.select_tab(ix, window, cx)));
            }
            let closed = workspace.upgrade().map(|workspace| workspace.read(cx).recently_closed(cx)).unwrap_or_default();
            if !closed.is_empty() {
                items.push(MenuItem::separator());
                items.push(MenuItem::section("Recently closed"));
                for (path, at) in closed.into_iter().take(5) {
                    let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
                    let workspace = workspace.clone();
                    items.push(MenuItem::new(name).icon(IconName::RotateCcwClock).detail(ago(at)).on_select(move |window, cx| {
                        let path = path.clone();
                        let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
                    }));
                }
            }
            let (close_all, close_saved) = (all.clone(), saved.clone());
            let (workspace_all, workspace_saved) = (workspace.clone(), workspace.clone());
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Close all").disabled(close_all.is_empty()).on_select(move |window, cx| {
                let ids = close_all.clone();
                let _ = workspace_all.update(cx, |workspace, cx| workspace.close_panels(ids, window, cx));
            }));
            items.push(MenuItem::new("Close saved").disabled(close_saved.is_empty()).on_select(move |window, cx| {
                let ids = close_saved.clone();
                let _ = workspace_saved.update(cx, |workspace, cx| workspace.close_panels(ids, window, cx));
            }));
            menus::open(&slot, MENU_MORE, items, bar_menu_corner(bar.get()), Anchor::TopRight, BAR_MENU_WIDTH, window, cx);
        })
}

/// The keys that bring the `position`th tab of a group forward (Alt 1 to
/// Alt 9).
fn tab_keys(position: usize, cx: &App) -> Option<SharedString> {
    let action: Box<dyn Action> = match position {
        0 => Box::new(FocusBlock1),
        1 => Box::new(FocusBlock2),
        2 => Box::new(FocusBlock3),
        3 => Box::new(FocusBlock4),
        4 => Box::new(FocusBlock5),
        5 => Box::new(FocusBlock6),
        6 => Box::new(FocusBlock7),
        7 => Box::new(FocusBlock8),
        8 => Box::new(FocusBlock9),
        _ => return None,
    };
    keys_for(action.as_ref(), cx)
}

/// "dove-git/src": the last two parts of the file's folder under the
/// project; nothing for a file at the project's top.
fn parent_label(path: &Path, root: Option<&Path>) -> Option<SharedString> {
    let path = root.and_then(|root| path.strip_prefix(root).ok()).unwrap_or(path);
    let parent = path.parent()?;
    let parts: Vec<String> = parent.components().rev().take(2).map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
    (!parts.is_empty()).then(|| parts.into_iter().rev().collect::<Vec<_>>().join("/").into())
}

/// "2m ago", "just now".
fn ago(at: Instant) -> SharedString {
    let secs = at.elapsed().as_secs();
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60).into(),
        3600..86_400 => format!("{}h ago", secs / 3600).into(),
        _ => format!("{}d ago", secs / 86_400).into(),
    }
}

/// The card under an agent's mark: who changed the file and what waits,
/// with Keep all, Review and Open chat.
fn agent_card(tab: &TabInfo, state: &Entity<BarState>, workspace: &WeakEntity<Workspace>, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let Some(agent) = tab.agent() else {
        return Empty.into_any_element();
    };
    let role = agent.role;
    let pending = pending(tab, agent, cx);
    let path = tab.file.clone();
    let session = agent.session.clone();
    let name = agent.agent.clone();
    let at = under_tab(tab.id, state, cx);
    let keep = {
        let (session, path, state) = (session.clone(), path.clone(), state.clone());
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(path) = &path {
                keep_file(&session, path, cx);
            }
            state.update(cx, |state, cx| {
                state.card = None;
                cx.notify();
            });
        }
    };
    let review = {
        let (session, name, workspace) = (session.clone(), name.clone(), workspace.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let (session, name) = (session.clone(), name.clone());
            let _ = workspace.update(cx, |workspace, cx| workspace.show_agent_changes(session, name, window, cx));
        }
    };
    let chat = {
        let (session, workspace) = (session.clone(), workspace.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let session = session.clone();
            let _ = workspace.update(cx, |workspace, cx| workspace.open_session(session, window, cx));
        }
    };
    let hover_state = state.clone();
    deferred(
        anchored().position(at).snap_to_window().child(
            div()
                .id("dove-tab-agent-card")
                .occlude()
                .on_mouse_down_out({
                    let state = state.clone();
                    move |_, _, cx| {
                        state.update(cx, |state, cx| {
                            state.card = None;
                            cx.notify();
                        })
                    }
                })
                .w(px(300.))
                .child(
                    kit::popover(&t)
                        .id("dove-tab-agent-card-body")
                        .rounded(px(10.))
                        .on_hover(move |inside, _, cx| {
                            if !*inside {
                                hover_state.update(cx, |state, cx| {
                                    state.card = None;
                                    cx.notify();
                                });
                            }
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(5.))
                                .px(px(12.))
                                .py(px(10.))
                                .child(
                                    h_row(px(7.)).child(kit::role_icon(role, 13., &t)).child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text)
                                            .child(format!("{} changed this file", role.label())),
                                    ),
                                )
                                .child(
                                    h_row(px(6.))
                                        .text_size(px(12.))
                                        .children(counts_label(agent).map(|counts| div().text_color(t.text_secondary).child(counts)))
                                        .child(div().text_color(t.text_muted).child(if agent.editing {
                                            "\u{b7} still editing".to_string()
                                        } else {
                                            format!("\u{b7} {pending} waiting for you")
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(14.))
                                .pt(px(7.))
                                .pb(px(8.))
                                .px(px(12.))
                                .bg(t.shade(0x26))
                                .text_size(px(12.))
                                .child(card_action("dove-card-keep", Some(IconName::Check), "Keep all", t.text).on_click(keep))
                                .child(
                                    card_action("dove-card-review", Some(IconName::Columns2), "Review", t.text_secondary).on_click(review),
                                )
                                .child(div().flex_1())
                                .child(card_action("dove-card-chat", None, "Open chat", t.blue).on_click(chat)),
                        ),
                ),
        ),
    )
    .with_priority(1)
    .into_any_element()
}

fn card_action(id: &'static str, icon: Option<IconName>, label: &'static str, color: Hsla) -> Stateful<Div> {
    h_row(px(5.))
        .id(id)
        .cursor_pointer()
        .text_color(color)
        .hover(|style| style.opacity(0.8))
        .role(accesskit::Role::Button)
        .aria_label(label)
        .when_some(icon, |row, icon| row.child(Icon::new(icon).size(px(14.)).text_color(color)))
        .child(label)
}

/// Where a card under tab `id` hangs, in the window: 2px under the tab,
/// 20px in from its left, from the last frame's layout.
fn under_tab(id: PanelId, state: &Entity<BarState>, cx: &App) -> Point<Pixels> {
    state
        .read(cx)
        .bounds
        .borrow()
        .get(&id)
        .map_or(point(px(0.), tokens(cx).editor_bar()), |bounds| point(bounds.left() + px(20.), bounds.bottom() + px(2.)))
}

/// ✕ on a tab with an agent's unkept changes: undo them, just close, or
/// keep them and close.
fn close_confirm(tab: &TabInfo, state: &Entity<BarState>, workspace: &WeakEntity<Workspace>, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let Some(agent) = tab.agent() else {
        return Empty.into_any_element();
    };
    let role = agent.role;
    let pending = pending(tab, agent, cx);
    let name = tab.name(cx);
    let id = tab.id;
    let path = tab.file.clone().unwrap_or_default();
    let session = agent.session.clone();
    let at = under_tab(tab.id, state, cx);
    let dismiss = {
        let state = state.clone();
        move |cx: &mut App| {
            state.update(cx, |state, cx| {
                state.confirm = None;
                cx.notify();
            })
        }
    };
    let undo = {
        let (workspace, session, path, dismiss) = (workspace.clone(), session.clone(), path.clone(), dismiss.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            dismiss(cx);
            let workspace = workspace.clone();
            undo_file(&session, &path, window, cx, move |window, cx| super::close_panel(&workspace, id, window, cx));
        }
    };
    let just_close = {
        let (workspace, dismiss) = (workspace.clone(), dismiss.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            dismiss(cx);
            super::close_panel(&workspace, id, window, cx);
        }
    };
    let keep = {
        let (workspace, session, path, dismiss) = (workspace.clone(), session.clone(), path.clone(), dismiss.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            dismiss(cx);
            keep_file(&session, &path, cx);
            super::close_panel(&workspace, id, window, cx);
        }
    };
    deferred(
        anchored().position(at).snap_to_window().child(
            div()
                .id("dove-tab-close-confirm")
                .occlude()
                .w(px(330.))
                .on_mouse_down_out({
                    let dismiss = dismiss.clone();
                    move |_, _, cx| dismiss(cx)
                })
                .child(
                    kit::popover(&t)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .pt(px(11.))
                                .pb(px(10.))
                                .px(px(12.))
                                .child(
                                    h_row(px(7.)).child(kit::role_icon(role, 13., &t)).child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text)
                                            .child(format!("{name} has {}'s changes", role.label())),
                                    ),
                                )
                                .child(
                                    div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).whitespace_normal().child(
                                        format!("{pending} you haven't kept. Closing the tab doesn't throw them away unless you say so."),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .pt(px(8.))
                                .pb(px(10.))
                                .px(px(12.))
                                .child(Btn::new("dove-close-undo", "Undo them").on_click(undo))
                                .child(div().flex_1())
                                .child(Btn::new("dove-close-just", "Just close").on_click(just_close))
                                .child(Btn::new("dove-close-keep", "Keep and close").primary().on_click(keep)),
                        ),
                ),
        ),
    )
    .with_priority(1)
    .into_any_element()
}

/// Keep what the task's agents changed in `path`.
pub(super) fn keep_file(session: &Entity<AgentSession>, path: &Path, cx: &mut App) {
    let set = tasks::change_set(session, cx);
    let file = set.read(cx).files().iter().find(|file| file.new_path.as_deref() == Some(path)).map(|file| file.id);
    if let Some(file) = file {
        set.update(cx, |set, cx| set.keep(Some(file), cx)).detach();
    }
}

/// Undo what the task's agents changed in `path`, then `then`.
fn undo_file(
    session: &Entity<AgentSession>,
    path: &Path,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let set = tasks::change_set(session, cx);
    let Some(file) = set.read(cx).files().iter().find(|file| file.new_path.as_deref() == Some(path)).map(|file| file.id) else {
        then(window, cx);
        return;
    };
    let plan = set.read(cx).plan_undo(Some(file), cx);
    window
        .spawn(cx, async move |cx| {
            let Ok(plan) = plan.await else { return };
            let Ok(undone) = cx.update(|_, cx| set.update(cx, |set, cx| set.undo(Some(file), plan, cx))) else {
                return;
            };
            if undone.await.is_ok() {
                let _ = cx.update(then);
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn an_unsaved_tab_shows_its_dot_until_hovered() {
        // (selected, hovered, pinned, dirty)
        assert_eq!(tab_end(true, false, false, true), Some(TabEnd::Unsaved), "the shown tab keeps its dot");
        assert_eq!(tab_end(false, false, false, true), Some(TabEnd::Unsaved));
        assert_eq!(tab_end(true, true, false, true), Some(TabEnd::Close), "hovering offers ✕");
        assert_eq!(tab_end(false, false, true, true), Some(TabEnd::Unsaved), "a pinned unsaved tab shows the dot");
        assert_eq!(tab_end(false, true, true, true), Some(TabEnd::Pin));
        assert_eq!(tab_end(true, false, false, false), Some(TabEnd::Close));
        assert_eq!(tab_end(false, true, false, false), Some(TabEnd::Close));
        assert_eq!(tab_end(false, false, true, false), Some(TabEnd::Pin));
        assert_eq!(tab_end(false, false, false, false), None);
    }

    #[test]
    fn tabs_that_dont_fit_go_into_the_list_but_the_shown_one_stays() {
        let widths = [px(100.), px(100.), px(100.), px(100.)];
        assert_eq!(fitting(&widths, Some(3), px(400.)), [true; 4], "all fit: no list");
        // 300 - 56 for +N: two fit.
        assert_eq!(fitting(&widths, Some(0), px(300.)), [true, true, false, false]);
        // The shown tab takes the last fitting one's place.
        assert_eq!(fitting(&widths, Some(3), px(300.)), [true, false, false, true]);
        // Too narrow for any but the shown one.
        assert_eq!(fitting(&widths, Some(2), px(120.)), [false, false, true, false]);
    }

    #[test]
    fn the_folder_label_is_under_the_project() {
        let root = Path::new("C:/work/dove");
        let label = |path: &str| parent_label(Path::new(path), Some(root)).map(|label| label.to_string());
        assert_eq!(label("C:/work/dove/crates/dove-git/src/gutter.rs").as_deref(), Some("dove-git/src"));
        assert_eq!(label("C:/work/dove/docs/gutter.md").as_deref(), Some("docs"));
        assert_eq!(label("C:/work/dove/README.md"), None, "a file at the top has no folder to show");
        assert_eq!(label("D:/elsewhere/notes/today.md").as_deref(), Some("elsewhere/notes"));
    }
}
