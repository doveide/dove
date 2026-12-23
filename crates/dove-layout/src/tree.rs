//! Workspace layout tree operations, spatial focus navigation, and persistence.

use std::path::PathBuf;

use anyhow::{Result, bail};
use dove_types::{PaneId, Point, Rect, Size};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{
    CURRENT_LAYOUT_VERSION, Direction, DockArrangement, DockEdge, DockState, LayoutNode, LayoutRegion, PaneKind, PaneRecord, PaneSummary,
    SplitAxis,
};

const DEFAULT_LEFT_SIZE: f32 = 264.0;
const DEFAULT_RIGHT_SIZE: f32 = 344.0;
const DEFAULT_BOTTOM_SIZE: f32 = 270.0;
const MIN_DOCK_SIZE: f32 = 100.0;

/// Complete, UI-agnostic workspace layout state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutTree {
    pub version: u32,
    pub center: LayoutNode,
    pub left: DockState,
    pub right: DockState,
    pub bottom: DockState,
    #[serde(default)]
    pub arrangement: DockArrangement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_pane: Option<PaneId>,
    #[serde(skip)]
    next_id: u64,
}

/// Alias emphasizing [`LayoutTree`]'s role as the workspace's pure state model.
pub type WorkspaceModel = LayoutTree;

impl Default for LayoutTree {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutTree {
    pub fn new() -> Self {
        Self {
            version: CURRENT_LAYOUT_VERSION,
            center: LayoutNode::empty_tabs(),
            left: DockState::closed(DEFAULT_LEFT_SIZE),
            right: DockState::closed(DEFAULT_RIGHT_SIZE),
            bottom: DockState::closed(DEFAULT_BOTTOM_SIZE),
            arrangement: DockArrangement::default(),
            focused_pane: None,
            next_id: 1,
        }
    }

    /// Allocate a fresh [`PaneId`] guaranteed not to collide with any pane in this tree.
    pub fn allocate_pane_id(&mut self) -> PaneId {
        let min_next = self.max_pane_id().saturating_add(1);
        if self.next_id < min_next {
            self.next_id = min_next;
        }
        let id = PaneId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn max_pane_id(&self) -> u64 {
        let mut max_id = self.center.max_pane_id();
        for dock in [&self.left, &self.right, &self.bottom] {
            if let Some(root) = &dock.root {
                max_id = max_id.max(root.max_pane_id());
            }
        }
        max_id
    }

    pub fn dock(&self, edge: DockEdge) -> &DockState {
        match edge {
            DockEdge::Left => &self.left,
            DockEdge::Right => &self.right,
            DockEdge::Bottom => &self.bottom,
        }
    }

    pub fn dock_mut(&mut self, edge: DockEdge) -> &mut DockState {
        match edge {
            DockEdge::Left => &mut self.left,
            DockEdge::Right => &mut self.right,
            DockEdge::Bottom => &mut self.bottom,
        }
    }

    fn region_root(&self, region: LayoutRegion) -> Option<&LayoutNode> {
        match region {
            LayoutRegion::Center => Some(&self.center),
            LayoutRegion::Dock(edge) => self.dock(edge).root.as_ref(),
        }
    }

    fn region_root_mut(&mut self, region: LayoutRegion) -> &mut LayoutNode {
        match region {
            LayoutRegion::Center => &mut self.center,
            LayoutRegion::Dock(edge) => {
                let dock = self.dock_mut(edge);
                dock.open = true;
                dock.root.get_or_insert_with(LayoutNode::empty_tabs)
            }
        }
    }

    /// Open a new tab in `region`, inserting into the focused tab group when it
    /// belongs to `region` or the first tab group otherwise. Activates and focuses it.
    pub fn open_tab(&mut self, region: LayoutRegion, record: PaneRecord) -> PaneId {
        let id = record.id;
        if id.0 >= self.next_id {
            self.next_id = id.0.saturating_add(1);
        }
        let focused = self.focused_pane;
        let root = self.region_root_mut(region);
        if let Some(target) = focused
            && insert_into_group_containing(root, target, record.clone())
        {
            self.focused_pane = Some(id);
            return id;
        }
        insert_into_first_tabs(root, record);
        self.focused_pane = Some(id);
        id
    }

    /// Open a tab inside the specific tab group that currently holds `target_pane`.
    pub fn open_tab_in_group(&mut self, target_pane: PaneId, record: PaneRecord) -> Result<PaneId> {
        let id = record.id;
        if id.0 >= self.next_id {
            self.next_id = id.0.saturating_add(1);
        }
        let Some(region) = self.find_pane_region(target_pane) else {
            bail!("target pane {:?} not found in layout", target_pane);
        };
        let root = self.region_root_mut(region);
        if !insert_into_group_containing(root, target_pane, record) {
            bail!("failed to insert tab into group containing {:?}", target_pane);
        }
        self.focused_pane = Some(id);
        Ok(id)
    }

    /// Open `path` in the center workspace, activating it if already open.
    pub fn open_file(&mut self, path: PathBuf, markdown: bool) -> PaneId {
        if let Some(existing) = self.all_panes().into_iter().find(|p| p.kind.file_path() == Some(path.as_path())).map(|p| p.id) {
            self.activate_tab(existing);
            return existing;
        }
        let id = self.allocate_pane_id();
        let record = PaneRecord::new(id, PaneKind::File { path, markdown });
        self.open_tab(LayoutRegion::Center, record)
    }

    /// Close a tab by `id`, normalizing the tree and updating [`Self::focused_pane`].
    pub fn close_tab(&mut self, id: PaneId) -> Option<PaneRecord> {
        let region = self.find_pane_region(id)?;
        let removed = match region {
            LayoutRegion::Center => {
                let removed = remove_pane_from_node(&mut self.center, id);
                self.center.normalize();
                removed
            }
            LayoutRegion::Dock(edge) => {
                let dock = self.dock_mut(edge);
                let removed = dock.root.as_mut().and_then(|root| remove_pane_from_node(root, id));
                if let Some(root) = &mut dock.root {
                    root.normalize();
                    if root.is_empty() {
                        dock.root = None;
                        dock.open = false;
                    }
                }
                removed
            }
        };

        if removed.is_some() && self.focused_pane == Some(id) {
            self.focused_pane = self.pick_fallback_focus(region);
        }
        removed
    }

    fn pick_fallback_focus(&self, preferred: LayoutRegion) -> Option<PaneId> {
        if let Some(id) = self.region_root(preferred).and_then(LayoutNode::first_active_pane).map(|p| p.id) {
            return Some(id);
        }
        for region in [
            LayoutRegion::Center,
            LayoutRegion::Dock(DockEdge::Left),
            LayoutRegion::Dock(DockEdge::Right),
            LayoutRegion::Dock(DockEdge::Bottom),
        ] {
            if let Some(id) = self.region_root(region).and_then(LayoutNode::first_active_pane).map(|p| p.id) {
                return Some(id);
            }
        }
        None
    }

    /// Activate tab `id` inside its tab group and focus it (opening its dock if closed).
    pub fn activate_tab(&mut self, id: PaneId) -> bool {
        let Some(region) = self.find_pane_region(id) else {
            return false;
        };
        let activated = match region {
            LayoutRegion::Center => activate_in_node(&mut self.center, id),
            LayoutRegion::Dock(edge) => {
                let dock = self.dock_mut(edge);
                let ok = dock.root.as_mut().is_some_and(|root| activate_in_node(root, id));
                if ok {
                    dock.open = true;
                }
                ok
            }
        };
        if activated {
            self.focused_pane = Some(id);
        }
        activated
    }

    /// Cycle to the next tab in the focused tab group (wrapping around).
    pub fn next_tab(&mut self) -> Option<PaneId> {
        self.cycle_tab(1)
    }

    /// Cycle to the previous tab in the focused tab group (wrapping around).
    pub fn prev_tab(&mut self) -> Option<PaneId> {
        self.cycle_tab(-1)
    }

    fn cycle_tab(&mut self, delta: isize) -> Option<PaneId> {
        let focused = self.focused_pane?;
        let region = self.find_pane_region(focused)?;
        let next = match region {
            LayoutRegion::Center => cycle_in_node(&mut self.center, focused, delta),
            LayoutRegion::Dock(edge) => self.dock_mut(edge).root.as_mut().and_then(|root| cycle_in_node(root, focused, delta)),
        };
        if let Some(id) = next {
            self.focused_pane = Some(id);
        }
        next
    }

    /// Split the tab group containing `target` along `axis`, placing `new_pane` in a new sibling tab group.
    pub fn split(&mut self, target: PaneId, axis: SplitAxis, new_pane: PaneRecord) -> Result<PaneId> {
        let new_id = new_pane.id;
        if new_id.0 >= self.next_id {
            self.next_id = new_id.0.saturating_add(1);
        }
        let Some(region) = self.find_pane_region(target) else {
            bail!("cannot split: pane {:?} not found", target);
        };
        let root = self.region_root_mut(region);
        if !split_node_containing(root, target, axis, new_pane) {
            bail!("cannot split: failed to locate tab group for {:?}", target);
        }
        root.normalize();
        self.focused_pane = Some(new_id);
        Ok(new_id)
    }

    /// Convenience for [`Self::split`] with [`SplitAxis::Horizontal`] (side-by-side).
    pub fn split_horizontal(&mut self, target: PaneId, new_pane: PaneRecord) -> Result<PaneId> {
        self.split(target, SplitAxis::Horizontal, new_pane)
    }

    /// Convenience for [`Self::split`] with [`SplitAxis::Vertical`] (top/bottom).
    pub fn split_vertical(&mut self, target: PaneId, new_pane: PaneRecord) -> Result<PaneId> {
        self.split(target, SplitAxis::Vertical, new_pane)
    }

    /// Move `pane_id` from its current tab group into the tab group containing `target_pane`.
    pub fn move_pane_to_group(&mut self, pane_id: PaneId, target_pane: PaneId) -> Result<()> {
        if pane_id == target_pane {
            return Ok(());
        }
        if self.find_pane(pane_id).is_none() {
            bail!("source pane {:?} not found", pane_id);
        }
        if self.find_pane(target_pane).is_none() {
            bail!("target pane {:?} not found", target_pane);
        }
        let Some(record) = self.close_tab(pane_id) else {
            bail!("source pane {:?} could not be removed", pane_id);
        };
        self.open_tab_in_group(target_pane, record)?;
        Ok(())
    }

    /// Move keyboard focus to the spatially nearest pane in `direction` using
    /// normalized 2D layout geometry across visible docks and center splits.
    pub fn focus_direction(&mut self, direction: Direction) -> Option<PaneId> {
        let rects = self.visible_group_rects(Size::new(1000.0, 1000.0));
        if rects.is_empty() {
            return None;
        }
        let current_id = self.focused_pane.or_else(|| rects.first().map(|(id, _)| *id))?;
        let (_, current) = rects.iter().find(|(id, _)| *id == current_id).copied()?;
        let cur_cx = current.origin.x + current.size.width * 0.5;
        let cur_cy = current.origin.y + current.size.height * 0.5;

        let mut best: Option<(PaneId, f32)> = None;
        for &(cand_id, cand) in &rects {
            if cand_id == current_id {
                continue;
            }
            let cand_cx = cand.origin.x + cand.size.width * 0.5;
            let cand_cy = cand.origin.y + cand.size.height * 0.5;
            let dx = cand_cx - cur_cx;
            let dy = cand_cy - cur_cy;

            let (primary, perp, overlap) = match direction {
                Direction::Left => {
                    if dx >= -1e-3 {
                        continue;
                    }
                    let overlap = span_overlap(
                        current.origin.y,
                        current.origin.y + current.size.height,
                        cand.origin.y,
                        cand.origin.y + cand.size.height,
                    );
                    (-dx, dy.abs(), overlap)
                }
                Direction::Right => {
                    if dx <= 1e-3 {
                        continue;
                    }
                    let overlap = span_overlap(
                        current.origin.y,
                        current.origin.y + current.size.height,
                        cand.origin.y,
                        cand.origin.y + cand.size.height,
                    );
                    (dx, dy.abs(), overlap)
                }
                Direction::Up => {
                    if dy >= -1e-3 {
                        continue;
                    }
                    let overlap = span_overlap(
                        current.origin.x,
                        current.origin.x + current.size.width,
                        cand.origin.x,
                        cand.origin.x + cand.size.width,
                    );
                    (-dy, dx.abs(), overlap)
                }
                Direction::Down => {
                    if dy <= 1e-3 {
                        continue;
                    }
                    let overlap = span_overlap(
                        current.origin.x,
                        current.origin.x + current.size.width,
                        cand.origin.x,
                        cand.origin.x + cand.size.width,
                    );
                    (dy, dx.abs(), overlap)
                }
            };

            // Strongly prefer candidates that overlap along the perpendicular axis
            // and minimize primary-axis distance first.
            let overlap_penalty = if overlap > 0.0 { 0.0 } else { 10_000.0 };
            let score = overlap_penalty + primary * 1.0 + perp * 0.25;
            if best.is_none_or(|(_, best_score)| score < best_score) {
                best = Some((cand_id, score));
            }
        }

        let next = best.map(|(id, _)| id)?;
        self.focused_pane = Some(next);
        Some(next)
    }

    /// Compute 2D rectangles for every active visible pane group within `viewport`.
    pub fn visible_group_rects(&self, viewport: Size) -> Vec<(PaneId, Rect)> {
        let mut out = Vec::new();
        let left_w = if self.left.open && !self.left.is_empty() { (self.left.size.min(viewport.width * 0.4)).max(1.0) } else { 0.0 };
        let right_w = if self.right.open && !self.right.is_empty() { (self.right.size.min(viewport.width * 0.4)).max(1.0) } else { 0.0 };

        if left_w > 0.0
            && let Some(root) = &self.left.root
        {
            root.group_rects(Rect::new(Point::new(0.0, 0.0), Size::new(left_w, viewport.height)), &mut out);
        }
        if right_w > 0.0
            && let Some(root) = &self.right.root
        {
            root.group_rects(Rect::new(Point::new(viewport.width - right_w, 0.0), Size::new(right_w, viewport.height)), &mut out);
        }

        let mid_x = left_w;
        let mid_w = (viewport.width - left_w - right_w).max(1.0);
        let bottom_visible = self.bottom.open && !self.bottom.is_empty();

        if bottom_visible && self.arrangement.bottom_maximized {
            if let Some(root) = &self.bottom.root {
                root.group_rects(Rect::new(Point::new(mid_x, 0.0), Size::new(mid_w, viewport.height)), &mut out);
            }
            return out;
        }

        if bottom_visible && self.arrangement.bottom_beside {
            let bottom_w = (self.bottom.size.min(mid_w * 0.5)).max(1.0);
            let center_w = (mid_w - bottom_w).max(1.0);
            self.center.group_rects(Rect::new(Point::new(mid_x, 0.0), Size::new(center_w, viewport.height)), &mut out);
            if let Some(root) = &self.bottom.root {
                root.group_rects(Rect::new(Point::new(mid_x + center_w, 0.0), Size::new(bottom_w, viewport.height)), &mut out);
            }
        } else if bottom_visible {
            let bottom_h = (self.bottom.size.min(viewport.height * 0.5)).max(1.0);
            let center_h = (viewport.height - bottom_h).max(1.0);
            self.center.group_rects(Rect::new(Point::new(mid_x, 0.0), Size::new(mid_w, center_h)), &mut out);
            if let Some(root) = &self.bottom.root {
                root.group_rects(Rect::new(Point::new(mid_x, center_h), Size::new(mid_w, bottom_h)), &mut out);
            }
        } else {
            self.center.group_rects(Rect::new(Point::new(mid_x, 0.0), Size::new(mid_w, viewport.height)), &mut out);
        }

        out
    }

    /// Toggle whether `edge` dock is open. Returns the new `open` state.
    pub fn toggle_dock(&mut self, edge: DockEdge) -> bool {
        let dock = self.dock_mut(edge);
        dock.open = !dock.open;
        let open = dock.open;
        if !open
            && let Some(focused) = self.focused_pane
            && self.find_pane_region(focused) == Some(LayoutRegion::Dock(edge))
        {
            self.focused_pane = self.pick_fallback_focus(LayoutRegion::Center);
        }
        open
    }

    pub fn set_dock_open(&mut self, edge: DockEdge, open: bool) {
        self.dock_mut(edge).open = open;
    }

    /// Resize `edge` dock (clamping below `MIN_DOCK_SIZE`) and optionally store `dragged_ratio`.
    pub fn resize_dock(&mut self, edge: DockEdge, size: f32, dragged_ratio: Option<f32>) {
        let dock = self.dock_mut(edge);
        dock.size = if size.is_finite() { size.max(MIN_DOCK_SIZE) } else { MIN_DOCK_SIZE };
        if let Some(ratio) = dragged_ratio
            && ratio.is_finite()
            && ratio > 0.0
        {
            dock.dragged_ratio = Some(ratio.clamp(0.05, 0.95));
        }
    }

    pub fn toggle_bottom_maximized(&mut self) -> bool {
        self.arrangement.bottom_maximized = !self.arrangement.bottom_maximized;
        if self.arrangement.bottom_maximized {
            self.bottom.open = true;
        }
        self.arrangement.bottom_maximized
    }

    pub fn set_bottom_beside(&mut self, beside: bool) {
        self.arrangement.bottom_beside = beside;
    }

    /// Enumerate all panes across center and docks in deterministic order.
    pub fn all_panes(&self) -> Vec<&PaneRecord> {
        let mut out = Vec::new();
        if let Some(root) = &self.left.root {
            root.visit_panes(&mut out);
        }
        self.center.visit_panes(&mut out);
        if let Some(root) = &self.bottom.root {
            root.visit_panes(&mut out);
        }
        if let Some(root) = &self.right.root {
            root.visit_panes(&mut out);
        }
        out
    }

    /// Enumerate all open file paths, deduplicated in layout order.
    pub fn open_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for pane in self.all_panes() {
            if let Some(path) = pane.kind.file_path()
                && !files.iter().any(|known| known == path)
            {
                files.push(path.to_path_buf());
            }
        }
        files
    }

    /// Find a pane by ID anywhere in the workspace.
    pub fn find_pane(&self, id: PaneId) -> Option<&PaneRecord> {
        if let Some(p) = self.center.find_pane(id) {
            return Some(p);
        }
        for dock in [&self.left, &self.right, &self.bottom] {
            if let Some(p) = dock.root.as_ref().and_then(|root| root.find_pane(id)) {
                return Some(p);
            }
        }
        None
    }

    /// Find which [`LayoutRegion`] holds `id`.
    pub fn find_pane_region(&self, id: PaneId) -> Option<LayoutRegion> {
        if self.center.contains_pane(id) {
            return Some(LayoutRegion::Center);
        }
        for edge in [DockEdge::Left, DockEdge::Right, DockEdge::Bottom] {
            if self.dock(edge).root.as_ref().is_some_and(|root| root.contains_pane(id)) {
                return Some(LayoutRegion::Dock(edge));
            }
        }
        None
    }

    /// Produce GPUI-free summaries of every pane in the workspace.
    pub fn summarize_panes(&self) -> Vec<PaneSummary> {
        let mut out = Vec::new();
        if let Some(root) = &self.left.root {
            root.visit_summaries(LayoutRegion::Dock(DockEdge::Left), &mut out);
        }
        self.center.visit_summaries(LayoutRegion::Center, &mut out);
        if let Some(root) = &self.bottom.root {
            root.visit_summaries(LayoutRegion::Dock(DockEdge::Bottom), &mut out);
        }
        if let Some(root) = &self.right.root {
            root.visit_summaries(LayoutRegion::Dock(DockEdge::Right), &mut out);
        }
        out
    }

    /// Serialize this layout tree to pretty JSON.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Deserialize a layout tree from JSON and normalize internal invariants.
    pub fn from_json(json: &str) -> Result<Self> {
        let mut tree: Self = serde_json::from_str(json)?;
        tree.center.normalize();
        for dock in [&mut tree.left, &mut tree.right, &mut tree.bottom] {
            if let Some(root) = &mut dock.root {
                root.normalize();
            }
        }
        if let Some(focused) = tree.focused_pane
            && tree.find_pane(focused).is_none()
        {
            tree.focused_pane = tree.pick_fallback_focus(LayoutRegion::Center);
        }
        tree.next_id = tree.max_pane_id().saturating_add(1);
        Ok(tree)
    }
}

/// Extract `(version, open_files)` from a layout JSON saved by a different
/// version (either `dove-layout` or legacy `DockAreaState` format).
///
/// Returns `None` if `json` is not a layout JSON or already matches `current_version`.
pub fn extract_older_layout_files(json: &str, current_version: u32) -> Option<(u64, Vec<PathBuf>)> {
    fn collect_files(node: &Value, out: &mut Vec<PathBuf>) {
        // Legacy DockAreaState format: { "panel_name": "dove.file", "info": { "panel": { "path": "..." } } }
        if node.get("panel_name").and_then(Value::as_str) == Some("dove.file")
            && let Some(path) = node.pointer("/info/panel/path").and_then(Value::as_str)
            && !out.iter().any(|known| known.as_os_str() == path)
        {
            out.push(PathBuf::from(path));
        }
        // dove-layout PaneKind::File format: { "type": "file", "path": "..." }
        if node.get("type").and_then(Value::as_str) == Some("file")
            && let Some(path) = node.get("path").and_then(Value::as_str)
            && !out.iter().any(|known| known.as_os_str() == path)
        {
            out.push(PathBuf::from(path));
        }
        match node {
            Value::Object(map) => map.values().for_each(|v| collect_files(v, out)),
            Value::Array(items) => items.iter().for_each(|v| collect_files(v, out)),
            _ => {}
        }
    }

    let layout: Value = serde_json::from_str(json).ok()?;
    layout.get("center")?;
    let version = layout.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version == current_version as u64 {
        return None;
    }
    let mut out = Vec::new();
    collect_files(&layout, &mut out);
    Some((version, out))
}

fn span_overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

fn insert_into_group_containing(node: &mut LayoutNode, target: PaneId, record: PaneRecord) -> bool {
    match node {
        LayoutNode::Tabs { active, tabs } => {
            if tabs.iter().any(|t| t.id == target) {
                tabs.push(record);
                *active = tabs.len() - 1;
                true
            } else {
                false
            }
        }
        LayoutNode::Split { children, .. } => children.iter_mut().any(|c| insert_into_group_containing(c, target, record.clone())),
    }
}

fn insert_into_first_tabs(node: &mut LayoutNode, record: PaneRecord) {
    match node {
        LayoutNode::Tabs { active, tabs } => {
            tabs.push(record);
            *active = tabs.len() - 1;
        }
        LayoutNode::Split { children, .. } => {
            if let Some(first) = children.first_mut() {
                insert_into_first_tabs(first, record);
            } else {
                *node = LayoutNode::single(record);
            }
        }
    }
}

fn remove_pane_from_node(node: &mut LayoutNode, id: PaneId) -> Option<PaneRecord> {
    match node {
        LayoutNode::Tabs { active, tabs } => {
            let pos = tabs.iter().position(|t| t.id == id)?;
            let removed = tabs.remove(pos);
            if tabs.is_empty() {
                *active = 0;
            } else if *active >= tabs.len() {
                *active = tabs.len() - 1;
            } else if pos < *active {
                *active -= 1;
            }
            Some(removed)
        }
        LayoutNode::Split { children, .. } => children.iter_mut().find_map(|c| remove_pane_from_node(c, id)),
    }
}

fn activate_in_node(node: &mut LayoutNode, id: PaneId) -> bool {
    match node {
        LayoutNode::Tabs { active, tabs } => {
            if let Some(pos) = tabs.iter().position(|t| t.id == id) {
                *active = pos;
                true
            } else {
                false
            }
        }
        LayoutNode::Split { children, .. } => children.iter_mut().any(|c| activate_in_node(c, id)),
    }
}

fn cycle_in_node(node: &mut LayoutNode, id: PaneId, delta: isize) -> Option<PaneId> {
    match node {
        LayoutNode::Tabs { active, tabs } => {
            let pos = tabs.iter().position(|t| t.id == id)?;
            if tabs.is_empty() {
                return None;
            }
            let len = tabs.len() as isize;
            let next = (pos as isize + delta).rem_euclid(len) as usize;
            *active = next;
            Some(tabs[next].id)
        }
        LayoutNode::Split { children, .. } => children.iter_mut().find_map(|c| cycle_in_node(c, id, delta)),
    }
}

fn split_node_containing(node: &mut LayoutNode, target: PaneId, axis: SplitAxis, new_pane: PaneRecord) -> bool {
    match node {
        LayoutNode::Tabs { tabs, .. } => {
            if !tabs.iter().any(|t| t.id == target) {
                return false;
            }
            let existing = std::mem::take(node);
            *node = LayoutNode::split(axis, vec![0.5, 0.5], vec![existing, LayoutNode::single(new_pane)]);
            true
        }
        LayoutNode::Split { axis: cur_axis, ratios, children } => {
            // If a direct child tab group holds `target` and axes match, insert sibling directly.
            if *cur_axis == axis
                && let Some(pos) =
                    children.iter().position(|child| matches!(child, LayoutNode::Tabs { tabs, .. } if tabs.iter().any(|t| t.id == target)))
            {
                let old_ratio =
                    ratios.get(pos).copied().filter(|r| r.is_finite() && *r > 0.0).unwrap_or(1.0 / children.len().max(1) as f32);
                let half = old_ratio * 0.5;
                if pos < ratios.len() {
                    ratios[pos] = half;
                    ratios.insert(pos + 1, half);
                } else {
                    ratios.push(half);
                }
                children.insert(pos + 1, LayoutNode::single(new_pane));
                return true;
            }
            children.iter_mut().any(|c| split_node_containing(c, target, axis, new_pane.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_pane(tree: &mut LayoutTree, path: &str) -> PaneRecord {
        let id = tree.allocate_pane_id();
        PaneRecord::new(id, PaneKind::File { path: PathBuf::from(path), markdown: path.ends_with(".md") })
    }

    #[test]
    fn open_activate_cycle_and_close_tabs() {
        let mut tree = LayoutTree::new();
        let p1 = tree.open_file(PathBuf::from("src/main.rs"), false);
        let p2 = tree.open_file(PathBuf::from("README.md"), true);
        let p3 = tree.open_file(PathBuf::from("Cargo.toml"), false);

        assert_eq!(tree.focused_pane, Some(p3));
        assert_eq!(tree.open_files(), vec![PathBuf::from("src/main.rs"), PathBuf::from("README.md"), PathBuf::from("Cargo.toml")]);

        // Re-opening an already open file activates it instead of duplicating.
        assert_eq!(tree.open_file(PathBuf::from("src/main.rs"), false), p1);
        assert_eq!(tree.focused_pane, Some(p1));
        assert_eq!(tree.all_panes().len(), 3);

        // Next and previous wrap around cleanly.
        assert_eq!(tree.next_tab(), Some(p2));
        assert_eq!(tree.next_tab(), Some(p3));
        assert_eq!(tree.next_tab(), Some(p1));
        assert_eq!(tree.prev_tab(), Some(p3));

        // Closing focused tab selects another pane.
        let closed = tree.close_tab(p3).unwrap();
        assert_eq!(closed.id, p3);
        assert_eq!(tree.all_panes().len(), 2);
        assert!(tree.focused_pane.is_some());
    }

    #[test]
    fn split_and_directional_navigation_follow_tree_geometry() {
        let mut tree = LayoutTree::new();
        let left_pane = tree.open_file(PathBuf::from("a.rs"), false);
        let right_top_rec = file_pane(&mut tree, "b.rs");
        let right_top = tree.split_horizontal(left_pane, right_top_rec).unwrap();
        let right_bottom_rec = file_pane(&mut tree, "c.rs");
        let right_bottom = tree.split_vertical(right_top, right_bottom_rec).unwrap();

        assert_eq!(tree.focused_pane, Some(right_bottom));
        assert_eq!(tree.focus_direction(Direction::Up), Some(right_top));
        assert_eq!(tree.focus_direction(Direction::Left), Some(left_pane));
        assert_eq!(tree.focus_direction(Direction::Right), Some(right_top));
        assert_eq!(tree.focus_direction(Direction::Down), Some(right_bottom));
        // Moving right from rightmost pane is a no-op.
        assert_eq!(tree.focus_direction(Direction::Right), None);
    }

    #[test]
    fn docks_toggle_resize_maximize_and_focus_navigation() {
        let mut tree = LayoutTree::new();
        let explorer_id = tree.allocate_pane_id();
        tree.open_tab(LayoutRegion::Dock(DockEdge::Left), PaneRecord::new(explorer_id, PaneKind::Explorer));
        let term_id = tree.allocate_pane_id();
        tree.open_tab(LayoutRegion::Dock(DockEdge::Bottom), PaneRecord::new(term_id, PaneKind::Terminal { shell: Some("pwsh".into()) }));
        let agent_id = tree.allocate_pane_id();
        tree.open_tab(LayoutRegion::Dock(DockEdge::Right), PaneRecord::new(agent_id, PaneKind::Agent { session_id: None }));
        let editor_id = tree.open_file(PathBuf::from("lib.rs"), false);

        assert_eq!(tree.focused_pane, Some(editor_id));
        assert_eq!(tree.focus_direction(Direction::Left), Some(explorer_id));
        assert_eq!(tree.focus_direction(Direction::Right), Some(editor_id));
        assert_eq!(tree.focus_direction(Direction::Right), Some(agent_id));
        assert_eq!(tree.focus_direction(Direction::Left), Some(editor_id));
        assert_eq!(tree.focus_direction(Direction::Down), Some(term_id));
        assert_eq!(tree.focus_direction(Direction::Up), Some(editor_id));

        // Resize clamps below minimum and stores dragged ratio.
        tree.resize_dock(DockEdge::Left, 40.0, Some(0.25));
        assert_eq!(tree.left.size, MIN_DOCK_SIZE);
        assert_eq!(tree.left.dragged_ratio, Some(0.25));

        // Maximizing bottom hides center from spatial navigation.
        assert!(tree.toggle_bottom_maximized());
        tree.focused_pane = Some(term_id);
        assert_eq!(tree.focus_direction(Direction::Up), None);
        assert!(!tree.toggle_bottom_maximized());

        // Closing left dock while focused moves focus back to center.
        tree.activate_tab(explorer_id);
        assert!(!tree.toggle_dock(DockEdge::Left));
        assert_eq!(tree.focused_pane, Some(editor_id));
    }

    #[test]
    fn summarize_panes_reports_all_kinds_without_downcasts() {
        let mut tree = LayoutTree::new();
        let f = tree.open_file(PathBuf::from("src/app.rs"), false);
        tree.center.find_pane_mut(f).unwrap().dirty = true;
        let p = tree.allocate_pane_id();
        tree.open_tab(LayoutRegion::Dock(DockEdge::Bottom), PaneRecord::new(p, PaneKind::Problems));

        let summaries = tree.summarize_panes();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].title, "app.rs");
        assert!(summaries[0].dirty);
        assert_eq!(summaries[0].region, LayoutRegion::Center);
        assert_eq!(summaries[1].kind, PaneKind::Problems);
        assert_eq!(summaries[1].region, LayoutRegion::Dock(DockEdge::Bottom));
    }

    #[test]
    fn json_persistence_round_trip_and_older_layout_migration() {
        let mut tree = LayoutTree::new();
        let a = tree.open_file(PathBuf::from("a.rs"), false);
        let b_rec = file_pane(&mut tree, "b.rs");
        let _b = tree.split_horizontal(a, b_rec).unwrap();
        let term = tree.allocate_pane_id();
        tree.open_tab(LayoutRegion::Dock(DockEdge::Bottom), PaneRecord::new(term, PaneKind::Terminal { shell: Some("bash".into()) }));
        tree.resize_dock(DockEdge::Bottom, 240.0, Some(0.3));
        tree.set_bottom_beside(true);

        let json = tree.to_json().unwrap();
        let restored = LayoutTree::from_json(&json).unwrap();
        assert_eq!(restored.version, CURRENT_LAYOUT_VERSION);
        assert_eq!(restored.center, tree.center);
        assert_eq!(restored.bottom, tree.bottom);
        assert_eq!(restored.arrangement, tree.arrangement);
        assert_eq!(restored.focused_pane, tree.focused_pane);

        // Fresh ID allocated after restore never collides.
        let mut restored = restored;
        let fresh = restored.allocate_pane_id();
        assert!(restored.find_pane(fresh).is_none());

        // Legacy v1 DockAreaState JSON extracts open files in order.
        let legacy_v1 = r#"{
            "version": 1,
            "center": {
                "panel_name": "TabPanel",
                "info": { "tabs": { "active_index": 0 } },
                "children": [
                    { "panel_name": "dove.file", "children": [], "info": { "panel": { "path": "src/one.rs" } } },
                    { "panel_name": "dove.file", "children": [], "info": { "panel": { "path": "src/two.rs" } } },
                    { "panel_name": "dove.file", "children": [], "info": { "panel": { "path": "src/one.rs" } } }
                ]
            }
        }"#;
        let (version, files) = extract_older_layout_files(legacy_v1, CURRENT_LAYOUT_VERSION).unwrap();
        assert_eq!(version, 1);
        assert_eq!(files, vec![PathBuf::from("src/one.rs"), PathBuf::from("src/two.rs")]);
        // Current version returns None.
        assert!(extract_older_layout_files(&json, CURRENT_LAYOUT_VERSION).is_none());
    }

    #[test]
    fn move_pane_between_split_groups_collapses_emptied_split() {
        let mut tree = LayoutTree::new();
        let p1 = tree.open_file(PathBuf::from("one.rs"), false);
        let p2_rec = file_pane(&mut tree, "two.rs");
        let p2 = tree.split_horizontal(p1, p2_rec).unwrap();
        assert!(matches!(tree.center, LayoutNode::Split { .. }));

        tree.move_pane_to_group(p2, p1).unwrap();
        assert!(matches!(tree.center, LayoutNode::Tabs { ref tabs, .. } if tabs.len() == 2));
        assert_eq!(tree.focused_pane, Some(p2));
    }

    #[test]
    fn deep_nested_splits_stress_test() {
        let mut tree = LayoutTree::new();
        let mut last = tree.open_file(PathBuf::from("file_0.rs"), false);
        for i in 1..40 {
            let rec = file_pane(&mut tree, &format!("file_{i}.rs"));
            let axis = if i % 2 == 0 { SplitAxis::Horizontal } else { SplitAxis::Vertical };
            last = tree.split(last, axis, rec).unwrap();
        }
        assert_eq!(tree.all_panes().len(), 40);
        let rects = tree.visible_group_rects(Size::new(2000.0, 2000.0));
        assert_eq!(rects.len(), 40);
        // Every rect has positive area.
        for (_, r) in &rects {
            assert!(r.size.width > 0.0 && r.size.height > 0.0);
        }
        // Navigate around without panicking.
        for dir in [Direction::Left, Direction::Up, Direction::Right, Direction::Down] {
            let _ = tree.focus_direction(dir);
        }
        // Close half of the panes and ensure normalization keeps tree valid.
        let ids: Vec<PaneId> = tree.all_panes().iter().take(20).map(|p| p.id).collect();
        for id in ids {
            assert!(tree.close_tab(id).is_some());
        }
        assert_eq!(tree.all_panes().len(), 20);
        let json = tree.to_json().unwrap();
        let restored = LayoutTree::from_json(&json).unwrap();
        assert_eq!(restored.all_panes().len(), 20);
    }
}
