//! Bidirectional adapter between GPUI's `DockAreaState` and the GPUI-free
//! [`dove_layout::LayoutTree`].
//!
//! All `gpui-base` / `gpui-kit` layout conversions stay strictly in this module
//! so [`dove_layout`] remains 100% renderer-agnostic while preserving full
//! compatibility with existing saved layout files.

use std::collections::HashMap;
use std::path::PathBuf;

use dove_layout::{
    CURRENT_LAYOUT_VERSION, DockArrangement, DockEdge, DockState, LayoutNode, LayoutTree, PaneKind, PaneRecord, PaneSummary, SplitAxis,
};
use dove_types::PaneId;
use gpui_kit::component::dock::{
    DockArea, DockAreaState, DockArrangement as GpuiDockArrangement, DockPlacement, DockState as GpuiDockState, PaneNode, PaneRef, PanelId,
    PanelInfo, PanelState,
};
use gpui_kit::{App, Axis, px};
use serde_json::Value;

use crate::chrome::nest::NestKind;

const STACK_PANEL_NAME: &str = "StackPanel";
const TAB_PANEL_NAME: &str = "TabPanel";

/// Map a persisted `DockArea` panel name and its JSON payload to a typed [`PaneKind`].
pub fn pane_kind_for_panel_name(panel_name: &str, info: &Value) -> PaneKind {
    match panel_name {
        crate::panes::file::PANEL_NAME => {
            let path = info.get("path").and_then(Value::as_str).map(PathBuf::from).unwrap_or_default();
            let rendered = info.get("rendered").and_then(Value::as_bool).unwrap_or(false);
            let is_md = rendered
                || path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx"));
            PaneKind::File { path, markdown: is_md }
        }
        crate::panes::terminal::PANEL_NAME => {
            let shell = info.pointer("/shell/0").and_then(Value::as_str).map(ToOwned::to_owned);
            PaneKind::Terminal { shell }
        }
        crate::panes::sidebar::PANEL_NAME => PaneKind::Explorer,
        crate::panes::git::PANEL_NAME => PaneKind::Git,
        crate::panes::welcome::PANEL_NAME => PaneKind::Welcome,
        crate::panes::agents_panel::PANEL_NAME => {
            let session_id = info.get("session_id").and_then(Value::as_str).map(ToOwned::to_owned);
            PaneKind::Agent { session_id }
        }
        "dove.watch" => PaneKind::Watch,
        crate::panes::build::PANEL_NAME => PaneKind::Build,
        crate::panes::problems::PANEL_NAME => PaneKind::Problems,
        crate::panes::tests::explorer::PANEL_NAME => PaneKind::Tests,
        crate::panes::flow::PANEL_NAME => PaneKind::Flow,
        crate::panes::pull_requests::PANEL_NAME => PaneKind::PullRequests,
        crate::panes::debug::panel::PANEL_NAME => PaneKind::Debug,
        crate::panes::debug::console::PANEL_NAME => PaneKind::DebugConsole,
        crate::panes::changes_view::PANEL_NAME => PaneKind::Changes,
        crate::panes::disasm::PANEL_NAME => PaneKind::Disassembly,
        crate::panes::profiler::flame::PANEL_NAME => PaneKind::Profiler,
        crate::live_share::panel::PANEL_NAME => PaneKind::Team,
        crate::pages::settings::PANEL_NAME => PaneKind::Settings,
        other => PaneKind::Custom { panel_name: other.to_owned(), state: info.clone() },
    }
}

/// Map a typed [`PaneKind`] back to the `DockArea` panel name string.
pub fn panel_name_for_pane_kind(kind: &PaneKind) -> &str {
    kind.panel_name()
}

/// Map a [`PaneKind`] to the Nest overview's [`NestKind`] without any GPUI view downcast.
pub fn nest_kind_for_pane(kind: &PaneKind) -> NestKind {
    match kind {
        PaneKind::File { path, markdown: true } => NestKind::Markdown(path.clone()),
        PaneKind::File { path, markdown: false } => NestKind::File(path.clone()),
        PaneKind::Terminal { .. } | PaneKind::Debug | PaneKind::DebugConsole => NestKind::Terminal,
        PaneKind::Explorer => NestKind::Explorer,
        PaneKind::Git | PaneKind::Flow | PaneKind::PullRequests => NestKind::Git,
        PaneKind::Welcome | PaneKind::Changes | PaneKind::Team | PaneKind::Settings | PaneKind::Watch => NestKind::Welcome,
        PaneKind::Agent { .. } => NestKind::Agent,
        PaneKind::Build | PaneKind::Disassembly | PaneKind::Profiler => NestKind::Build,
        PaneKind::Problems => NestKind::Problems,
        PaneKind::Tests => NestKind::Tests,
        PaneKind::Custom { panel_name, .. } => match panel_name.as_str() {
            crate::pages::agents::PANEL_NAME => NestKind::Agent,
            crate::panes::output::PANEL_NAME | crate::pages::run::PANEL_NAME => NestKind::Build,
            crate::pages::changes::PANEL_NAME => NestKind::Git,
            crate::panes::tests::detail::PANEL_NAME => NestKind::Tests,
            crate::panes::tool_output::PANEL_NAME => NestKind::Terminal,
            _ => NestKind::Welcome,
        },
    }
}

/// Summary of one pane derived purely from [`LayoutTree`], matching what Nest
/// cards and automation need without downcasting GPUI views.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutPaneSummary {
    pub id: PaneId,
    pub nest_kind: NestKind,
    pub title: String,
    pub dirty: bool,
    pub summary: PaneSummary,
}

/// Summarize every pane in `tree` without touching any GPUI view entities.
pub fn summarize_from_layout(tree: &LayoutTree) -> Vec<LayoutPaneSummary> {
    tree.summarize_panes()
        .into_iter()
        .map(|summary| LayoutPaneSummary {
            id: summary.id,
            nest_kind: nest_kind_for_pane(&summary.kind),
            title: summary.title.clone(),
            dirty: summary.dirty,
            summary,
        })
        .collect()
}

/// Project a live GPUI [`DockArea`] into a [`LayoutTree`] whose [`PaneId`]s
/// equal each live [`PanelId::as_u64`] 1:1, allowing [`LayoutTree::focus_direction`],
/// [`LayoutTree::next_tab`], and [`LayoutTree::prev_tab`] to resolve directly
/// to live [`PanelId`]s across splits and open docks.
pub fn from_live_dock_area(dock: &DockArea, focused: Option<PanelId>, cx: &App) -> LayoutTree {
    let mut tree = LayoutTree::new();
    tree.arrangement = arrangement_from_gpui(dock.arrangement());
    if let Some(center) = dock.layout(DockPlacement::Center) {
        tree.center = live_node_to_layout(center.root(), dock, cx);
    }
    tree.left = live_dock_to_state(dock, DockPlacement::Left, 264.0, cx);
    tree.right = live_dock_to_state(dock, DockPlacement::Right, 344.0, cx);
    tree.bottom = live_dock_to_state(dock, DockPlacement::Bottom, 270.0, cx);
    tree.focused_pane = focused
        .map(|id| PaneId(id.as_u64()))
        .filter(|id| tree.find_pane(*id).is_some())
        .or_else(|| tree.center.first_active_pane().map(|p| p.id))
        .or_else(|| tree.all_panes().first().map(|p| p.id));
    tree
}

fn live_dock_to_state(dock: &DockArea, placement: DockPlacement, default_size: f32, cx: &App) -> DockState {
    let open = dock.has_dock(placement) && dock.is_dock_open(placement);
    let size = dock.dock_size(placement).map(f32::from).unwrap_or(default_size);
    let root = dock.layout(placement).map(|tree| live_node_to_layout(tree.root(), dock, cx)).filter(|node| !node.is_empty());
    DockState { open: open && root.is_some(), size, dragged_ratio: None, root }
}

fn live_node_to_layout(node: &PaneNode, dock: &DockArea, cx: &App) -> LayoutNode {
    match node.kind() {
        PaneRef::Split { axis, children, sizes } => {
            let split_axis = match axis {
                Axis::Horizontal => SplitAxis::Horizontal,
                Axis::Vertical => SplitAxis::Vertical,
            };
            let child_nodes: Vec<LayoutNode> = children.iter().map(|child| live_node_to_layout(child, dock, cx)).collect();
            let ratios = if sizes.len() == child_nodes.len() && sizes.iter().all(|s| s.is_some_and(|px| f32::from(px) > 0.0)) {
                let raw: Vec<f32> = sizes.iter().map(|s| f32::from(s.unwrap())).collect();
                let sum: f32 = raw.iter().sum();
                raw.into_iter().map(|r| r / sum).collect()
            } else if child_nodes.is_empty() {
                Vec::new()
            } else {
                vec![1.0 / child_nodes.len() as f32; child_nodes.len()]
            };
            LayoutNode::Split { axis: split_axis, ratios, children: child_nodes }
        }
        PaneRef::Tabs { panels, active_ix } => {
            let mut tabs = Vec::with_capacity(panels.len());
            let mut active = 0usize;
            for (ix, &panel_id) in panels.iter().enumerate() {
                let Some(panel) = dock.panel(panel_id) else {
                    continue;
                };
                if ix == active_ix {
                    active = tabs.len();
                }
                let kind = pane_kind_for_panel_name(panel.panel_name(cx), &Value::Null);
                tabs.push(PaneRecord::new(PaneId(panel_id.as_u64()), kind));
            }
            LayoutNode::tabs(tabs, active)
        }
    }
}

/// Convert GPUI's [`DockArrangement`](GpuiDockArrangement) into [`dove_layout::DockArrangement`].
pub fn arrangement_from_gpui(arrangement: GpuiDockArrangement) -> DockArrangement {
    DockArrangement { bottom_beside: arrangement.bottom_beside, bottom_maximized: arrangement.bottom_maximized }
}

/// Project a GPUI [`DockAreaState`] (plus optional dragged ratios and dock
/// arrangement) into a GPUI-free [`LayoutTree`].
pub fn from_dock_area_state(
    state: &DockAreaState,
    dragged: Option<&HashMap<DockPlacement, f32>>,
    arrangement: Option<GpuiDockArrangement>,
) -> LayoutTree {
    let mut next_id = 1_u64;
    let mut alloc = || {
        let id = PaneId(next_id);
        next_id += 1;
        id
    };

    let mut tree = LayoutTree::new();
    tree.version = state.version.map(|v| v as u32).unwrap_or(CURRENT_LAYOUT_VERSION);
    tree.center = panel_state_to_node(&state.center, &mut alloc);
    tree.left =
        dock_state_from_gpui(state.left_dock.as_ref(), dragged.and_then(|d| d.get(&DockPlacement::Left).copied()), 264.0, &mut alloc);
    tree.right =
        dock_state_from_gpui(state.right_dock.as_ref(), dragged.and_then(|d| d.get(&DockPlacement::Right).copied()), 344.0, &mut alloc);
    tree.bottom =
        dock_state_from_gpui(state.bottom_dock.as_ref(), dragged.and_then(|d| d.get(&DockPlacement::Bottom).copied()), 270.0, &mut alloc);
    if let Some(arr) = arrangement {
        tree.arrangement = arrangement_from_gpui(arr);
    }
    tree.focused_pane = tree.center.first_active_pane().map(|p| p.id).or_else(|| tree.all_panes().first().map(|p| p.id));
    tree
}

/// Project a GPUI-free [`LayoutTree`] back into a GPUI [`DockAreaState`] and
/// dragged-ratio map compatible with existing saved layout files.
pub fn to_dock_area_state(tree: &LayoutTree) -> (DockAreaState, HashMap<DockPlacement, f32>) {
    let mut dragged = HashMap::new();
    let dock_out = |edge: DockEdge, placement: DockPlacement, dragged: &mut HashMap<DockPlacement, f32>| -> Option<GpuiDockState> {
        let dock = tree.dock(edge);
        if let Some(ratio) = dock.dragged_ratio {
            dragged.insert(placement, ratio);
        }
        let root = dock.root.as_ref()?;
        if root.is_empty() {
            return None;
        }
        Some(GpuiDockState::new(node_to_panel_state(root), placement, px(dock.size), dock.open))
    };

    let state = DockAreaState {
        version: Some(tree.version as usize),
        center: node_to_panel_state(&tree.center),
        left_dock: dock_out(DockEdge::Left, DockPlacement::Left, &mut dragged),
        right_dock: dock_out(DockEdge::Right, DockPlacement::Right, &mut dragged),
        bottom_dock: dock_out(DockEdge::Bottom, DockPlacement::Bottom, &mut dragged),
    };
    (state, dragged)
}

fn dock_state_from_gpui(
    dock: Option<&GpuiDockState>,
    dragged_ratio: Option<f32>,
    default_size: f32,
    alloc: &mut impl FnMut() -> PaneId,
) -> DockState {
    match dock {
        Some(dock) => {
            let root = panel_state_to_node(dock.panel(), alloc);
            DockState {
                open: dock.open(),
                size: f32::from(dock.size()),
                dragged_ratio,
                root: if root.is_empty() { None } else { Some(root) },
            }
        }
        None => DockState { open: false, size: default_size, dragged_ratio, root: None },
    }
}

fn panel_state_to_node(state: &PanelState, alloc: &mut impl FnMut() -> PaneId) -> LayoutNode {
    match &state.info {
        PanelInfo::Stack { sizes, axis } => {
            let split_axis = if *axis == 0 { SplitAxis::Horizontal } else { SplitAxis::Vertical };
            let children: Vec<LayoutNode> = state.children.iter().map(|child| panel_state_to_node(child, alloc)).collect();
            let raw_sizes: Vec<f32> = sizes.iter().map(|s| f32::from(*s)).collect();
            let ratios = if raw_sizes.len() == children.len() && raw_sizes.iter().all(|r| r.is_finite() && *r > 0.0) {
                let sum: f32 = raw_sizes.iter().sum();
                raw_sizes.into_iter().map(|r| r / sum).collect()
            } else if children.is_empty() {
                Vec::new()
            } else {
                vec![1.0 / children.len() as f32; children.len()]
            };
            LayoutNode::Split { axis: split_axis, ratios, children }
        }
        PanelInfo::Tabs { active_index } => {
            let tabs: Vec<PaneRecord> = state.children.iter().map(|child| leaf_to_record(child, alloc)).collect();
            LayoutNode::tabs(tabs, *active_index)
        }
        PanelInfo::Panel(value) => {
            if state.panel_name.is_empty() && state.children.is_empty() {
                LayoutNode::empty_tabs()
            } else {
                let id = alloc();
                let kind = pane_kind_for_panel_name(&state.panel_name, value);
                let record = PaneRecord::new(id, kind).with_state(value.clone());
                LayoutNode::single(record)
            }
        }
    }
}

fn leaf_to_record(state: &PanelState, alloc: &mut impl FnMut() -> PaneId) -> PaneRecord {
    let payload = match &state.info {
        PanelInfo::Panel(v) => v.clone(),
        _ => Value::Null,
    };
    let id = alloc();
    let kind = pane_kind_for_panel_name(&state.panel_name, &payload);
    PaneRecord::new(id, kind).with_state(payload)
}

fn node_to_panel_state(node: &LayoutNode) -> PanelState {
    match node {
        LayoutNode::Split { axis, ratios, children } => {
            let gpui_axis = match axis {
                SplitAxis::Horizontal => Axis::Horizontal,
                SplitAxis::Vertical => Axis::Vertical,
            };
            let sizes = if ratios.len() == children.len() {
                ratios.iter().map(|&r| px(r)).collect()
            } else {
                let equal = if children.is_empty() { 0.0 } else { 1.0 / children.len() as f32 };
                vec![px(equal); children.len()]
            };
            PanelState {
                panel_name: STACK_PANEL_NAME.to_owned(),
                children: children.iter().map(node_to_panel_state).collect(),
                info: PanelInfo::stack(sizes, gpui_axis),
            }
        }
        LayoutNode::Tabs { active, tabs } => PanelState {
            panel_name: TAB_PANEL_NAME.to_owned(),
            children: tabs.iter().map(record_to_panel_state).collect(),
            info: PanelInfo::tabs(*active),
        },
    }
}

fn record_to_panel_state(record: &PaneRecord) -> PanelState {
    let panel_name = panel_name_for_pane_kind(&record.kind).to_owned();
    let info_value = if !record.state.is_null() {
        record.state.clone()
    } else {
        match &record.kind {
            PaneKind::File { path, markdown } => serde_json::json!({ "path": path, "rendered": markdown }),
            PaneKind::Custom { state, .. } => state.clone(),
            _ => Value::Null,
        }
    };
    PanelState { panel_name, children: Vec::new(), info: PanelInfo::panel(info_value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn leaf(panel_name: &str, payload: Value) -> PanelState {
        PanelState { panel_name: panel_name.to_owned(), children: Vec::new(), info: PanelInfo::panel(payload) }
    }

    #[test]
    fn bidirectional_dock_area_state_round_trip_preserves_structure_and_payloads() {
        let file_a = leaf("dove.file", serde_json::json!({ "path": "src/main.rs", "rendered": false }));
        let file_b = leaf("dove.file", serde_json::json!({ "path": "README.md", "rendered": true }));
        let tab_left = PanelState { panel_name: TAB_PANEL_NAME.to_owned(), children: vec![file_a, file_b], info: PanelInfo::tabs(1) };
        let tab_right = PanelState {
            panel_name: TAB_PANEL_NAME.to_owned(),
            children: vec![leaf("dove.terminal", serde_json::json!({ "cwd": "/tmp", "shell": ["pwsh", "pwsh.exe", []] }))],
            info: PanelInfo::tabs(0),
        };
        let center = PanelState {
            panel_name: STACK_PANEL_NAME.to_owned(),
            children: vec![tab_left, tab_right],
            info: PanelInfo::stack(vec![px(0.6), px(0.4)], Axis::Horizontal),
        };
        let left_dock = GpuiDockState::new(
            PanelState {
                panel_name: TAB_PANEL_NAME.to_owned(),
                children: vec![leaf("dove.sidebar", Value::Null)],
                info: PanelInfo::tabs(0),
            },
            DockPlacement::Left,
            px(264.0),
            true,
        );
        let bottom_dock = GpuiDockState::new(
            PanelState {
                panel_name: TAB_PANEL_NAME.to_owned(),
                children: vec![leaf("dove.problems", Value::Null), leaf("dove.output", Value::Null)],
                info: PanelInfo::tabs(0),
            },
            DockPlacement::Bottom,
            px(240.0),
            true,
        );
        let right_dock = GpuiDockState::new(
            PanelState {
                panel_name: TAB_PANEL_NAME.to_owned(),
                children: vec![leaf("dove.agents-panel", Value::Null)],
                info: PanelInfo::tabs(0),
            },
            DockPlacement::Right,
            px(344.0),
            false,
        );

        let original = DockAreaState {
            version: Some(2),
            center,
            left_dock: Some(left_dock),
            right_dock: Some(right_dock),
            bottom_dock: Some(bottom_dock),
        };
        let mut dragged = HashMap::new();
        dragged.insert(DockPlacement::Left, 0.22);

        let tree = from_dock_area_state(&original, Some(&dragged), Some(GpuiDockArrangement { bottom_beside: true, ..Default::default() }));
        assert_eq!(tree.version, 2);
        assert!(tree.arrangement.bottom_beside);
        assert_eq!(tree.open_files(), vec![PathBuf::from("src/main.rs"), PathBuf::from("README.md")]);

        // Summaries work purely from LayoutTree with no GPUI views.
        let summaries = summarize_from_layout(&tree);
        assert_eq!(summaries.len(), 7);
        assert!(summaries.iter().any(|s| matches!(&s.nest_kind, NestKind::Markdown(p) if p == &PathBuf::from("README.md"))));
        assert!(summaries.iter().any(|s| s.nest_kind == NestKind::Explorer));
        assert!(summaries.iter().any(|s| s.nest_kind == NestKind::Problems));
        assert!(summaries.iter().any(|s| s.nest_kind == NestKind::Agent));

        // Converting back preserves exact DockAreaState and dragged ratios.
        let (rebuilt, rebuilt_dragged) = to_dock_area_state(&tree);
        assert_eq!(rebuilt, original);
        assert_eq!(rebuilt_dragged, dragged);
    }

    #[test]
    fn maps_every_known_panel_name_cleanly() {
        let cases = [
            ("dove.sidebar", PaneKind::Explorer),
            ("dove.git", PaneKind::Git),
            ("dove.welcome", PaneKind::Welcome),
            ("dove.watch", PaneKind::Watch),
            ("dove.build", PaneKind::Build),
            ("dove.problems", PaneKind::Problems),
            ("dove.tests", PaneKind::Tests),
            ("dove.flow", PaneKind::Flow),
            ("dove.pull_requests", PaneKind::PullRequests),
            ("dove.debug", PaneKind::Debug),
            ("dove.debug-console", PaneKind::DebugConsole),
            ("dove.changes", PaneKind::Changes),
            ("dove.disasm", PaneKind::Disassembly),
            ("dove.profile", PaneKind::Profiler),
            ("dove.team", PaneKind::Team),
            ("dove.page.settings", PaneKind::Settings),
        ];
        for (name, expected) in cases {
            let kind = pane_kind_for_panel_name(name, &Value::Null);
            assert_eq!(kind, expected, "panel {name}");
            assert_eq!(panel_name_for_pane_kind(&kind), name);
        }
    }

    #[test]
    fn spatial_focus_and_tab_cycling_work_across_splits_and_open_docks() {
        use dove_layout::{Direction, DockEdge, LayoutRegion};

        let mut tree = LayoutTree::new();
        let left_explorer = PaneId(10);
        let center_left_a = PaneId(20);
        let center_left_b = PaneId(21);
        let center_right = PaneId(22);
        let right_agents = PaneId(30);
        let bottom_term = PaneId(40);
        let bottom_problems = PaneId(41);

        tree.open_tab(LayoutRegion::Dock(DockEdge::Left), PaneRecord::new(left_explorer, PaneKind::Explorer));
        tree.open_tab(
            LayoutRegion::Center,
            PaneRecord::new(center_left_a, PaneKind::File { path: PathBuf::from("a.rs"), markdown: false }),
        );
        tree.open_tab_in_group(
            center_left_a,
            PaneRecord::new(center_left_b, PaneKind::File { path: PathBuf::from("b.rs"), markdown: false }),
        )
        .unwrap();
        tree.split_horizontal(
            center_left_b,
            PaneRecord::new(center_right, PaneKind::File { path: PathBuf::from("c.rs"), markdown: false }),
        )
        .unwrap();
        tree.open_tab(LayoutRegion::Dock(DockEdge::Right), PaneRecord::new(right_agents, PaneKind::Agent { session_id: None }));
        tree.open_tab(LayoutRegion::Dock(DockEdge::Bottom), PaneRecord::new(bottom_term, PaneKind::Terminal { shell: None }));
        tree.open_tab_in_group(bottom_term, PaneRecord::new(bottom_problems, PaneKind::Problems)).unwrap();

        // Start focused on center_left_b (second tab of left center split).
        assert!(tree.activate_tab(center_left_b));
        assert_eq!(tree.focused_pane, Some(center_left_b));

        // Tab cycling wraps inside the focused tab group.
        assert_eq!(tree.next_tab(), Some(center_left_a));
        assert_eq!(tree.next_tab(), Some(center_left_b));
        assert_eq!(tree.prev_tab(), Some(center_left_a));
        assert_eq!(tree.prev_tab(), Some(center_left_b));

        // Spatial navigation: Left -> Explorer, Right -> center_left_b -> center_right -> right_agents.
        assert_eq!(tree.focus_direction(Direction::Left), Some(left_explorer));
        assert_eq!(tree.focus_direction(Direction::Right), Some(center_left_b));
        assert_eq!(tree.focus_direction(Direction::Right), Some(center_right));
        assert_eq!(tree.focus_direction(Direction::Right), Some(right_agents));

        // From center_right, Down -> bottom dock active pane (bottom_problems), Up -> back to center.
        assert!(tree.activate_tab(center_right));
        assert_eq!(tree.focus_direction(Direction::Down), Some(bottom_problems));
        // Tab cycling inside bottom dock cycles between bottom_problems and bottom_term.
        assert_eq!(tree.next_tab(), Some(bottom_term));
        assert_eq!(tree.prev_tab(), Some(bottom_problems));
        assert!(matches!(tree.focus_direction(Direction::Up), Some(id) if id == center_left_b || id == center_right));
    }
}
