//! The Code view's arrangement (frames "Dove IDE · Code view" and "Code tab
//! · panes: resize, hide, split and move"): the default layout (the
//! sidebar left at 264px, the editor groups in the centre, the bottom panel
//! of Terminal, Problems and Output under them at 270px, the agents panel
//! right at 344px), Settings › Layout's shows and hides and where the
//! bottom and agents panels sit, the bottom panel's maximize, and what the
//! tab bars ask of the workspace (closing several tabs, splitting a tab off,
//! joining splits, an agent's changes, a chat or a terminal in a split).
//!
//! The agents panel can also sit in the editor area, as a tab among the files
//! that splits and moves as theirs do ([`Workspace::set_agents_place`]); a
//! narrow window leaves it there instead of sending it to a rail.
//!
//! A hidden sidebar or agents panel is taken out of its dock and kept here,
//! so a dock it shares keeps its other panel; the hidden sidebar shows as
//! its strip of tabs at the window's left edge (see `panes::skin`).

use super::*;

use gpui_kit::component::dock::{DockArrangement, PaneNode, PaneRef, PanelInfo, PanelState};

use crate::{
    narrow::{self, Fit, Over},
    panes::{
        agents_panel::AgentsPanel,
        output::OutputPanel,
        sidebar::{SidebarEvent, SidebarPanel},
        skin::{AGENTS_PANEL, Holds, SIDEBAR, default_dock_size},
        terminal::Shell,
    },
    settings::CodeLayout,
};

/// How many recently closed tabs the ⋯ menu remembers.
const CLOSED_KEPT: usize = 10;

/// What a dock holding the sidebar alone, or the agents panel alone, holds.
const SIDEBAR_ALONE: Holds = Holds { sidebar: true, agents: false };
const AGENTS_ALONE: Holds = Holds { sidebar: false, agents: true };

/// A dock's default size in this window (`skin::default_dock_size`): the
/// docks follow the window.
fn default_size(placement: DockPlacement, arrangement: DockArrangement, holds: Holds, window: &Window, cx: &App) -> Pixels {
    default_dock_size(placement, arrangement, holds, window.viewport_size(), &tokens(cx))
}

/// Where the agents panel was in the editor area when it was taken out of it,
/// by the nodes that stay there without it.
enum Spot {
    /// The `ix`th tab of `group`.
    Tab { group: NodeId, ix: usize },
    /// A group of its own at `beside`'s `placement`, in a split whose slots
    /// had `sizes`.
    Split { beside: NodeId, placement: Placement, sizes: Vec<Pixels> },
}

/// What the Code view keeps of its arrangement between edits.
#[derive(Default)]
pub(super) struct State {
    /// The sidebar while hidden: out of the dock, alive, shown as a strip.
    sidebar: Option<Arc<dyn BasePanelView>>,
    /// The agents panel while hidden.
    agents: Option<Arc<dyn BasePanelView>>,
    /// The file tabs closed lately, newest first, with when.
    closed: VecDeque<(PathBuf, Instant)>,
    /// In a narrow window (`crate::narrow`): the sidebar and the agents
    /// panel out of the dock as rails, the one open over the editor (and
    /// the view it opened in), and the parts pinned docked anyway.
    rail_sidebar: Option<Arc<dyn BasePanelView>>,
    rail_agents: Option<Arc<dyn BasePanelView>>,
    over: Option<(Over, ViewKind)>,
    /// The file in front when the sidebar opened over the editor: opening
    /// another one closes it.
    over_file: Option<PathBuf>,
    pinned_sidebar: bool,
    pinned_agents: bool,
    /// The agents panel left its dock while it took the whole Code view
    /// ([`Workspace::toggle_agents_maximized`]): it does again once back.
    agents_maximized: bool,
    /// Where the agents panel goes back to in the editor area.
    agents_spot: Option<Spot>,
    /// The first fit after a layout was made or restored: a part shown in
    /// Settings › Layout but missing from the dock (a layout saved while
    /// it was a rail) is made anew.
    fitted: bool,
    /// The rail's lit tab: the one the sidebar last showed from it.
    tab: SidebarTab,
    /// Settings › Layout was read again (another project or window may
    /// have changed it): the next fit brings the dock in line with it.
    stale: bool,
}

/// Which hideable panel a pane is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Sidebar,
    Agents,
}

/// The share of the window's width the sidebar and the agents panel take
/// when they come back to their dock, noted when they leave it (hidden, or
/// sent to a narrow window's rail); none for one at its default width.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct HiddenWidths {
    #[serde(skip_serializing_if = "Option::is_none")]
    sidebar: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agents: Option<f32>,
}

impl HiddenWidths {
    fn of(&mut self, part: Part) -> &mut Option<f32> {
        match part {
            Part::Sidebar => &mut self.sidebar,
            Part::Agents => &mut self.agents,
        }
    }

    pub(super) fn sanitized(self) -> Self {
        let valid = |share: &f32| share.is_finite() && *share > 0. && *share < 1.;
        Self { sidebar: self.sidebar.filter(valid), agents: self.agents.filter(valid) }
    }
}

/// How wide the pane `name` is in `state`, `width` wide as a whole.
fn pane_width(state: &PanelState, name: &str, width: Pixels) -> Option<Pixels> {
    if state.panel_name == name {
        return Some(width);
    }
    match &state.info {
        PanelInfo::Stack { sizes, axis: 0 } => {
            let total: f32 = sizes.iter().map(|size| f32::from(*size)).sum();
            state.children.iter().zip(sizes).find_map(|(child, size)| pane_width(child, name, width * (f32::from(*size) / total.max(1.))))
        }
        _ => state.children.iter().find_map(|child| pane_width(child, name, width)),
    }
}

/// The split right above `panel`'s group, with its slots' sizes.
fn split_above(node: &PaneNode, panel: PanelId) -> Option<(NodeId, Vec<Option<Pixels>>)> {
    let PaneRef::Split { children, sizes, .. } = node.kind() else {
        return None;
    };
    if children.iter().any(|child| matches!(child.kind(), PaneRef::Tabs { panels, .. } if panels.contains(&panel))) {
        return Some((node.id(), sizes.to_vec()));
    }
    children.iter().find_map(|child| split_above(child, panel))
}

/// The split holding the group `node`, with the nodes in its slots.
fn split_around(root: &PaneNode, node: NodeId) -> Option<(Axis, Vec<NodeId>)> {
    let PaneRef::Split { axis, children, .. } = root.kind() else {
        return None;
    };
    if children.iter().any(|child| child.id() == node) {
        return Some((axis, children.iter().map(PaneNode::id).collect()));
    }
    children.iter().find_map(|child| split_around(child, node))
}

/// The slot sizes, as drawn, of the split right above the group of the pane
/// `name` in `state`.
fn sizes_around(state: &PanelState, name: &str) -> Option<Vec<Pixels>> {
    if let PanelInfo::Stack { sizes, .. } = &state.info
        && state
            .children
            .iter()
            .any(|group| !matches!(group.info, PanelInfo::Stack { .. }) && group.children.iter().any(|pane| pane.panel_name == name))
    {
        return Some(sizes.clone());
    }
    state.children.iter().find_map(|child| sizes_around(child, name))
}

impl CodeLayout {
    /// Where the agents panel sits.
    pub(crate) fn agents_place(&self) -> DockPlacement {
        if self.agents_center {
            DockPlacement::Center
        } else if self.agents_left {
            DockPlacement::Left
        } else {
            DockPlacement::Right
        }
    }
}

fn part_of(panel: &Arc<dyn BasePanelView>, cx: &App) -> Option<Part> {
    match panel.panel_name(cx) {
        SIDEBAR => Some(Part::Sidebar),
        AGENTS_PANEL => Some(Part::Agents),
        _ => None,
    }
}

impl Workspace {
    /// Settings › Layout: what shows and where the panels sit.
    pub(crate) fn code_layout(&self) -> CodeLayout {
        self.code_layout
    }

    /// The folder the Code view's files are under.
    pub(crate) fn project_root(&self, cx: &App) -> PathBuf {
        self.root(cx)
    }

    /// Add `panel` to the Code view's bottom panel beside its terminals and
    /// bring it forward there, whichever view shows. A bottom panel hidden
    /// in Settings › Layout stays hidden.
    pub(super) fn add_to_code_bottom(&mut self, panel: Arc<dyn BasePanelView>, window: &mut Window, cx: &mut Context<Self>) {
        let dock = self.views.code().dock.clone();
        let id = panel.panel_id(cx);
        let shown = self.code_layout.bottom_panel;
        let terminal = self.active_terminal.as_ref().and_then(WeakEntity::upgrade).map(|terminal| PanelId::from(terminal.entity_id()));
        let target = dock
            .read(cx)
            .layout(DockPlacement::Bottom)
            .and_then(|tree| {
                let anchor = terminal.filter(|terminal| tree.find_panel_node(*terminal).is_some()).or_else(|| tree.panels().next())?;
                tree.find_panel_node(anchor)
            })
            .map(|node| InsertTarget::Tabs { node, ix: None, activate: true });
        dock.update(cx, |dock, cx| {
            let size = default_size(DockPlacement::Bottom, dock.arrangement(), Holds::default(), window, cx);
            dock.add_panel_view(panel, DockPlacement::Bottom, Some(size), window, cx);
            if let Some(target) = target {
                dock.move_panel(id, target, window, cx);
            }
            dock.set_dock_collapsible(DockPlacement::Bottom, true, window, cx);
            if dock.is_dock_open(DockPlacement::Bottom) != shown {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
            }
            dock.select_panel(id, window, cx);
        });
        self.layout_changed(window, cx);
    }

    fn save_code_layout(&mut self, layout: CodeLayout, cx: &mut Context<Self>) {
        self.code_layout = layout;
        let value = if layout == CodeLayout::default() { None } else { serde_json::to_value(layout).ok() };
        crate::settings::store::set(crate::pages::settings::appearance::CODE_LAYOUT_ID, &crate::settings::store::Scope::User, value, cx);
        cx.notify();
    }

    /// The hidden sidebar's view, for its strip of tabs.
    pub(crate) fn sidebar_rail(&self, cx: &App) -> Option<AnyView> {
        self.code
            .sidebar
            .as_ref()
            .filter(|panel| self.dock_area == self.views.code().dock && panel.panel_name(cx) == SIDEBAR)
            .map(|panel| panel.view())
    }

    fn part_panel(&self, part: Part, cx: &App) -> Option<Arc<dyn BasePanelView>> {
        panels_in(self.views.code().dock.read(cx)).into_iter().find(|panel| part_of(panel, cx) == Some(part))
    }

    /// The sidebar for a new layout.
    fn new_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> Arc<dyn BasePanelView> {
        let sidebar = cx.new(|cx| SidebarPanel::new(self.deps(), window, cx));
        // A click on the hidden sidebar's strip brings it back on that tab.
        cx.subscribe_in(&sidebar, window, |this, sidebar, event: &SidebarEvent, window, cx| {
            let SidebarEvent::Expand(tab) = *event;
            if !this.code_layout.sidebar {
                this.toggle_sidebar(window, cx);
            }
            sidebar.update(cx, |sidebar, cx| sidebar.show_tab(tab, window, cx));
        })
        .detach();
        panel_handle(sidebar)
    }

    /// The agents panel for a new layout.
    fn new_agents_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Arc<dyn BasePanelView>> {
        Some(panel_handle(cx.new(|cx| AgentsPanel::new(self.deps(), window, cx))))
    }

    /// Show the Code view's agents panel (made and placed if there is none,
    /// shown if hidden) and give it back.
    pub(crate) fn reveal_agents_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<AgentsPanel>> {
        crate::projects::leave_start(self.weak.entity_id(), cx);
        self.enter_code(window, cx);
        if !self.code_layout.agents_panel {
            self.toggle_agents_panel(window, cx);
        } else if self.part_panel(Part::Agents, cx).is_none() && self.code.rail_agents.is_none() {
            self.unstash(Part::Agents, window, cx);
        }
        // A narrow window: the panel slides over the editor from its rail.
        // Maximized, it is in sight as it is, or comes back so.
        if self.code.agents_maximized {
            self.rail(Part::Agents, false, false, window, cx);
        } else if self.agents_rails(window) && !self.agents_maximized(cx) {
            self.rail(Part::Agents, true, false, window, cx);
        }
        if let Some(panel) = self.code.rail_agents.clone() {
            self.code.over = Some((Over::Agents, ViewKind::Code));
            cx.notify();
            return panel.view().downcast::<AgentsPanel>().ok();
        }
        let panel = self.part_panel(Part::Agents, cx)?;
        let id = panel.panel_id(cx);
        if let Some((placement, _)) = self.locate(id, cx) {
            self.dock_area.update(cx, |dock, cx| {
                if placement != DockPlacement::Center && !dock.is_dock_open(placement) {
                    dock.toggle_dock(placement, window, cx);
                }
                dock.select_panel(id, window, cx);
            });
        }
        panel.view().downcast::<AgentsPanel>().ok()
    }

    /// The bottom panel of a new layout: a terminal, Problems and Output,
    /// the terminal in front.
    fn new_bottom_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> DockLayout {
        let terminal = panel_handle(self.new_terminal_panel(window, cx));
        let problems = panel_handle(cx.new(|cx| ProblemsPanel::new(self.deps(), window, cx)));
        let output = panel_handle(cx.new(|cx| OutputPanel::new(self.deps(), window, cx)));
        DockLayout::v_split()
            .child(DockLayout::tabs().panel_view(terminal, cx).panel_view(problems, cx).panel_view(output, cx).active_index(0), None)
    }

    /// Replace every pane of the Code view with the default arrangement:
    /// the sidebar, the editor, the bottom panel below it and the agents
    /// panel right, then shown, hidden and placed as Settings › Layout
    /// says (which only Reset layout sets back to its defaults).
    pub(super) fn reset_code_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let deps = self.deps();
        let root = self.root(cx);
        let starter = STARTER_FILES.iter().map(|relative| root.join(relative)).find(|path| path.is_file());
        let center_panel = match &starter {
            Some(path) => panel_handle(cx.new(|cx| FilePanel::new(deps.clone(), path.clone(), false, window, cx))),
            None => panel_handle(cx.new(|cx| WelcomePanel::new(deps.clone(), cx))),
        };
        let sidebar = self.new_sidebar(window, cx);
        let agents = self.new_agents_panel(window, cx);
        let bottom = self.new_bottom_panel(window, cx);
        self.code = State { closed: std::mem::take(&mut self.code.closed), ..State::default() };
        self.dock_area.update(cx, |dock, cx| {
            dock.set_arrangement(DockArrangement { closed_bottom_strip: false, ..DockArrangement::default() }, cx);
            dock.set_center(DockLayout::v_split().child(DockLayout::tabs().panel_view(center_panel, cx), None), window, cx);
            dock.set_dock(DockPlacement::Left, DockLayout::v_split().child(DockLayout::tabs().panel_view(sidebar, cx), None), window, cx);
            match agents {
                Some(agents) => dock.set_dock(
                    DockPlacement::Right,
                    DockLayout::v_split().child(DockLayout::tabs().panel_view(agents, cx), None),
                    window,
                    cx,
                ),
                None => dock.remove_dock(DockPlacement::Right, window, cx),
            }
            dock.set_dock(DockPlacement::Bottom, bottom, window, cx);
            let arrangement = dock.arrangement();
            let left = default_size(DockPlacement::Left, arrangement, SIDEBAR_ALONE, window, cx);
            let right = default_size(DockPlacement::Right, arrangement, AGENTS_ALONE, window, cx);
            let bottom = default_size(DockPlacement::Bottom, arrangement, Holds::default(), window, cx);
            dock.set_dock_size(DockPlacement::Left, left, window, cx);
            dock.set_dock_size(DockPlacement::Right, right, window, cx);
            dock.set_dock_size(DockPlacement::Bottom, bottom, window, cx);
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                dock.set_dock_collapsible(placement, true, window, cx);
            }
        });
        self.apply_code_layout(window, cx);
    }

    /// Reset layout in the Code view: the default panes (the sidebar alone
    /// on the left, the agents panel alone on the right, one bottom panel
    /// of terminals, Problems and Output), every part shown where it sits
    /// by default and at its default size. The editor's files and splits
    /// stay; the terminals moved out of the side docks and the editor area
    /// keep running, as tabs of the bottom panel.
    pub(super) fn reset_code_arrangement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        self.code.agents_maximized = false;
        self.code.agents_spot = None;
        self.restore_agents_size(window, cx);
        self.set_agents_place(DockPlacement::Right, window, cx);
        self.set_bottom_right(false, window, cx);
        let layout = CodeLayout::default();
        self.code_layout = layout;
        self.dock_fit.hidden = HiddenWidths::default();
        self.unstash(Part::Sidebar, window, cx);
        self.unstash(Part::Agents, window, cx);
        let bottom = (!self.dock_area.read(cx).has_dock(DockPlacement::Bottom)).then(|| self.new_bottom_panel(window, cx));
        self.dock_area.update(cx, |dock, cx| {
            dock.set_arrangement(DockArrangement { closed_bottom_strip: false, ..DockArrangement::default() }, cx);
            if let Some(bottom) = bottom {
                dock.set_dock(DockPlacement::Bottom, bottom, window, cx);
                dock.set_dock_collapsible(DockPlacement::Bottom, true, window, cx);
            }
            if !dock.is_dock_open(DockPlacement::Bottom) {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
            }
        });
        self.default_panes(window, cx);
        let has_sidebar = self.part_panel(Part::Sidebar, cx).is_some();
        self.dock_area.update(cx, |dock, cx| {
            let arrangement = dock.arrangement();
            if has_sidebar {
                let left = default_size(DockPlacement::Left, arrangement, SIDEBAR_ALONE, window, cx);
                dock.set_dock_size(DockPlacement::Left, left, window, cx);
            }
            let right = default_size(DockPlacement::Right, arrangement, AGENTS_ALONE, window, cx);
            let bottom = default_size(DockPlacement::Bottom, arrangement, Holds::default(), window, cx);
            dock.set_dock_size(DockPlacement::Right, right, window, cx);
            dock.set_dock_size(DockPlacement::Bottom, bottom, window, cx);
        });
        self.save_code_layout(layout, cx);
        self.save_layout_now(cx);
        self.layout_changed(window, cx);
    }

    /// [`Self::reset_code_arrangement`]'s panes. Terminals, Problems and
    /// Output outside the bottom panel's first group go there (terminals
    /// from the editor area too); a file in a side dock goes to the editor;
    /// any other pane in a side dock closes.
    fn default_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dock = self.views.code().dock.clone();
        let mut moves: Vec<(PanelId, InsertTarget)> = Vec::new();
        let mut closes: Vec<PanelId> = Vec::new();
        {
            let area = dock.read(cx);
            let first_group = |placement: DockPlacement| {
                area.layout(placement).and_then(|tree| tree.panels().next().and_then(|panel| tree.find_panel_node(panel)))
            };
            let Some(bottom) = first_group(DockPlacement::Bottom) else {
                return;
            };
            let centre = first_group(DockPlacement::Center);
            let tabs = |node| InsertTarget::Tabs { node, ix: None, activate: false };
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Center, DockPlacement::Bottom] {
                let Some(tree) = area.layout(placement) else {
                    continue;
                };
                for id in tree.panels() {
                    let Some(panel) = area.panel(id) else {
                        continue;
                    };
                    if part_of(panel, cx).is_some() {
                        continue;
                    }
                    let view = panel.view();
                    let terminal = view.clone().downcast::<TerminalPanel>().is_ok();
                    let bottom_pane =
                        terminal || view.clone().downcast::<ProblemsPanel>().is_ok() || view.clone().downcast::<OutputPanel>().is_ok();
                    match placement {
                        DockPlacement::Bottom if tree.find_panel_node(id) != Some(bottom) => moves.push((id, tabs(bottom))),
                        DockPlacement::Bottom => {}
                        DockPlacement::Center if terminal => moves.push((id, tabs(bottom))),
                        DockPlacement::Center => {}
                        _ if bottom_pane => moves.push((id, tabs(bottom))),
                        _ => match centre.filter(|_| view.downcast::<FilePanel>().is_ok()) {
                            Some(centre) => moves.push((id, tabs(centre))),
                            None => closes.push(id),
                        },
                    }
                }
            }
        }
        dock.update(cx, |dock, cx| {
            for (id, target) in moves {
                dock.move_panel(id, target, window, cx);
            }
        });
        for id in closes {
            self.close_panel(id, window, cx);
        }
        self.separate_parts(window, cx);
    }

    /// Where a pane added to side dock `placement` without a target goes:
    /// a group there that holds neither the sidebar nor the agents panel,
    /// else a group of its own below the one that does. In their group it
    /// would cover them, and they have no tab to come back with.
    pub(super) fn side_target(&self, placement: DockPlacement, cx: &App) -> Option<InsertTarget> {
        if !matches!(placement, DockPlacement::Left | DockPlacement::Right) {
            return None;
        }
        let area = self.dock_area.read(cx);
        let tree = area.layout(placement)?;
        let holds_part = |id: PanelId| area.panel(id).is_some_and(|panel| part_of(panel, cx).is_some());
        let part_groups: Vec<NodeId> = tree.panels().filter(|id| holds_part(*id)).filter_map(|id| tree.find_panel_node(id)).collect();
        match tree.panels().filter_map(|id| tree.find_panel_node(id)).find(|node| !part_groups.contains(node)) {
            Some(node) => Some(InsertTarget::Tabs { node, ix: None, activate: true }),
            None => part_groups.last().map(|&node| InsertTarget::Split { node, placement: Placement::Bottom, size: None }),
        }
    }

    /// Give the sidebar and the agents panel a group of their own: the
    /// panes sharing it (a layout saved before panes stopped joining them)
    /// go to a group below, and the part shows again.
    fn separate_parts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dock = self.views.code().dock.clone();
        for placement in [DockPlacement::Left, DockPlacement::Right] {
            let shared: Vec<(PanelId, NodeId, Vec<PanelId>)> = {
                let area = dock.read(cx);
                let Some(tree) = area.layout(placement) else {
                    continue;
                };
                tree.panels()
                    .filter(|id| area.panel(*id).is_some_and(|panel| part_of(panel, cx).is_some()))
                    .filter_map(|part| {
                        let node = tree.find_panel_node(part)?;
                        let others: Vec<PanelId> =
                            tree.panels().filter(|id| *id != part && tree.find_panel_node(*id) == Some(node)).collect();
                        (!others.is_empty()).then_some((part, node, others))
                    })
                    .collect()
            };
            for (part, node, others) in shared {
                dock.update(cx, |dock, cx| {
                    let mut into: Option<NodeId> = None;
                    for id in others {
                        let target = match into {
                            Some(group) => InsertTarget::Tabs { node: group, ix: None, activate: false },
                            None => InsertTarget::Split { node, placement: Placement::Bottom, size: None },
                        };
                        dock.move_panel(id, target, window, cx);
                        into = dock.layout(placement).and_then(|tree| tree.find_panel_node(id));
                    }
                    dock.select_panel(part, window, cx);
                });
            }
        }
    }

    /// Bring a restored Code layout in line with Settings › Layout: where
    /// the bottom panel and the agents panel sit, and what is hidden. The
    /// sidebar and the agents panel get their group to themselves.
    pub(super) fn apply_code_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.separate_parts(window, cx);
        let layout = self.code_layout;
        self.dock_area.update(cx, |dock, cx| {
            let arrangement = DockArrangement { bottom_beside: layout.bottom_right, bottom_maximized: false, closed_bottom_strip: false };
            dock.set_arrangement(arrangement, cx);
            if !layout.bottom_panel && dock.is_dock_open(DockPlacement::Bottom) {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
            }
        });
        self.move_agents_panel(window, cx);
        if !layout.sidebar {
            self.stash(Part::Sidebar, window, cx);
        }
        if !layout.agents_panel {
            self.stash(Part::Agents, window, cx);
        }
    }

    /// Read the settings again, as another project or window may have
    /// changed Settings › Layout: the Code view follows on its next fit.
    pub(crate) fn follow_settings(&mut self, cx: &mut Context<Self>) {
        self.code_layout = crate::settings::code_layout();
        self.code.stale = true;
        cx.notify();
    }

    /// Bring the Code view in line with Settings › Layout as it is now:
    /// a shown part docked (or on its rail), a hidden one put away, the
    /// agents panel on its side, the bottom panel where it sits, shown or
    /// hidden.
    fn reconcile_code_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.code_layout;
        self.dock_area.update(cx, |dock, cx| {
            let mut arrangement = dock.arrangement();
            if arrangement.bottom_beside != layout.bottom_right {
                arrangement = DockArrangement { bottom_beside: layout.bottom_right, bottom_maximized: false, ..arrangement };
                dock.set_arrangement(arrangement, cx);
                let size = default_size(DockPlacement::Bottom, arrangement, Holds::default(), window, cx);
                dock.set_dock_size(DockPlacement::Bottom, size, window, cx);
            }
            if dock.has_dock(DockPlacement::Bottom) && dock.is_dock_open(DockPlacement::Bottom) != layout.bottom_panel {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
                if !layout.bottom_panel {
                    dock.set_arrangement(DockArrangement { bottom_maximized: false, ..arrangement }, cx);
                }
            }
        });
        for (part, shown) in [(Part::Sidebar, layout.sidebar), (Part::Agents, layout.agents_panel)] {
            if shown {
                let railed = match part {
                    Part::Sidebar => self.code.rail_sidebar.is_some(),
                    Part::Agents => self.code.rail_agents.is_some(),
                };
                if !railed && self.part_panel(part, cx).is_none() {
                    self.unstash(part, window, cx);
                }
                continue;
            }
            // Hidden: off its rail too, kept as a hidden part is.
            let railed = match part {
                Part::Sidebar => self.code.rail_sidebar.take(),
                Part::Agents => self.code.rail_agents.take(),
            };
            let Some(panel) = railed else {
                self.stash(part, window, cx);
                continue;
            };
            if self.code.over.is_some_and(|(over, _)| over == Self::over_of(part)) {
                self.code.over = None;
            }
            match part {
                Part::Sidebar => {
                    if let Ok(sidebar) = panel.view().downcast::<SidebarPanel>() {
                        sidebar.update(cx, |sidebar, cx| sidebar.set_collapsed(true, cx));
                    }
                    self.code.sidebar = Some(panel);
                }
                Part::Agents => self.code.agents = Some(panel),
            }
        }
        self.move_agents_panel(window, cx);
        self.layout_changed(window, cx);
    }

    /// Take `part` out of its dock, noting the width it comes back at
    /// ([`Self::place`]). A pane it shared the dock with keeps its own.
    fn take_out(&mut self, part: Part, window: &mut Window, cx: &mut Context<Self>) -> Option<Arc<dyn BasePanelView>> {
        let panel = self.part_panel(part, cx)?;
        let id = panel.panel_id(cx);
        if part == Part::Agents {
            self.code.agents_maximized = self.restore_agents_size(window, cx);
            if let Some(spot) = self.agents_spot(id, cx) {
                self.code.agents_spot = Some(spot);
            }
        }
        let dock = self.views.code().dock.clone();
        let viewport = self.dock_fit.window.unwrap_or_else(|| window.viewport_size());
        let measured = {
            let area = dock.read(cx);
            let state = area.dump(cx);
            let holds = if part == Part::Sidebar { SIDEBAR_ALONE } else { AGENTS_ALONE };
            [(DockPlacement::Left, &state.left_dock), (DockPlacement::Right, &state.right_dock)].into_iter().find_map(
                |(placement, side)| {
                    let total = area.dock_size(placement)?;
                    let width = pane_width(side.as_ref()?.panel(), panel.panel_name(cx), total)?;
                    let default = default_dock_size(placement, area.arrangement(), holds, viewport, &tokens(cx));
                    Some((placement, total, width, default))
                },
            )
        };
        dock.update(cx, |dock, cx| {
            dock.remove_panel_id(id, window, cx);
            if let Some((placement, total, width, _)) = measured
                && total - width > px(1.)
            {
                dock.set_dock_size(placement, total - width, window, cx);
            }
            remove_empty_docks(dock, window, cx);
        });
        if let Some((placement, _, width, default)) = measured {
            *self.dock_fit.hidden.of(part) = (viewport.width > px(0.) && (width - default).abs() > px(1.)).then(|| width / viewport.width);
            self.keep_dock_size(placement, window, cx);
        }
        Some(panel)
    }

    /// Take `part` out of its dock and keep it.
    fn stash(&mut self, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.take_out(part, window, cx) else {
            return;
        };
        match part {
            Part::Sidebar => {
                if let Ok(sidebar) = panel.view().downcast::<SidebarPanel>() {
                    sidebar.update(cx, |sidebar, cx| sidebar.set_collapsed(true, cx));
                }
                self.code.sidebar = Some(panel);
            }
            Part::Agents => self.code.agents = Some(panel),
        }
        self.layout_changed(window, cx);
    }

    /// Put `part` back where Settings › Layout says it sits (made anew if it
    /// was closed).
    fn unstash(&mut self, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        if self.part_panel(part, cx).is_some() {
            return;
        }
        // A rail's pane, else the hidden one, else a new one.
        let panel = match part {
            Part::Sidebar => {
                self.code.rail_sidebar.take().or_else(|| self.code.sidebar.take()).or_else(|| Some(self.new_sidebar(window, cx)))
            }
            Part::Agents => self.code.rail_agents.take().or_else(|| self.code.agents.take()).or_else(|| self.new_agents_panel(window, cx)),
        };
        let Some(panel) = panel else {
            return;
        };
        if let Ok(sidebar) = panel.view().downcast::<SidebarPanel>() {
            sidebar.update(cx, |sidebar, cx| sidebar.set_collapsed(false, cx));
        }
        self.place(part, panel, window, cx);
    }

    /// Add `panel` (the sidebar or the agents panel) to its dock: the
    /// sidebar on the left, outermost; the agents panel right, or left
    /// beside the sidebar. It gets the width it left with
    /// ([`Self::take_out`]), else its default one.
    fn place(&mut self, part: Part, panel: Arc<dyn BasePanelView>, window: &mut Window, cx: &mut Context<Self>) {
        let placement = match part {
            Part::Sidebar => DockPlacement::Left,
            Part::Agents => self.code_layout.agents_place(),
        };
        if placement == DockPlacement::Center {
            self.place_in_centre(panel, None, window, cx);
            return;
        }
        let id = panel.panel_id(cx);
        // A panel already on that side: the new one goes beside it, the
        // sidebar outermost.
        let neighbour = self
            .views
            .code()
            .dock
            .read(cx)
            .layout(placement)
            .and_then(|tree| tree.panels().next())
            .and_then(|other| self.locate(other, cx))
            .map(|(_, node)| node);
        let side = if part == Part::Sidebar { Placement::Left } else { Placement::Right };
        let holds = if part == Part::Sidebar { SIDEBAR_ALONE } else { AGENTS_ALONE };
        let width = match self.dock_fit.hidden.of(part).take() {
            Some(share) if share.is_finite() && share > 0. && share < 1. => window.viewport_size().width * share,
            _ => default_size(placement, self.dock_area.read(cx).arrangement(), holds, window, cx),
        };
        let viewport = window.viewport_size();
        let other_docks = {
            let dock = self.views.code().dock.read(cx);
            let opposite = if placement == DockPlacement::Left { DockPlacement::Right } else { DockPlacement::Left };
            let opposite_w =
                dock.dock_size(opposite).filter(|_| dock.has_dock(opposite) && dock.is_dock_open(opposite)).unwrap_or_default();
            let beside_w = dock
                .dock_size(DockPlacement::Bottom)
                .filter(|_| {
                    dock.arrangement().bottom_beside && dock.has_dock(DockPlacement::Bottom) && dock.is_dock_open(DockPlacement::Bottom)
                })
                .unwrap_or_default();
            opposite_w + beside_w
        };
        let max_dock = (viewport.width > px(0.)).then(|| (viewport.width - other_docks - skin::EDITOR_MIN).max(px(100.)));
        self.dock_area.update(cx, |dock, cx| {
            let before = dock.dock_size(placement).filter(|_| dock.has_dock(placement));
            let clamped = max_dock.map_or(width, |max| match before {
                Some(before) => width.min((max - before).max(px(100.))),
                None => width.min(max),
            });
            dock.add_panel_view(panel, placement, Some(clamped), window, cx);
            match (neighbour, before) {
                (Some(node), Some(before)) => {
                    dock.move_panel(id, InsertTarget::Split { node, placement: side, size: Some(clamped) }, window, cx);
                    // The neighbour's slot is what the dock was.
                    if let Some((split, sizes)) = dock.layout(placement).and_then(|tree| split_above(tree.root(), id)) {
                        let sizes = sizes.into_iter().map(|size| size.unwrap_or(before)).collect();
                        dock.set_split_sizes(split, sizes, window, cx);
                    }
                    let total = max_dock.map_or(before + clamped, |max| (before + clamped).min(max));
                    dock.set_dock_size(placement, total, window, cx);
                }
                _ => dock.set_dock_size(placement, clamped, window, cx),
            }
            dock.set_dock_collapsible(placement, true, window, cx);
            if !dock.is_dock_open(placement) {
                dock.toggle_dock(placement, window, cx);
            }
        });
        self.keep_dock_size(placement, window, cx);
        if part == Part::Agents && std::mem::take(&mut self.code.agents_maximized) {
            self.maximize_agents(window, cx);
        }
        self.layout_changed(window, cx);
    }

    /// Add the agents panel to the editor area: at `target`, else where it was
    /// there last, else as a tab beside the file in front.
    fn place_in_centre(
        &mut self,
        panel: Arc<dyn BasePanelView>,
        target: Option<InsertTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = panel.panel_id(cx);
        let spot = self.code.agents_spot.take().filter(|spot| {
            let (Spot::Tab { group: node, .. } | Spot::Split { beside: node, .. }) = spot;
            target.is_none() && self.dock_area.read(cx).layout(DockPlacement::Center).is_some_and(|tree| tree.find_node(*node).is_some())
        });
        let (target, sizes) = match spot {
            Some(Spot::Tab { group, ix }) => (Some(InsertTarget::Tabs { node: group, ix: Some(ix), activate: true }), None),
            Some(Spot::Split { beside, placement, sizes }) => {
                (Some(InsertTarget::Split { node: beside, placement, size: None }), Some(sizes))
            }
            None => {
                let file = self.active_file().and_then(|file| self.locate(PanelId::from(file.entity_id()), cx));
                let beside = file.filter(|(placement, _)| *placement == DockPlacement::Center).map(|(_, node)| InsertTarget::Tabs {
                    node,
                    ix: None,
                    activate: true,
                });
                (target.or(beside), None)
            }
        };
        self.add_panel(panel, DockPlacement::Center, target, window, cx);
        if let Some(sizes) = sizes {
            self.dock_area.update(cx, |dock, cx| {
                let split = dock.layout(DockPlacement::Center).and_then(|tree| split_above(tree.root(), id));
                if let Some((split, slots)) = split
                    && slots.len() == sizes.len()
                {
                    dock.set_split_sizes(split, sizes, window, cx);
                }
            });
        }
        if std::mem::take(&mut self.code.agents_maximized) {
            self.maximize_agents(window, cx);
        }
        self.layout_changed(window, cx);
    }

    /// Where the agents panel `id` is in the editor area, to go back to.
    fn agents_spot(&self, id: PanelId, cx: &App) -> Option<Spot> {
        let area = self.views.code().dock.read(cx);
        let tree = area.layout(DockPlacement::Center)?;
        let group = tree.find_panel_node(id)?;
        if let PaneRef::Tabs { panels, .. } = tree.find_node(group)?.kind()
            && panels.len() > 1
        {
            return Some(Spot::Tab { group, ix: panels.iter().position(|panel| *panel == id)? });
        }
        let (axis, nodes) = split_around(tree.root(), group)?;
        let ix = nodes.iter().position(|node| *node == group)?;
        let (beside, placement) = match (ix.checked_sub(1), axis) {
            (Some(before), Axis::Horizontal) => (nodes[before], Placement::Right),
            (Some(before), Axis::Vertical) => (nodes[before], Placement::Bottom),
            (None, Axis::Horizontal) => (*nodes.get(1)?, Placement::Left),
            (None, Axis::Vertical) => (*nodes.get(1)?, Placement::Top),
        };
        Some(Spot::Split { beside, placement, sizes: sizes_around(&area.dump(cx).center, AGENTS_PANEL)? })
    }

    /// Whether another tab of the editor area is in front of the agents panel.
    fn agents_covered(&self, cx: &App) -> bool {
        let Some(panel) = self.code_layout.agents_center.then(|| self.part_panel(Part::Agents, cx)).flatten() else {
            return false;
        };
        let mut shown = Vec::new();
        if let Some(tree) = self.views.code().dock.read(cx).layout(DockPlacement::Center) {
            shown_panels(tree.root(), &mut shown);
        }
        !shown.contains(&panel.panel_id(cx))
    }

    /// Bring a covered agents panel in front of the tabs it shares the editor
    /// area with. Whether it was covered.
    pub(super) fn uncover_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let covered = self.agents_covered(cx);
        if covered && let Some(panel) = self.part_panel(Part::Agents, cx) {
            self.focus_panel(panel.panel_id(cx), window, cx);
        }
        covered
    }

    /// A maximized agents panel gives the Code view back once another tab of
    /// its group comes in front of it.
    pub(super) fn agents_give_way(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agents_covered(cx) {
            self.restore_agents_size(window, cx);
        }
    }

    /// Whether a window this narrow sends the agents panel to its rail.
    fn agents_rails(&self, window: &Window) -> bool {
        Fit::of(window).agents_rail && !self.code.pinned_agents && !self.code_layout.agents_center
    }

    /// In a narrow window, the agents panel over the editor from its rail.
    fn slide_agents_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agents_rails(window) {
            self.rail(Part::Agents, true, false, window, cx);
            self.code.over = Some((Over::Agents, ViewKind::Code));
        }
    }

    /// The docked agents panel's group.
    fn agents_node(&self, cx: &App) -> Option<NodeId> {
        self.agents_location(cx).map(|(_, node)| node)
    }

    /// Where the docked agents panel sits in the Code view.
    pub(super) fn agents_location(&self, cx: &App) -> Option<(DockPlacement, NodeId)> {
        let id = self.part_panel(Part::Agents, cx)?.panel_id(cx);
        self.locate(id, cx)
    }

    /// Whether the agents panel takes the whole Code view now.
    pub(super) fn agents_maximized(&self, cx: &App) -> bool {
        let zoomed = self.views.code().dock.read(cx).zoomed_group();
        zoomed.is_some() && zoomed == self.agents_node(cx)
    }

    /// [`Self::agents_maximized`], or that it does once it is back in its
    /// dock: what the layout file keeps.
    pub(super) fn agents_kept_maximized(&self, cx: &App) -> bool {
        self.code.agents_maximized || self.agents_maximized(cx)
    }

    /// A restored layout's agents panel, as [`Self::agents_kept_maximized`]
    /// was when it was saved.
    pub(super) fn restore_agents_maximized(&mut self, maximized: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.code.agents_maximized = maximized && !self.maximize_agents(window, cx);
    }

    /// Give the docked agents panel the whole Code view. Whether it has it.
    fn maximize_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((panel, node)) = self.part_panel(Part::Agents, cx).zip(self.agents_node(cx)) else {
            return false;
        };
        self.views.code().dock.clone().update(cx, |dock, cx| {
            dock.select_panel(panel.panel_id(cx), window, cx);
            dock.set_zoomed_in(node, window, cx);
            dock.zoomed_group() == Some(node)
        })
    }

    /// Give a maximized agents panel its size back. Whether it was.
    pub(super) fn restore_agents_size(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let maximized = self.agents_maximized(cx);
        if maximized {
            self.views.code().dock.clone().update(cx, |dock, cx| dock.set_zoomed_out(window, cx));
            self.schedule_save(window, cx);
            cx.notify();
        }
        maximized
    }

    /// The agents panel takes the whole Code view, from wherever it is, or
    /// goes back to its size (in a narrow window: over the editor).
    pub(crate) fn toggle_agents_maximized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        if self.restore_agents_size(window, cx) {
            self.slide_agents_over(window, cx);
        } else if self.part_panel(Part::Agents, cx).is_some() {
            self.maximize_agents(window, cx);
        } else {
            self.code.agents_maximized = true;
            self.reveal_agents_panel(window, cx);
        }
        if let Some(focus) = self.code_part_focus(false, cx) {
            focus.focus(window, cx);
        }
        self.schedule_save(window, cx);
        cx.notify();
    }

    /// Ctrl B. Hidden, the sidebar leaves a strip of its tabs.
    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        // Under a maximized agents panel the docked sidebar is out of sight:
        // it comes back into it.
        if self.code.rail_sidebar.is_none() && self.restore_agents_size(window, cx) && self.code_layout.sidebar {
            return;
        }
        // A narrow window: Ctrl B opens and closes the sidebar over the
        // editor, or sends a pinned one back to its rail.
        if self.code_layout.sidebar && Fit::of(window).sidebar_rail {
            if self.code.pinned_sidebar {
                self.code.pinned_sidebar = false;
                cx.notify();
            } else if self.code.rail_sidebar.is_some() {
                let tab = self.rail_tab(cx);
                self.toggle_sidebar_over(tab, window, cx);
            }
            return;
        }
        let mut layout = self.code_layout;
        layout.sidebar = !layout.sidebar;
        if layout.sidebar {
            self.unstash(Part::Sidebar, window, cx);
        } else {
            self.stash(Part::Sidebar, window, cx);
        }
        self.save_code_layout(layout, cx);
    }

    /// Ctrl L. Under another tab of the editor area, the panel comes to the
    /// front first.
    pub(super) fn toggle_agents_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        if self.uncover_agents(window, cx) {
            return;
        }
        // A narrow window: Ctrl L slides the panel over the editor and back,
        // or sends a pinned one back to its rail.
        if self.code_layout.agents_panel && !self.code_layout.agents_center && Fit::of(window).agents_rail {
            if self.agents_maximized(cx) {
                self.code.pinned_agents = false;
                self.rail(Part::Agents, true, false, window, cx);
                cx.notify();
            } else if self.code.pinned_agents {
                self.code.pinned_agents = false;
                cx.notify();
            } else if self.code.rail_agents.is_some() {
                self.toggle_agents_over(window, cx);
            }
            return;
        }
        if self.code_layout.agents_panel {
            self.hide_agents_panel(window, cx);
        } else {
            self.unstash(Part::Agents, window, cx);
            self.save_code_layout(CodeLayout { agents_panel: true, ..self.code_layout }, cx);
        }
    }

    /// Put the docked agents panel away, to come back as it was.
    pub(super) fn hide_agents_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stash(Part::Agents, window, cx);
        self.save_code_layout(CodeLayout { agents_panel: false, ..self.code_layout }, cx);
    }

    // Narrow windows (`crate::narrow`).

    /// Rail or dock the sidebar and the agents panel for the window's width
    /// now. Drawing calls it every frame; it acts once the width (or the
    /// view) asks for a change. A part goes to its rail in any view (out of
    /// the Code view's dock), and back to the dock in the Code view only.
    pub(super) fn fit_width(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blank {
            return;
        }
        let fit = Fit::of(window);
        let layout = self.code_layout;
        let sidebar = fit.sidebar_rail && layout.sidebar && !self.code.pinned_sidebar;
        let agents = self.agents_rails(window) && layout.agents_panel && !self.agents_maximized(cx);
        let in_code = self.dock_area == self.views.code().dock;
        let sidebar_moves = sidebar != self.code.rail_sidebar.is_some() && (sidebar || in_code);
        let agents_moves = agents != self.code.rail_agents.is_some() && (agents || in_code);
        let first = !self.code.fitted && in_code;
        let stale = self.code.stale && in_code;
        if sidebar_moves || agents_moves || first || stale {
            cx.defer_in(window, move |this, window, cx| {
                let in_code = this.dock_area == this.views.code().dock;
                let first = !this.code.fitted && in_code;
                if in_code {
                    this.code.fitted = true;
                }
                // Settings › Layout changed elsewhere: first in line with it.
                if in_code && this.code.stale {
                    this.code.stale = false;
                    this.reconcile_code_layout(window, cx);
                }
                if sidebar || in_code {
                    this.rail(Part::Sidebar, sidebar, first, window, cx);
                }
                if agents || in_code {
                    this.rail(Part::Agents, agents, first, window, cx);
                }
                cx.notify();
            });
        }
    }

    /// `part` out of the Code view's dock to its rail (`on`), or back. On
    /// the `first` fit, a part Settings › Layout shows but the dock lacks
    /// is made anew.
    fn rail(&mut self, part: Part, on: bool, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        let railed = match part {
            Part::Sidebar => self.code.rail_sidebar.is_some(),
            Part::Agents => self.code.rail_agents.is_some(),
        };
        let shown = match part {
            Part::Sidebar => self.code_layout.sidebar,
            Part::Agents => self.code_layout.agents_panel,
        };
        if on && !railed {
            let panel = match self.take_out(part, window, cx) {
                Some(panel) => panel,
                None if first && shown => match part {
                    Part::Sidebar => self.new_sidebar(window, cx),
                    Part::Agents => match self.new_agents_panel(window, cx) {
                        Some(panel) => panel,
                        None => return,
                    },
                },
                None => return,
            };
            match part {
                Part::Sidebar => self.code.rail_sidebar = Some(panel),
                Part::Agents => self.code.rail_agents = Some(panel),
            }
            self.layout_changed(window, cx);
        } else if !on && railed {
            if self.code.over.is_some_and(|(over, _)| over == Self::over_of(part)) {
                self.code.over = None;
            }
            self.unstash(part, window, cx);
        } else if !on && first && shown && self.part_panel(part, cx).is_none() {
            self.unstash(part, window, cx);
        }
    }

    fn over_of(part: Part) -> Over {
        match part {
            Part::Sidebar => Over::Sidebar,
            Part::Agents => Over::Agents,
        }
    }

    /// The rail's lit tab.
    fn rail_tab(&self, _: &App) -> SidebarTab {
        self.code.tab
    }

    /// A rail's tab: the sidebar over the editor on `tab`, or (open on it
    /// already) closed again.
    pub(crate) fn toggle_sidebar_over(&mut self, tab: SidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.code.rail_sidebar.clone() else { return };
        let open = self.code.over.is_some_and(|(over, _)| over == Over::Sidebar);
        if open && self.code.tab == tab {
            self.close_over(window, cx);
            return;
        }
        self.code.tab = tab;
        self.code.over = Some((Over::Sidebar, self.views.current()));
        self.code.over_file = self.active_file().map(|file| file.read(cx).path().to_path_buf());
        if let Ok(sidebar) = panel.view().downcast::<SidebarPanel>() {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.set_collapsed(false, cx);
                sidebar.show_tab(tab, window, cx);
            });
        }
        cx.notify();
    }

    /// The rail's bot: the agents panel slides over the editor, or away.
    pub(crate) fn toggle_agents_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.code.rail_agents.clone() else {
            self.reveal_agents_panel(window, cx);
            return;
        };
        if self.code.over.is_some_and(|(over, _)| over == Over::Agents) {
            self.close_over(window, cx);
            return;
        }
        // It went to its rail maximized: so it comes back.
        if self.code.agents_maximized {
            self.reveal_agents_panel(window, cx);
            panel.focus_handle(cx).focus(window, cx);
            return;
        }
        self.code.over = Some((Over::Agents, self.views.current()));
        panel.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The rail's Ask AI: the panel over the editor, its chat box focused.
    pub(crate) fn ask_from_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.code.over.is_some_and(|(over, _)| over == Over::Agents) {
            self.toggle_agents_over(window, cx);
        }
        if crate::panes::agents_panel::shown_task(cx).is_none() {
            crate::panes::agents_panel::new_task_with(Vec::new(), window, cx);
        }
    }

    /// Close what is open over the editor, focus back on the file in front.
    pub(crate) fn close_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.code.over.take().is_some() {
            if let Some(file) = self.active_file() {
                file.read(cx).focus_handle(cx).focus(window, cx);
            }
            cx.notify();
        }
    }

    /// The rail's panel button: the sidebar docked beside the editor
    /// however narrow the window (Ctrl B sends it back).
    pub(crate) fn pin_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code.pinned_sidebar = true;
        self.rail(Part::Sidebar, false, false, window, cx);
        cx.notify();
    }

    /// The agents panel's pin: docked however narrow the window, or back to
    /// sliding over from its rail.
    pub(crate) fn pin_agents_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        self.code.pinned_agents = !self.code.pinned_agents;
        if self.code.pinned_agents {
            self.rail(Part::Agents, false, false, window, cx);
            if let Some(panel) = self.part_panel(Part::Agents, cx) {
                panel.focus_handle(cx).focus(window, cx);
            }
        } else if Fit::of(window).agents_rail {
            self.rail(Part::Agents, true, false, window, cx);
        }
        cx.notify();
    }

    pub(super) fn sidebar_railed(&self) -> bool {
        self.code.rail_sidebar.is_some()
    }

    pub(super) fn agents_railed(&self) -> bool {
        self.code.rail_agents.is_some()
    }

    /// The railed sidebar over the editor on its tab (left open if it is).
    pub(super) fn open_sidebar_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.code.over.is_some_and(|(over, _)| over == Over::Sidebar) {
            let tab = self.code.tab;
            self.toggle_sidebar_over(tab, window, cx);
        }
    }

    /// The Code view's sidebar on `tab`, brought into sight: the railed one
    /// opened over the editor, a hidden one shown again (as Ctrl B does), a
    /// closed one made anew. Never a second sidebar beside the first.
    pub(super) fn reveal_sidebar(&mut self, tab: SidebarTab, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<SidebarPanel>> {
        self.enter_code(window, cx);
        self.restore_agents_size(window, cx);
        if self.code.rail_sidebar.is_none() {
            if !self.code_layout.sidebar {
                self.toggle_sidebar(window, cx);
            } else if self.part_panel(Part::Sidebar, cx).is_none() {
                self.unstash(Part::Sidebar, window, cx);
            }
            // A narrow window: the sidebar slides over the editor from its rail.
            if Fit::of(window).sidebar_rail && !self.code.pinned_sidebar {
                self.rail(Part::Sidebar, true, false, window, cx);
            }
        }
        let open = self.code.over.is_some_and(|(over, _)| over == Over::Sidebar);
        if self.code.rail_sidebar.is_some() && !(open && self.code.tab == tab) {
            self.toggle_sidebar_over(tab, window, cx);
        }
        let panel = self.code.rail_sidebar.clone().or_else(|| self.part_panel(Part::Sidebar, cx))?;
        panel.view().downcast::<SidebarPanel>().ok()
    }

    /// The focus of the sidebar (`sidebar`) or of the agents panel, docked
    /// or railed.
    pub(super) fn code_part_focus(&self, sidebar: bool, cx: &App) -> Option<FocusHandle> {
        let (part, railed) = if sidebar { (Part::Sidebar, &self.code.rail_sidebar) } else { (Part::Agents, &self.code.rail_agents) };
        railed.clone().or_else(|| self.part_panel(part, cx)).map(|panel| panel.focus_handle(cx))
    }

    /// Whether the agents panel is in sight: docked (and in front, among the
    /// tabs of the editor area), or sliding over.
    pub(crate) fn agents_panel_in_sight(&self, cx: &App) -> bool {
        self.code_layout.agents_panel
            && match self.code.rail_agents {
                Some(_) => self.code.over.is_some_and(|(over, _)| over == Over::Agents),
                None => !self.agents_covered(cx),
            }
    }

    /// How much of the window's right edge the agents panel takes in the
    /// Code view: its rail and the panel sliding over the editor, or the
    /// panel docked on the right. What floats over the editor (the "needs
    /// you" notice) keeps clear of it.
    pub(crate) fn agents_right_extent(&self, cx: &App) -> Pixels {
        if self.views.current() != ViewKind::Code {
            return px(0.);
        }
        if !self.code_layout.agents_panel {
            return if self.blank || self.code_layout.agents_place() == DockPlacement::Left { px(0.) } else { narrow::RAIL_WIDTH + px(1.) };
        }
        if self.code.rail_agents.is_some() {
            let sliding = self.code.over.is_some_and(|(over, opened_in)| over == Over::Agents && opened_in == ViewKind::Code);
            return narrow::RAIL_WIDTH + px(1.) + if sliding { narrow::AGENTS_OVER_WIDTH } else { px(0.) };
        }
        if self.agents_maximized(cx) {
            return px(0.);
        }
        let dock = self.dock_area.read(cx);
        match dock.dock_size(DockPlacement::Right) {
            Some(size) if self.code_layout.agents_place() == DockPlacement::Right && dock.is_dock_open(DockPlacement::Right) => size,
            _ => px(0.),
        }
    }

    /// What a narrow window draws around and over the view: the rails at
    /// its edges and the pane open over the editor. Also tells the agents
    /// panel's header whether to show its pin.
    pub(super) fn narrow_layers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> NarrowLayers {
        let t = tokens(cx);
        let view = self.views.current();
        let fit = Fit::of(window);
        // What opened over the editor stays with its view, and the sidebar
        // closes once a file opens from it.
        let file = self.active_file().map(|file| file.read(cx).path().to_path_buf());
        let over = match self.code.over {
            Some((over, opened_in)) if opened_in == view => Some(over),
            _ => None,
        };
        let over = match over {
            Some(Over::Sidebar) if file != self.code.over_file || self.code.rail_sidebar.is_none() => None,
            Some(Over::Agents) if self.code.rail_agents.is_none() => None,
            over => over,
        };
        if over.is_none() {
            self.code.over = None;
        }
        let maximized = self.agents_maximized(cx);
        let place = self.code_layout.agents_place();
        cx.set_global(narrow::AgentsPin {
            sliding: over == Some(Over::Agents),
            pinned: self.code.pinned_agents && fit.agents_rail && place != DockPlacement::Center && !maximized,
            maximized,
            place: Some(place),
            group: (!maximized).then(|| self.agents_node(cx)).flatten(),
        });
        let left = (view == ViewKind::Code && self.code.rail_sidebar.is_some())
            .then(|| narrow::left_rail(self.code.tab, over == Some(Over::Sidebar), &t).into_any_element());
        let root = self.root(cx);
        let right = (!self.blank
            && matches!(view, ViewKind::Code | ViewKind::Agents)
            && self.agents_rails(window)
            && self.code_layout.agents_panel
            && !(maximized && view == ViewKind::Code))
            .then(|| narrow::agents_rail(&root, over == Some(Over::Agents), cx).into_any_element());
        // The agents panel hidden (its edge dragged shut, Settings › Layout,
        // the shortcut) keeps its rail on its side, as the hidden sidebar
        // keeps its strip: the bot brings it back. Never with the narrow
        // rail: that one shows only while the panel is shown.
        let hidden = (!self.blank && view == ViewKind::Code && !self.code_layout.agents_panel)
            .then(|| narrow::agents_rail(&root, false, cx).into_any_element());
        let (left, right) = if place == DockPlacement::Left { (left.or(hidden), right) } else { (left, right.or(hidden)) };
        let pane = match over {
            Some(Over::Sidebar) => self.code.rail_sidebar.as_ref().map(|panel| narrow::sidebar_over(panel.view(), &t)),
            Some(Over::Agents) => self.code.rail_agents.as_ref().map(|panel| narrow::agents_over(panel.view(), &t)),
            None => None,
        };
        let over = pane.map(|pane| {
            pane.id("narrow-over")
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.close_over(window, cx);
                    }
                }))
                .into_any_element()
        });
        NarrowLayers { left, right, over }
    }
}

/// [`Workspace::narrow_layers`]: the rails beside the view and what is open
/// over it.
pub(super) struct NarrowLayers {
    pub(super) left: Option<AnyElement>,
    pub(super) right: Option<AnyElement>,
    pub(super) over: Option<AnyElement>,
}

impl Workspace {
    /// Ctrl J. Shown again with nothing in it, it opens a terminal,
    /// Problems and Output.
    pub(super) fn toggle_bottom_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        // As Ctrl B does under a maximized agents panel.
        if self.restore_agents_size(window, cx) && self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom) {
            return;
        }
        let mut layout = self.code_layout;
        layout.bottom_panel = !self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom);
        if layout.bottom_panel && !self.dock_area.read(cx).has_dock(DockPlacement::Bottom) {
            let bottom = self.new_bottom_panel(window, cx);
            let size = default_size(DockPlacement::Bottom, self.dock_area.read(cx).arrangement(), Holds::default(), window, cx);
            self.dock_area.update(cx, |dock, cx| {
                dock.set_dock(DockPlacement::Bottom, bottom, window, cx);
                dock.set_dock_size(DockPlacement::Bottom, size, window, cx);
                dock.set_dock_collapsible(DockPlacement::Bottom, true, window, cx);
            });
        } else {
            self.dock_area.update(cx, |dock, cx| {
                if dock.is_dock_open(DockPlacement::Bottom) != layout.bottom_panel {
                    dock.toggle_dock(DockPlacement::Bottom, window, cx);
                }
                if !layout.bottom_panel {
                    let mut arrangement = dock.arrangement();
                    arrangement.bottom_maximized = false;
                    dock.set_arrangement(arrangement, cx);
                }
            });
        }
        if layout.bottom_panel
            && let Some(terminal) = self.active_terminal.as_ref().and_then(WeakEntity::upgrade)
        {
            terminal.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.save_code_layout(layout, cx);
    }

    pub(super) fn toggle_status_bar(&mut self, cx: &mut Context<Self>) {
        let mut layout = self.code_layout;
        layout.status_bar = !layout.status_bar;
        self.save_code_layout(layout, cx);
    }

    /// The bottom panel below the editor, or right of it.
    pub(super) fn set_bottom_right(&mut self, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let mut layout = self.code_layout;
        if layout.bottom_right == right {
            return;
        }
        layout.bottom_right = right;
        self.dock_area.update(cx, |dock, cx| {
            let arrangement = DockArrangement { bottom_beside: right, bottom_maximized: false, ..dock.arrangement() };
            dock.set_arrangement(arrangement, cx);
            let size = default_size(DockPlacement::Bottom, arrangement, Holds::default(), window, cx);
            dock.set_dock_size(DockPlacement::Bottom, size, window, cx);
        });
        self.save_code_layout(layout, cx);
    }

    /// The agents panel right of the editor, left of it beside the sidebar,
    /// or in the editor area.
    pub(crate) fn set_agents_place(&mut self, place: DockPlacement, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        if self.code_layout.agents_place() == place {
            return;
        }
        self.note_agents_place(place);
        // Only a panel at a side has a rail.
        if place == DockPlacement::Center {
            self.rail(Part::Agents, false, false, window, cx);
        }
        self.move_agents_panel(window, cx);
        if self.code_layout.agents_panel && !self.agents_maximized(cx) {
            self.slide_agents_over(window, cx);
        }
        self.save_code_layout(self.code_layout, cx);
    }

    fn note_agents_place(&mut self, place: DockPlacement) {
        self.code_layout.agents_left = place == DockPlacement::Left;
        self.code_layout.agents_center = place == DockPlacement::Center;
    }

    /// The agents panel dropped at `target` in the editor area, dragged there
    /// from its side dock. False when `panel` isn't it.
    pub(crate) fn drop_agents_panel(&mut self, panel: PanelId, target: InsertTarget, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.code_layout.agents_center || self.part_panel(Part::Agents, cx).is_none_or(|agents| agents.panel_id(cx) != panel) {
            return false;
        }
        if let Some(panel) = self.take_out(Part::Agents, window, cx) {
            self.note_agents_place(DockPlacement::Center);
            self.place_in_centre(panel, Some(target), window, cx);
            self.save_code_layout(self.code_layout, cx);
        }
        true
    }

    /// The agents panel dropped at the left or right side: moved there as its
    /// header's Move button does.
    pub(crate) fn drop_agents_at_side(&mut self, panel: PanelId, side: DockPlacement, window: &mut Window, cx: &mut Context<Self>) {
        if self.part_panel(Part::Agents, cx).is_some_and(|agents| agents.panel_id(cx) == panel) {
            self.set_agents_place(side, window, cx);
        }
    }

    /// The sides the agents panel can be dropped at, over the Code view while
    /// it is dragged.
    pub(super) fn agents_side_drops(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        let from = skin::agents_dragged_from(cx)?;
        if self.views.current() != ViewKind::Code || self.agents_node(cx) != Some(from) {
            return None;
        }
        let place = self.code_layout.agents_place();
        let area = self.views.code().dock.read(cx);
        let docks = [DockPlacement::Left, DockPlacement::Right]
            .map(|side| area.dock_size(side).filter(|_| area.has_dock(side) && area.is_dock_open(side)));
        // As wide as it is, or was when it last sat at a side.
        let state = area.dump(cx);
        let width = [&state.left_dock, &state.right_dock]
            .into_iter()
            .zip(docks)
            .find_map(|(dock, total)| pane_width(dock.as_ref()?.panel(), AGENTS_PANEL, total?))
            .or_else(|| self.dock_fit.hidden.agents.map(|share| window.viewport_size().width * share))
            .unwrap_or_else(|| default_size(DockPlacement::Right, area.arrangement(), AGENTS_ALONE, window, cx));
        let rail = if self.sidebar_railed() { narrow::RAIL_WIDTH + px(1.) } else { px(0.) };
        Some(skin::agents_sides(place, rail, docks, width, &self.weak, cx))
    }

    /// The docked agents panel to where Settings › Layout has it.
    fn move_agents_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.code_layout.agents_place();
        let Some(panel) = self.part_panel(Part::Agents, cx) else {
            return;
        };
        let id = panel.panel_id(cx);
        if self.locate(id, cx).is_none_or(|(placement, _)| placement == place) {
            return;
        }
        self.take_out(Part::Agents, window, cx);
        self.place(Part::Agents, panel, window, cx);
    }

    /// The bottom panel takes the editor's height, or gives it back.
    pub(crate) fn toggle_bottom_maximized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_agents_size(window, cx);
        self.dock_area.update(cx, |dock, cx| {
            let mut arrangement = dock.arrangement();
            arrangement.bottom_maximized = !arrangement.bottom_maximized && dock.is_dock_open(DockPlacement::Bottom);
            dock.set_arrangement(arrangement, cx);
        });
    }

    /// Close each of `panels`, each asking first as its ✕ would. While one
    /// asks, the rest wait for its answer: the next question would cancel it.
    pub(crate) fn close_panels(&mut self, panels: Vec<PanelId>, window: &mut Window, cx: &mut Context<Self>) {
        let mut panels = panels.into_iter();
        while let Some(panel) = panels.next() {
            self.close_panel(panel, window, cx);
            let asked = self.views.find(|slot| slot.dock.read(cx).panel(panel).is_some()).is_some();
            if let Some(answered) = asked.then(|| crate::chrome::confirm::Confirm::answered(window, cx)).flatten() {
                let rest: Vec<PanelId> = panels.collect();
                cx.spawn_in(window, async move |this, cx| {
                    answered.await;
                    let _ = this.update_in(cx, |this, window, cx| this.close_panels(rest, window, cx));
                })
                .detach();
                return;
            }
        }
    }

    /// A file tab closed: the ⋯ menu offers it again.
    pub(super) fn note_closed(&mut self, panel: &Arc<dyn BasePanelView>, cx: &App) {
        let Ok(file) = panel.view().downcast::<FilePanel>() else {
            return;
        };
        let path = file.read(cx).path().to_path_buf();
        self.code.closed.retain(|(closed, _)| *closed != path);
        self.code.closed.push_front((path, Instant::now()));
        self.code.closed.truncate(CLOSED_KEPT);
    }

    /// The file tabs closed lately and still not open, newest first.
    pub(crate) fn recently_closed(&self, cx: &App) -> Vec<(PathBuf, Instant)> {
        self.code.closed.iter().filter(|(path, _)| self.open_file_panel(path, cx).is_none()).cloned().collect()
    }

    /// The files opened lately, newest first, with their paths under the
    /// project.
    pub(crate) fn recent_files(&self, count: usize, cx: &App) -> Vec<(PathBuf, PathBuf)> {
        let root = self.root(cx);
        self.recent
            .iter()
            .filter(|path| path.is_file())
            .take(count)
            .map(|path| (path.clone(), path.strip_prefix(&root).map_or_else(|_| path.clone(), Path::to_path_buf)))
            .collect()
    }

    /// Whether `panel` is an editor tab with others in its group, which a
    /// split takes out into a group of its own.
    fn splits_off(&self, panel: PanelId, cx: &App) -> bool {
        use gpui_kit::component::dock::PaneRef;
        let dock = self.dock_area.read(cx);
        let Some(tree) = dock.layout(DockPlacement::Center) else {
            return false;
        };
        tree.find_panel_node(panel)
            .and_then(|node| tree.find_node(node))
            .is_some_and(|node| matches!(node.kind(), PaneRef::Tabs { panels, .. } if panels.len() > 1))
    }

    /// The file pane `panel` is, if it is one.
    fn file_tab(&self, panel: PanelId, cx: &App) -> Option<Entity<FilePanel>> {
        self.panels_of::<FilePanel>(cx).into_iter().find(|file| PanelId::from(file.entity_id()) == panel)
    }

    /// Whether Split can act on editor tab `panel`: a file opens again
    /// beside its group, another pane with others in its group splits off.
    pub(super) fn can_split(&self, panel: PanelId, cx: &App) -> bool {
        self.file_tab(panel, cx).is_some() || self.splits_off(panel, cx)
    }

    /// Split `panel` to `side`. A file stays where it is and a second view
    /// of it opens beside its group, focused ("Code tab · panes", Split: the
    /// group keeps its tab); edits, saves and the unsaved dot stay in step
    /// between the two. Another pane moves off its group when it has others
    /// there.
    pub(crate) fn split_tab(&mut self, panel: PanelId, side: Placement, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, node)) = self.locate(panel, cx) else {
            return;
        };
        let target = InsertTarget::Split { node, placement: side, size: None };
        if let Some(source) = self.file_tab(panel, cx) {
            let view = cx.new(|cx| FilePanel::new_view_of(&source, window, cx));
            self.add_panel(panel_handle(view), DockPlacement::Center, Some(target), window, cx);
            return;
        }
        if self.splits_off(panel, cx) {
            self.dock_area.update(cx, |dock, cx| dock.move_panel(panel, target, window, cx));
            self.focus_panel(panel, window, cx);
        }
    }

    /// Every editor group's tabs into group `into`.
    pub(crate) fn join_splits(&mut self, into: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        let others: Vec<PanelId> = self
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .map(|tree| tree.panels().filter(|panel| tree.find_panel_node(*panel) != Some(into)).collect())
            .unwrap_or_default();
        self.dock_area.update(cx, |dock, cx| {
            for panel in others {
                dock.move_panel(panel, InsertTarget::Tabs { node: into, ix: None, activate: false }, window, cx);
            }
        });
    }

    /// What `agent` of the task `session` changed, in the Changes pane.
    pub(crate) fn show_agent_changes(
        &mut self,
        session: Entity<AgentSession>,
        agent: Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worker = session.read(cx).subagents().iter().any(|sub| sub.id == agent);
        let who = if worker { crate::changes::Who::Worker(agent) } else { crate::changes::Who::Lead };
        self.open_agent_changes(session, who, crate::changes::Span::Session, window, cx);
    }

    /// The task's chat right of editor group `beside`.
    pub(crate) fn open_chat_in_split(
        &mut self,
        session: Entity<AgentSession>,
        beside: NodeId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = crate::panes::agents_panel::task_panel(session, window, cx);
        self.add_panel(
            panel,
            DockPlacement::Center,
            Some(InsertTarget::Split { node: beside, placement: Placement::Right, size: None }),
            window,
            cx,
        );
    }

    /// Pop a `/btw` side thread out into a `TaskPanel` split beside the center
    /// workspace (or in the center dock when no group is open yet).
    pub(crate) fn open_btw_in_split(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let target = self
            .active_file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|file| self.locate(PanelId::from(file.entity_id()), cx))
            .filter(|(placement, _)| *placement == DockPlacement::Center)
            .map(|(_, node)| InsertTarget::Split { node, placement: Placement::Right, size: None });
        let panel = crate::panes::agents_panel::task_panel(session, window, cx);
        self.add_panel(panel, DockPlacement::Center, target, window, cx);
    }

    /// Dock a popped-out `/btw` `TaskPanel` back into the Agents panel.
    pub(crate) fn dock_btw_panel(&mut self, panel_id: PanelId, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.dock_area.update(cx, |dock, cx| dock.remove_panel_id(panel_id, window, cx));
        crate::panes::agents_panel::open_task(session, window, cx);
    }

    /// A terminal right of the group holding `beside`.
    pub(crate) fn terminal_in_split(&mut self, beside: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        self.split_beside(Some(beside), Placement::Right, window, cx);
    }

    /// Ask AI about `path`: a new task with the file as its subject.
    pub(crate) fn ask_about_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let shown = path.strip_prefix(&root).unwrap_or(path).to_string_lossy().replace('\\', "/");
        self.ask_agent(format!("Explain `{shown}`: what it does and how it fits into the project."), window, cx);
    }

    /// A new file in the Files tab, which shows first.
    pub(crate) fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        self.pin_files(&root, window, cx);
        window.dispatch_action(Box::new(crate::panes::explorer::NewFile), cx);
    }

    /// A terminal in the bottom panel, which shows.
    pub(crate) fn new_terminal_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_terminal(window, cx);
    }

    /// A terminal running `shell`.
    pub(crate) fn new_terminal_with(&mut self, shell: Shell, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_cwd(cx);
        let terminal = cx.new(|cx| TerminalPanel::with_shell(self.deps(), cwd, shell, window, cx));
        let target = self.new_terminal_target(cx);
        self.active_terminal = Some(terminal.downgrade());
        self.add_panel(panel_handle(terminal), DockPlacement::Bottom, target, window, cx);
    }

    /// A new terminal that runs `command` (the bottom panel's "Run again").
    pub(crate) fn run_in_new_terminal(&mut self, command: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.root(cx);
        let terminal = self.new_terminal_in(cwd, window, cx);
        terminal.update(cx, |terminal, cx| terminal.type_line(&command, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    /// Run `check` in a child process with a `DOVE_HOME` of its own (a
    /// workspace reads and writes dove's data), given a project folder.
    /// `name` is the calling test's.
    fn with_a_project(name: &str, check: impl FnOnce(PathBuf)) {
        const CHILD: &str = "DOVE_CODE_LAYOUT_TEST_CHILD";
        if let Some(home) = std::env::var_os(CHILD) {
            let root = PathBuf::from(home).join("project");
            std::fs::create_dir_all(&root).unwrap();
            check(root);
            return;
        }
        let home = std::env::temp_dir().join(format!("dove-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("workspace::code_layout::tests::{name}"), "--nocapture"])
            .env(CHILD, &home)
            .env(dove_home::OVERRIDE, &home)
            // Sign-ins keep their key in a file under `home`, never the OS
            // keyring.
            .env("DOVE_AUTOMATION", "1")
            .status()
            .unwrap();
        let _ = std::fs::remove_dir_all(&home);
        assert!(status.success(), "the child test failed");
    }

    const WINDOW: Size<Pixels> = Size { width: px(1440.), height: px(900.) };

    fn app() -> gpui_test::TestAppContext {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
        });
        cx
    }

    fn open(root: &Path, cx: &gpui_test::TestAppContext) -> WindowHandle<Workspace> {
        let bounds = Bounds { origin: Point::default(), size: WINDOW };
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..WindowOptions::default() };
        let window = cx.update(|cx| {
            cx.open_window(options, |window, cx| cx.new(|cx| Workspace::new(root.to_path_buf(), window, cx)))
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        window
    }

    fn on<R>(
        window: WindowHandle<Workspace>,
        cx: &gpui_test::TestAppContext,
        run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        let result = cx.update(|cx| window.update(cx, run).unwrap());
        cx.run_until_parked();
        result
    }

    /// A dock's width, rounded; none when there is no such dock.
    fn width(window: WindowHandle<Workspace>, placement: DockPlacement, cx: &gpui_test::TestAppContext) -> Option<i32> {
        on(window, cx, |workspace, _, cx| {
            let dock = workspace.views.code().dock.read(cx);
            dock.dock_size(placement).filter(|_| dock.has_dock(placement)).map(|size| f32::from(size).round() as i32)
        })
    }

    /// As dragging the dock's edge leaves it.
    fn drag(window: WindowHandle<Workspace>, placement: DockPlacement, size: Pixels, cx: &gpui_test::TestAppContext) {
        on(window, cx, |workspace, window, cx| {
            workspace.views.code().dock.clone().update(cx, |dock, cx| dock.set_dock_size(placement, size, window, cx));
        });
    }

    /// Drag the edge of a side dock with the mouse, `by` toward the editor.
    fn pull_edge(window: WindowHandle<Workspace>, placement: DockPlacement, by: Pixels, cx: &gpui_test::TestAppContext) {
        let size = px(width(window, placement, cx).expect("the dock is there") as f32);
        let at = |size: Pixels| {
            let x = if placement == DockPlacement::Left { size } else { WINDOW.width - size };
            point(x, WINDOW.height / 2.)
        };
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), cx);
        // The grab band is the dock's outermost pixels.
        cx.simulate_mouse_down(at(size - px(2.)), MouseButton::Left, Modifiers::default());
        // The first move starts the drag, the next ones size the dock.
        for share in [0.5, 1., 1.] {
            cx.simulate_mouse_move(at(size + by * share), Some(MouseButton::Left), Modifiers::default());
        }
        cx.simulate_mouse_up(at(size + by), MouseButton::Left, Modifiers::default());
    }

    /// A dock that moved to the other side or was hidden leaves its room to
    /// the one still there.
    #[test]
    fn a_dock_that_is_gone_takes_no_room_from_a_drag() {
        with_a_project("a_dock_that_is_gone_takes_no_room_from_a_drag", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Right, px(600.), &cx);
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Left, window, cx));
            assert_eq!(width(window, DockPlacement::Left, &cx), Some(865), "the sidebar's 265 and the panel's 600");
            pull_edge(window, DockPlacement::Left, px(100.), &cx);
            assert_eq!(width(window, DockPlacement::Left, &cx), Some(965), "the agents panel left the right side");

            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Right, window, cx));
            drag(window, DockPlacement::Left, px(265.), &cx);
            pull_edge(window, DockPlacement::Right, px(1000.), &cx);
            let widest = 1440 - 265 - 240;
            assert_eq!(width(window, DockPlacement::Right, &cx), Some(widest), "the sidebar and the editor keep their room");
            on(window, &cx, |workspace, window, cx| workspace.toggle_sidebar(window, cx));
            pull_edge(window, DockPlacement::Right, px(100.), &cx);
            assert_eq!(width(window, DockPlacement::Right, &cx), Some(widest + 100), "the sidebar is hidden");
        });
    }

    #[test]
    fn a_hidden_panel_comes_back_as_wide_as_it_was() {
        with_a_project("a_hidden_panel_comes_back_as_wide_as_it_was", |root| {
            let cx = app();
            let window = open(&root, &cx);
            // At their default widths they come back at them.
            for (placement, default) in [(DockPlacement::Right, 345), (DockPlacement::Left, 265)] {
                assert_eq!(width(window, placement, &cx), Some(default));
                let toggle = move |workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| match placement {
                    DockPlacement::Right => workspace.toggle_agents_panel(window, cx),
                    _ => workspace.toggle_sidebar(window, cx),
                };
                on(window, &cx, toggle);
                assert_eq!(width(window, placement, &cx), None);
                on(window, &cx, toggle);
                assert_eq!(width(window, placement, &cx), Some(default));

                drag(window, placement, px(500.), &cx);
                for _ in 0..2 {
                    on(window, &cx, toggle);
                    on(window, &cx, toggle);
                    assert_eq!(width(window, placement, &cx), Some(500), "{placement:?}");
                }
            }
        });
    }

    #[test]
    fn a_hidden_panels_width_outlives_a_restart() {
        with_a_project("a_hidden_panels_width_outlives_a_restart", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Right, px(500.), &cx);
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));

            let window = open(&root, &cx);
            assert_eq!(width(window, DockPlacement::Right, &cx), None, "still hidden");
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            assert_eq!(width(window, DockPlacement::Right, &cx), Some(500));
        });
    }

    /// Whether the agents panel takes the whole Code view.
    fn maximized(window: WindowHandle<Workspace>, cx: &gpui_test::TestAppContext) -> bool {
        on(window, cx, |workspace, _, cx| workspace.agents_maximized(cx))
    }

    #[test]
    fn a_maximized_agents_panel_stays_so_until_it_is_restored() {
        with_a_project("a_maximized_agents_panel_stays_so_until_it_is_restored", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Right, px(500.), &cx);
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
            assert!(maximized(window, &cx));

            // Hidden and shown again, and hidden over a restart.
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            assert!(!maximized(window, &cx), "the editor shows while it is hidden");
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            assert!(maximized(window, &cx));
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Left, window, cx));
            assert!(maximized(window, &cx), "on the other side too");
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Right, window, cx));
            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));
            let window = open(&root, &cx);
            assert!(maximized(window, &cx), "after a restart");
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));
            let window = open(&root, &cx);
            assert!(!maximized(window, &cx), "still hidden");
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            assert!(maximized(window, &cx));

            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
            assert!(!maximized(window, &cx));
            assert_eq!(width(window, DockPlacement::Right, &cx), Some(500), "the width it had");
            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));
            assert!(!maximized(open(&root, &cx), &cx), "nothing but the size changed since the last save");
        });
    }

    /// What you ask for under a maximized agents panel shows.
    #[test]
    fn a_maximized_agents_panel_gives_way_to_what_opens() {
        with_a_project("a_maximized_agents_panel_gives_way_to_what_opens", |root| {
            let (one, two) = (root.join("one.txt"), root.join("two.txt"));
            std::fs::write(&one, "one").unwrap();
            std::fs::write(&two, "two").unwrap();
            let cx = app();
            let window = open(&root, &cx);
            type Step = Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
            let (new, open_already) = (one.clone(), one);
            let steps: [(&str, Step); 8] = [
                ("a new file", Box::new(move |workspace, window, cx| workspace.open_file(new.clone(), window, cx))),
                ("a file open already", Box::new(move |workspace, window, cx| workspace.open_file(open_already.clone(), window, cx))),
                ("a file beside it", Box::new(move |workspace, window, cx| workspace.open_file_split(two.clone(), window, cx))),
                ("the sidebar", Box::new(|workspace, window, cx| workspace.toggle_sidebar(window, cx))),
                ("the bottom panel", Box::new(|workspace, window, cx| workspace.toggle_bottom_panel(window, cx))),
                (
                    "revealing the sidebar",
                    Box::new(|workspace, window, cx| {
                        workspace.reveal_sidebar(SidebarTab::Search, window, cx);
                    }),
                ),
                ("maximizing the bottom panel", Box::new(|workspace, window, cx| workspace.toggle_bottom_maximized(window, cx))),
                ("focusing the editor", Box::new(|workspace, window, cx| workspace.focus_area(keyboard::Area::Editor, window, cx))),
            ];
            for (what, step) in steps {
                on(window, &cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
                assert!(maximized(window, &cx), "{what}");
                on(window, &cx, step);
                assert!(!maximized(window, &cx), "{what}");
                on(window, &cx, |_, _, cx| assert!(!narrow::agents_maximized(cx), "{what}: pin updated"));
            }
            on(window, &cx, |workspace, _, cx| {
                assert!(workspace.code_layout.sidebar, "it was shown: the key brought it into sight");
                assert!(workspace.dock_area.read(cx).is_dock_open(DockPlacement::Bottom));
            });
        });
    }

    #[test]
    fn a_maximized_agents_panel_fills_a_narrow_window_too() {
        with_a_project("a_maximized_agents_panel_fills_a_narrow_window_too", |root| {
            let cx = app();
            let window = open(&root, &cx);
            cx.simulate_window_resize(window.into(), size(px(1000.), px(800.)));
            cx.run_until_parked();
            let over = |window: WindowHandle<Workspace>, cx: &gpui_test::TestAppContext| {
                on(window, cx, |workspace, _, _| (workspace.agents_railed(), workspace.code.over.is_some()))
            };
            assert_eq!(over(window, &cx), (true, false), "on its rail");
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_over(window, cx));
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
            assert!(maximized(window, &cx));
            // Ctrl L puts it on its rail and brings it back as it was.
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            assert_eq!(over(window, &cx), (true, false));
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
            assert!(maximized(window, &cx));
            // Restored, it slides over the editor again.
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
            assert!(!maximized(window, &cx));
            assert_eq!(over(window, &cx), (true, true));
        });
    }

    /// On the left the agents panel shares the sidebar's dock: hiding one
    /// leaves the other its width.
    #[test]
    fn panels_side_by_side_keep_a_width_each() {
        with_a_project("panels_side_by_side_keep_a_width_each", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Right, px(500.), &cx);
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Left, window, cx));
            assert_eq!(width(window, DockPlacement::Right, &cx), None);
            assert_eq!(width(window, DockPlacement::Left, &cx), Some(765), "the sidebar's 265 and the panel's 500");
            for _ in 0..2 {
                on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
                assert_eq!(width(window, DockPlacement::Left, &cx), Some(265));
                on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
                assert_eq!(width(window, DockPlacement::Left, &cx), Some(765));
                on(window, &cx, |workspace, window, cx| workspace.toggle_sidebar(window, cx));
                assert_eq!(width(window, DockPlacement::Left, &cx), Some(500));
                on(window, &cx, |workspace, window, cx| workspace.toggle_sidebar(window, cx));
                assert_eq!(width(window, DockPlacement::Left, &cx), Some(765));
            }
        });
    }

    /// The editor area's groups, their panes by file name ("chat" for the
    /// agents panel) and "*" on the one in front, with each group's width.
    fn centre(window: WindowHandle<Workspace>, cx: &gpui_test::TestAppContext) -> Vec<(String, i32)> {
        fn groups(state: &PanelState, width: f32, into: &mut Vec<(Vec<String>, i32)>) {
            match &state.info {
                PanelInfo::Stack { sizes, axis } => {
                    let total: f32 = sizes.iter().map(|size| f32::from(*size)).sum();
                    for (child, size) in state.children.iter().zip(sizes) {
                        groups(child, if *axis == 0 { width * f32::from(*size) / total } else { width }, into);
                    }
                }
                PanelInfo::Tabs { active_index } => {
                    let names = state.children.iter().enumerate().map(|(ix, pane)| {
                        let name = match &pane.info {
                            _ if pane.panel_name == AGENTS_PANEL => "chat".to_owned(),
                            PanelInfo::Panel(value) => {
                                let path = value.get("path").and_then(|path| path.as_str()).unwrap_or_default();
                                Path::new(path).file_stem().unwrap_or_default().to_string_lossy().into_owned()
                            }
                            _ => String::new(),
                        };
                        if ix == *active_index { format!("{name}*") } else { name }
                    });
                    into.push((names.collect(), width.round() as i32));
                }
                _ => {}
            }
        }
        on(window, cx, |workspace, _, cx| {
            let mut found = Vec::new();
            groups(&workspace.views.code().dock.read(cx).dump(cx).center, 1000., &mut found);
            found.into_iter().map(|(names, width)| (names.join(" "), width)).collect()
        })
    }

    /// A window with one.txt and two.txt open, the second in front, and the
    /// chat moved into the editor area.
    fn chat_in_the_editor_area(root: &Path, cx: &gpui_test::TestAppContext) -> WindowHandle<Workspace> {
        let window = open(root, cx);
        for name in ["one.txt", "two.txt"] {
            let path = root.join(name);
            std::fs::write(&path, name).unwrap();
            on(window, cx, |workspace, window, cx| workspace.open_file(path, window, cx));
        }
        // The start page goes: only the two files stay.
        on(window, cx, |workspace, window, cx| {
            let welcome: Vec<PanelId> =
                workspace.panels_of::<WelcomePanel>(cx).iter().map(|panel| PanelId::from(panel.entity_id())).collect();
            workspace.close_panels(welcome, window, cx);
        });
        on(window, cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Center, window, cx));
        window
    }

    #[test]
    fn the_chat_moves_into_the_editor_area_and_back() {
        with_a_project("the_chat_moves_into_the_editor_area_and_back", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Right, px(500.), &cx);
            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));
            let window = chat_in_the_editor_area(&root, &cx);
            assert_eq!(centre(window, &cx), [("one two chat*".into(), 1000)]);
            assert_eq!(width(window, DockPlacement::Right, &cx), None);

            // Hidden (by its key, or its tab's ✕) and shown, it takes its tab
            // again; under another tab, its key brings it to the front.
            let toggle =
                |workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| workspace.toggle_agents_panel(window, cx);
            on(window, &cx, toggle);
            assert_eq!(centre(window, &cx), [("one two*".into(), 1000)]);
            on(window, &cx, |workspace, window, cx| workspace.open_file(root.join("three.txt"), window, cx));
            on(window, &cx, toggle);
            assert_eq!(centre(window, &cx), [("one two chat* three".into(), 1000)]);
            on(window, &cx, |workspace, window, cx| workspace.open_file(root.join("one.txt"), window, cx));
            on(window, &cx, |workspace, _, cx| assert!(!workspace.agents_panel_in_sight(cx)));
            on(window, &cx, toggle);
            assert_eq!(centre(window, &cx), [("one two chat* three".into(), 1000)]);
            on(window, &cx, |workspace, window, cx| {
                let chat = workspace.part_panel(Part::Agents, cx).unwrap().panel_id(cx);
                workspace.close_panel(chat, window, cx);
                assert!(!workspace.code_layout.agents_panel);
            });
            on(window, &cx, toggle);
            assert_eq!(centre(window, &cx), [("one two chat* three".into(), 1000)]);

            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));
            let window = open(&root, &cx);
            assert_eq!(centre(window, &cx), [("one two chat* three".into(), 1000)], "after a restart");
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Right, window, cx));
            assert_eq!(width(window, DockPlacement::Right, &cx), Some(500), "the width it had there");
        });
    }

    #[test]
    fn the_chat_in_a_split_comes_back_to_it() {
        with_a_project("the_chat_in_a_split_comes_back_to_it", |root| {
            let cx = app();
            let window = chat_in_the_editor_area(&root, &cx);
            on(window, &cx, |workspace, window, cx| {
                let chat = workspace.part_panel(Part::Agents, cx).unwrap().panel_id(cx);
                workspace.split_tab(chat, Placement::Left, window, cx);
            });
            on(window, &cx, |workspace, window, cx| {
                let chat = workspace.part_panel(Part::Agents, cx).unwrap().panel_id(cx);
                workspace.dock_area.update(cx, |dock, cx| {
                    let (split, sizes) = split_above(dock.layout(DockPlacement::Center).unwrap().root(), chat).unwrap();
                    assert_eq!(sizes.len(), 2);
                    dock.set_split_sizes(split, vec![px(210.), px(630.)], window, cx);
                });
            });
            let split = centre(window, &cx);
            assert_eq!(split.iter().map(|(names, _)| names.as_str()).collect::<Vec<_>>(), ["chat*", "one two*"]);
            assert!((245..=255).contains(&split[0].1), "{split:?}");
            for _ in 0..2 {
                on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
                assert_eq!(centre(window, &cx), [("one two*".into(), 1000)]);
                on(window, &cx, |workspace, window, cx| workspace.toggle_agents_panel(window, cx));
                assert_eq!(centre(window, &cx), split);
            }
        });
    }

    /// Dragged by its header from the side to where it is dropped.
    #[test]
    fn the_chat_dropped_on_the_editor_area_stays_there() {
        with_a_project("the_chat_dropped_on_the_editor_area_stays_there", |root| {
            let cx = app();
            let window = chat_in_the_editor_area(&root, &cx);
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Right, window, cx));
            let dropped = |of_chat: bool| {
                on(window, &cx, move |workspace, window, cx| {
                    let file = PanelId::from(workspace.active_file().unwrap().entity_id());
                    let chat = workspace.part_panel(Part::Agents, cx).unwrap().panel_id(cx);
                    let (_, node) = workspace.locate(file, cx).unwrap();
                    let target = InsertTarget::Split { node, placement: Placement::Bottom, size: None };
                    workspace.drop_agents_panel(if of_chat { chat } else { file }, target, window, cx)
                })
            };
            assert!(!dropped(false), "a file is the dock's to move");
            assert!(dropped(true));
            assert_eq!(centre(window, &cx), [("one two*".into(), 1000), ("chat*".into(), 1000)]);
            assert_eq!(width(window, DockPlacement::Right, &cx), None);
            assert!(!dropped(true), "in the editor area the dock moves it, as any tab");
            on(window, &cx, |workspace, _, _| assert!(workspace.code_layout.agents_center));
        });
    }

    /// With a model to run tasks on, the agents panel shows its header; it
    /// asks for one before that.
    fn pick_a_lead_model() {
        let dir = dove_agents::native::agent_dir().unwrap();
        dove_agent::save_role(&dir, "lead", Some("ollama/test")).unwrap();
    }

    /// Drag the agents panel by its header with the mouse to `to`; `held`
    /// runs before the button is let go there.
    fn drag_header(
        window: WindowHandle<Workspace>,
        to: Point<Pixels>,
        cx: &gpui_test::TestAppContext,
        held: impl FnOnce(&mut gpui_test::VisualTestContext),
    ) {
        let grip = header_of_chat(window, cx);
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
        // The first move starts the drag, the next ones go on with it.
        for share in [0.5, 1., 1.] {
            cx.simulate_mouse_move(grip + (to - grip) * share, Some(MouseButton::Left), Modifiers::default());
        }
        held(&mut cx);
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    }

    /// A spot on the agents panel's header with no button.
    fn header_of_chat(window: WindowHandle<Workspace>, cx: &gpui_test::TestAppContext) -> Point<Pixels> {
        on(window, cx, |workspace, window, cx| {
            let bounds = workspace.area_bounds(keyboard::Area::Agents, window, cx).expect("the panel shows");
            let tabs = if workspace.code_layout.agents_center { tokens(cx).editor_bar() } else { px(0.) };
            bounds.origin + point(px(20.), tabs + px(22.))
        })
    }

    fn place(window: WindowHandle<Workspace>, cx: &gpui_test::TestAppContext) -> DockPlacement {
        on(window, cx, |workspace, _, cx| {
            let place = workspace.code_layout.agents_place();
            assert_eq!(workspace.agents_location(cx).map(|(at, _)| at), Some(place), "it is where the settings say");
            place
        })
    }

    #[test]
    fn the_chat_dragged_by_its_header_moves_to_each_place() {
        with_a_project("the_chat_dragged_by_its_header_moves_to_each_place", |root| {
            use DockPlacement::{Center, Left, Right};
            pick_a_lead_model();
            let cx = app();
            let window = chat_in_the_editor_area(&root, &cx);
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(Right, window, cx));
            drag(window, Right, px(500.), &cx);

            drag_header(window, point(px(120.), px(500.)), &cx, |_| {});
            assert_eq!(place(window, &cx), Left);
            assert_eq!(width(window, Left, &cx), Some(765), "beside the sidebar, as wide as it was");
            assert_eq!(width(window, Right, &cx), None);
            on(window, &cx, |workspace, _, cx| workspace.save_layout_now(cx));
            let window = open(&root, &cx);
            assert_eq!(place(window, &cx), Left, "after a restart");

            // Straight along the header's own height, over the editor's tabs.
            let edge = point(px(1430.), header_of_chat(window, &cx).y);
            drag_header(window, edge, &cx, |_| {});
            assert_eq!(place(window, &cx), Right);
            assert_eq!(width(window, Left, &cx), Some(265));
            assert_eq!(width(window, Right, &cx), Some(500));

            drag_header(window, point(px(600.), px(300.)), &cx, |_| {});
            assert_eq!(place(window, &cx), Center);
            assert_eq!(centre(window, &cx), [("one two chat*".into(), 1000)]);
            drag_header(window, point(px(1430.), px(300.)), &cx, |_| {});
            assert_eq!(place(window, &cx), Right, "out of the editor area by its header too");
            assert_eq!(centre(window, &cx), [("one two*".into(), 1000)]);
        });
    }

    #[test]
    fn beside_the_sidebars_rail_the_chat_lands_where_the_preview_was() {
        with_a_project("beside_the_sidebars_rail_the_chat_lands_where_the_preview_was", |root| {
            pick_a_lead_model();
            let cx = app();
            let window = open(&root, &cx);
            cx.simulate_window_resize(window.into(), size(px(1150.), WINDOW.height));
            cx.run_until_parked();
            on(window, &cx, |workspace, _, _| assert!(workspace.sidebar_railed() && !workspace.agents_railed()));
            let mut preview = None;
            drag_header(window, point(px(110.), px(500.)), &cx, |cx| {
                cx.run_until_parked();
                preview = cx.debug_bounds("agents-side-preview");
            });
            assert_eq!(place(window, &cx), DockPlacement::Left);
            let landed = on(window, &cx, |workspace, window, cx| workspace.area_bounds(keyboard::Area::Agents, window, cx).unwrap());
            let preview = preview.expect("the preview shows");
            assert_eq!(preview.left(), px(45.), "right of the rail");
            assert_eq!(landed.left(), preview.left());
        });
    }

    /// The agents panel's header alone in a window that counts the moves it
    /// lets through.
    struct Header {
        panel: PanelId,
        node: NodeId,
        moves: usize,
    }

    impl Render for Header {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let header = skin::agents_handle(div().id("header").w(px(200.)).h(px(44.)), self.panel, self.node, window, cx);
            // As its buttons do, this one keeps the click to itself.
            let button = div().id("button").absolute().left(px(150.)).size(px(24.)).on_click(|_, _, cx| cx.stop_propagation());
            div().size_full().on_mouse_move(cx.listener(|this, _, _, _| this.moves += 1)).child(header.child(button))
        }
    }

    #[test]
    fn a_header_let_go_keeps_no_later_moves() {
        with_a_project("a_header_let_go_keeps_no_later_moves", |root| {
            let cx = app();
            let window = open(&root, &cx);
            let (panel, node) = on(window, &cx, |workspace, _, cx| {
                (workspace.part_panel(Part::Agents, cx).unwrap().panel_id(cx), workspace.agents_node(cx).unwrap())
            });
            let header =
                cx.update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Header { panel, node, moves: 0 })).unwrap());
            let moves = |cx: &gpui_test::TestAppContext| {
                cx.update(|cx| header.update(cx, |header, _, _| std::mem::take(&mut header.moves)).unwrap())
            };
            let mut held = gpui_test::VisualTestContext::from_window(header.into(), &cx);
            held.run_until_parked();
            for (at, up) in [((20., 20.), (20., 20.)), ((160., 12.), (160., 12.)), ((20., 42.), (20., 47.))] {
                let [at, up] = [at, up].map(|(x, y)| point(px(x), px(y)));
                held.simulate_mouse_move(at, None, Modifiers::default());
                held.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
                moves(&cx);
                held.simulate_mouse_move(at + point(px(2.), px(0.)), Some(MouseButton::Left), Modifiers::default());
                assert_eq!(moves(&cx), 0, "{at:?}: a click that moves a little");
                held.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
                held.simulate_mouse_move(at + point(px(2.), px(0.)), Some(MouseButton::Left), Modifiers::default());
                assert_eq!(moves(&cx), 1, "{at:?}: pressed elsewhere, passing by");
            }
        });
    }

    #[test]
    fn a_cancelled_drag_or_a_click_leaves_the_chat_where_it_was() {
        with_a_project("a_cancelled_drag_or_a_click_leaves_the_chat_where_it_was", |root| {
            pick_a_lead_model();
            let cx = app();
            let window = open(&root, &cx);
            let left = point(px(120.), px(500.));
            let stays = |what: &str| {
                assert_eq!(place(window, &cx), DockPlacement::Right, "{what}");
                assert_eq!(width(window, DockPlacement::Right, &cx), Some(345), "{what}");
            };
            drag_header(window, left, &cx, |cx| {
                assert!(cx.update(|_, cx| cx.has_active_drag()));
                cx.simulate_keystrokes("escape");
                assert!(!cx.update(|_, cx| cx.has_active_drag()));
            });
            stays("Escape");
            for (what, to) in [
                ("the top bar", point(px(700.), px(10.))),
                ("the bottom panel", point(px(700.), px(800.))),
                ("its own side", point(px(1430.), px(500.))),
                ("outside the window", point(px(-20.), px(500.))),
            ] {
                drag_header(window, to, &cx, |_| {});
                stays(what);
            }
            // A click that moves a little is still a click.
            let nudge = header_of_chat(window, &cx) + point(px(4.), px(3.));
            drag_header(window, nudge, &cx, |cx| assert!(!cx.update(|_, cx| cx.has_active_drag())));
            stays("a click");
            drag_header(window, left, &cx, |_| {});
            assert_eq!(place(window, &cx), DockPlacement::Left, "the same drag let go over a side");
        });
    }

    #[test]
    fn a_narrow_window_keeps_the_chat_in_the_editor_area() {
        with_a_project("a_narrow_window_keeps_the_chat_in_the_editor_area", |root| {
            let cx = app();
            let window = chat_in_the_editor_area(&root, &cx);
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Right, window, cx));
            cx.simulate_window_resize(window.into(), size(px(1000.), WINDOW.height));
            cx.run_until_parked();
            on(window, &cx, |workspace, _, _| assert!(workspace.agents_railed()));
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Center, window, cx));
            assert_eq!(centre(window, &cx), [("one two chat*".into(), 1000)], "off its rail");
            on(window, &cx, |workspace, _, _| assert!(!workspace.agents_railed()));
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Right, window, cx));
            on(window, &cx, |workspace, _, _| assert!(workspace.agents_railed() && workspace.code.over.is_some(), "over the editor"));
        });
    }

    #[test]
    fn a_maximized_chat_gives_way_to_a_tab_beside_it() {
        with_a_project("a_maximized_chat_gives_way_to_a_tab_beside_it", |root| {
            let cx = app();
            let window = chat_in_the_editor_area(&root, &cx);
            on(window, &cx, |workspace, window, cx| workspace.toggle_agents_maximized(window, cx));
            assert!(maximized(window, &cx));
            on(window, &cx, |workspace, window, cx| workspace.open_file(root.join("one.txt"), window, cx));
            on(window, &cx, |workspace, _, cx| assert!(workspace.dock_area.read(cx).zoomed_group().is_none()));
        });
    }

    #[test]
    fn f6_brings_a_covered_file_forward_and_bounds_the_chat_in_the_editor_area() {
        with_a_project("f6_brings_a_covered_file_forward_and_bounds_the_chat_in_the_editor_area", |root| {
            let cx = app();
            let window = chat_in_the_editor_area(&root, &cx);
            assert_eq!(centre(window, &cx), [("one two chat*".into(), 1000)]);
            on(window, &cx, |workspace, window, cx| {
                assert!(workspace.area_bounds(keyboard::Area::Agents, window, cx).is_some());
                workspace.focus_area(keyboard::Area::Editor, window, cx);
            });
            assert_eq!(centre(window, &cx), [("one two* chat".into(), 1000)]);
        });
    }

    #[test]
    fn a_narrow_window_gives_the_panels_their_widths_back() {
        with_a_project("a_narrow_window_gives_the_panels_their_widths_back", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Right, px(500.), &cx);
            cx.simulate_window_resize(window.into(), size(px(1000.), WINDOW.height));
            cx.run_until_parked();
            assert_eq!(width(window, DockPlacement::Right, &cx), None, "on its rail");
            cx.simulate_window_resize(window.into(), WINDOW);
            cx.run_until_parked();
            assert_eq!(width(window, DockPlacement::Right, &cx), Some(500));
            assert_eq!(width(window, DockPlacement::Left, &cx), Some(265));
        });
    }

    #[test]
    fn restoring_wide_panels_leaves_room_for_the_editor() {
        with_a_project("restoring_wide_panels_leaves_room_for_the_editor", |root| {
            let cx = app();
            let window = open(&root, &cx);
            drag(window, DockPlacement::Left, px(700.), &cx);
            drag(window, DockPlacement::Right, px(700.), &cx);
            on(window, &cx, |workspace, window, cx| workspace.set_agents_place(DockPlacement::Left, window, cx));
            let left = width(window, DockPlacement::Left, &cx).unwrap();
            assert!(left <= (f32::from(WINDOW.width - skin::EDITOR_MIN)).round() as i32, "left={left}");
        });
    }
}
