//! Pure data types describing dove's workspace layout tree, docks, and panes.

use std::path::{Path, PathBuf};

use dove_types::{PaneId, Point, Rect, Size};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current persisted layout schema version.
pub const CURRENT_LAYOUT_VERSION: u32 = 2;

/// Semantic kind of a workspace pane, replacing runtime `AnyView` downcasts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PaneKind {
    File {
        path: PathBuf,
        #[serde(default)]
        markdown: bool,
    },
    Terminal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<String>,
    },
    Explorer,
    Git,
    Welcome,
    Agent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    Watch,
    Build,
    Problems,
    Tests,
    Flow,
    PullRequests,
    Debug,
    DebugConsole,
    Changes,
    Disassembly,
    Profiler,
    Team,
    Settings,
    Custom {
        panel_name: String,
        #[serde(default)]
        state: Value,
    },
}

impl PaneKind {
    /// Human-readable default title for this pane kind.
    pub fn default_title(&self) -> String {
        match self {
            Self::File { path, .. } => {
                path.file_name().map(|name| name.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "File".into())
            }
            Self::Terminal { shell } => shell.clone().unwrap_or_else(|| "Terminal".into()),
            Self::Explorer => "Files".into(),
            Self::Git => "Git".into(),
            Self::Welcome => "Welcome".into(),
            Self::Agent { .. } => "Agents".into(),
            Self::Watch => "Watch".into(),
            Self::Build => "Build".into(),
            Self::Problems => "Problems".into(),
            Self::Tests => "Tests".into(),
            Self::Flow => "Flow".into(),
            Self::PullRequests => "Pull requests".into(),
            Self::Debug => "Debug".into(),
            Self::DebugConsole => "Debug console".into(),
            Self::Changes => "Changes".into(),
            Self::Disassembly => "Disassembly".into(),
            Self::Profiler => "Profiler".into(),
            Self::Team => "Team".into(),
            Self::Settings => "Settings".into(),
            Self::Custom { panel_name, .. } => panel_name.clone(),
        }
    }

    /// Canonical panel name string used for legacy/adapter serialization.
    pub fn panel_name(&self) -> &str {
        match self {
            Self::File { .. } => "dove.file",
            Self::Terminal { .. } => "dove.terminal",
            Self::Explorer => "dove.sidebar",
            Self::Git => "dove.git",
            Self::Welcome => "dove.welcome",
            Self::Agent { .. } => "dove.agents-panel",
            Self::Watch => "dove.watch",
            Self::Build => "dove.build",
            Self::Problems => "dove.problems",
            Self::Tests => "dove.tests",
            Self::Flow => "dove.flow",
            Self::PullRequests => "dove.pull_requests",
            Self::Debug => "dove.debug",
            Self::DebugConsole => "dove.debug-console",
            Self::Changes => "dove.changes",
            Self::Disassembly => "dove.disasm",
            Self::Profiler => "dove.profile",
            Self::Team => "dove.team",
            Self::Settings => "dove.page.settings",
            Self::Custom { panel_name, .. } => panel_name.as_str(),
        }
    }

    /// File path if this pane represents an open file.
    pub fn file_path(&self) -> Option<&Path> {
        match self {
            Self::File { path, .. } => Some(path.as_path()),
            _ => None,
        }
    }

    /// Whether this pane represents a file editor or markdown preview.
    pub fn is_file(&self) -> bool {
        matches!(self, Self::File { .. })
    }
}

/// One tab/pane leaf inside a [`LayoutNode::Tabs`] group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneRecord {
    pub id: PaneId,
    pub kind: PaneKind,
    pub title: String,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub state: Value,
}

impl PaneRecord {
    pub fn new(id: PaneId, kind: PaneKind) -> Self {
        let title = kind.default_title();
        Self { id, kind, title, dirty: false, state: Value::Null }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn with_dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        self
    }

    pub fn with_state(mut self, state: Value) -> Self {
        self.state = state;
        self
    }
}

/// Summary of a pane produced purely from the layout model without UI downcasts.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneSummary {
    pub id: PaneId,
    pub kind: PaneKind,
    pub title: String,
    pub dirty: bool,
    pub region: LayoutRegion,
    pub active_in_group: bool,
}

/// Orientation of a [`LayoutNode::Split`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

/// Edge dock surrounding the workspace center.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockEdge {
    Left,
    Right,
    Bottom,
}

/// Region of a workspace where a layout tree lives.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutRegion {
    Center,
    Dock(DockEdge),
}

/// Cardinal direction for spatial pane navigation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Recursive workspace layout tree of splits and tab groups.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum LayoutNode {
    Split {
        axis: SplitAxis,
        ratios: Vec<f32>,
        children: Vec<LayoutNode>,
    },
    Tabs {
        #[serde(default)]
        active: usize,
        #[serde(default)]
        tabs: Vec<PaneRecord>,
    },
}

impl Default for LayoutNode {
    fn default() -> Self {
        Self::empty_tabs()
    }
}

impl LayoutNode {
    pub fn empty_tabs() -> Self {
        Self::Tabs { active: 0, tabs: Vec::new() }
    }

    pub fn single(pane: PaneRecord) -> Self {
        Self::Tabs { active: 0, tabs: vec![pane] }
    }

    pub fn tabs(tabs: Vec<PaneRecord>, active: usize) -> Self {
        let clamped = if tabs.is_empty() { 0 } else { active.min(tabs.len() - 1) };
        Self::Tabs { active: clamped, tabs }
    }

    pub fn split(axis: SplitAxis, ratios: Vec<f32>, children: Vec<LayoutNode>) -> Self {
        let mut node = Self::Split { axis, ratios, children };
        node.normalize_ratios();
        node
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Tabs { tabs, .. } => tabs.is_empty(),
            Self::Split { children, .. } => children.iter().all(Self::is_empty),
        }
    }

    pub fn pane_count(&self) -> usize {
        match self {
            Self::Tabs { tabs, .. } => tabs.len(),
            Self::Split { children, .. } => children.iter().map(Self::pane_count).sum(),
        }
    }

    pub fn max_pane_id(&self) -> u64 {
        match self {
            Self::Tabs { tabs, .. } => tabs.iter().map(|tab| tab.id.0).max().unwrap_or(0),
            Self::Split { children, .. } => children.iter().map(Self::max_pane_id).max().unwrap_or(0),
        }
    }

    pub fn visit_panes<'a>(&'a self, out: &mut Vec<&'a PaneRecord>) {
        match self {
            Self::Tabs { tabs, .. } => out.extend(tabs.iter()),
            Self::Split { children, .. } => {
                for child in children {
                    child.visit_panes(out);
                }
            }
        }
    }

    pub fn visit_summaries(&self, region: LayoutRegion, out: &mut Vec<PaneSummary>) {
        match self {
            Self::Tabs { active, tabs } => {
                for (ix, tab) in tabs.iter().enumerate() {
                    out.push(PaneSummary {
                        id: tab.id,
                        kind: tab.kind.clone(),
                        title: tab.title.clone(),
                        dirty: tab.dirty,
                        region,
                        active_in_group: ix == *active,
                    });
                }
            }
            Self::Split { children, .. } => {
                for child in children {
                    child.visit_summaries(region, out);
                }
            }
        }
    }

    pub fn find_pane(&self, id: PaneId) -> Option<&PaneRecord> {
        match self {
            Self::Tabs { tabs, .. } => tabs.iter().find(|tab| tab.id == id),
            Self::Split { children, .. } => children.iter().find_map(|child| child.find_pane(id)),
        }
    }

    pub fn find_pane_mut(&mut self, id: PaneId) -> Option<&mut PaneRecord> {
        match self {
            Self::Tabs { tabs, .. } => tabs.iter_mut().find(|tab| tab.id == id),
            Self::Split { children, .. } => children.iter_mut().find_map(|child| child.find_pane_mut(id)),
        }
    }

    pub fn contains_pane(&self, id: PaneId) -> bool {
        self.find_pane(id).is_some()
    }

    /// Active pane of the first non-empty tab group in tree order.
    pub fn first_active_pane(&self) -> Option<&PaneRecord> {
        match self {
            Self::Tabs { active, tabs } => tabs.get(*active).or_else(|| tabs.first()),
            Self::Split { children, .. } => children.iter().find_map(Self::first_active_pane),
        }
    }

    /// Normalize ratios on a split node so `ratios.len() == children.len()` and
    /// positive ratios sum to `1.0`.
    pub fn normalize_ratios(&mut self) {
        if let Self::Split { ratios, children, .. } = self {
            let count = children.len();
            if count == 0 {
                ratios.clear();
                return;
            }
            if ratios.len() != count || ratios.iter().any(|r| !r.is_finite() || *r <= 0.0) {
                let equal = 1.0 / count as f32;
                *ratios = vec![equal; count];
            } else {
                let sum: f32 = ratios.iter().sum();
                if sum > 0.0 && (sum - 1.0).abs() > 1e-4 {
                    for r in ratios.iter_mut() {
                        *r /= sum;
                    }
                }
            }
        }
    }

    /// Prune empty split branches, collapse single-child splits, flatten
    /// nested splits on the same axis, and clamp tab active indices.
    pub fn normalize(&mut self) {
        match self {
            Self::Tabs { active, tabs } => {
                if tabs.is_empty() {
                    *active = 0;
                } else if *active >= tabs.len() {
                    *active = tabs.len() - 1;
                }
            }
            Self::Split { axis, ratios, children } => {
                let axis_copy = *axis;
                for child in children.iter_mut() {
                    child.normalize();
                }

                // Ensure ratios match children length before pruning so remaining ratios stay proportional.
                if ratios.len() != children.len() {
                    let n = children.len().max(1);
                    *ratios = vec![1.0 / n as f32; children.len()];
                }

                // Drop empty children and flatten same-axis child splits.
                let mut new_children = Vec::with_capacity(children.len());
                let mut new_ratios = Vec::with_capacity(children.len());
                for (child, ratio) in std::mem::take(children).into_iter().zip(std::mem::take(ratios)) {
                    if child.is_empty() {
                        continue;
                    }
                    let weight = if ratio.is_finite() && ratio > 0.0 { ratio } else { 1.0 };
                    match child {
                        Self::Split { axis: child_axis, ratios: child_ratios, children: grand_children } if child_axis == axis_copy => {
                            let child_sum: f32 = child_ratios.iter().copied().filter(|r| r.is_finite() && *r > 0.0).sum();
                            let fallback = 1.0 / grand_children.len().max(1) as f32;
                            for (idx, gc) in grand_children.into_iter().enumerate() {
                                let cr = child_ratios.get(idx).copied().filter(|r| r.is_finite() && *r > 0.0).unwrap_or(fallback);
                                let scaled = if child_sum > 0.0 { weight * (cr / child_sum) } else { weight * fallback };
                                new_children.push(gc);
                                new_ratios.push(scaled);
                            }
                        }
                        other => {
                            new_children.push(other);
                            new_ratios.push(weight);
                        }
                    }
                }

                if new_children.is_empty() {
                    *self = Self::empty_tabs();
                } else if new_children.len() == 1 {
                    *self = new_children.pop().unwrap();
                } else {
                    *children = new_children;
                    *ratios = new_ratios;
                    self.normalize_ratios();
                }
            }
        }
    }

    /// Compute 2D layout rectangles for every active tab group leaf within `bounds`.
    pub fn group_rects(&self, bounds: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            Self::Tabs { active, tabs } => {
                if let Some(pane) = tabs.get(*active).or_else(|| tabs.first()) {
                    out.push((pane.id, bounds));
                }
            }
            Self::Split { axis, ratios, children } => {
                if children.is_empty() {
                    return;
                }
                let count = children.len();
                let valid = ratios.len() == count && ratios.iter().all(|r| r.is_finite() && *r > 0.0);
                let total: f32 = if valid { ratios.iter().sum() } else { count as f32 };
                let mut offset = 0.0_f32;
                for (ix, child) in children.iter().enumerate() {
                    let frac = if valid { ratios[ix] / total } else { 1.0 / total };
                    let child_bounds = match axis {
                        SplitAxis::Horizontal => {
                            let width = bounds.size.width * frac;
                            let rect =
                                Rect::new(Point::new(bounds.origin.x + offset, bounds.origin.y), Size::new(width, bounds.size.height));
                            offset += width;
                            rect
                        }
                        SplitAxis::Vertical => {
                            let height = bounds.size.height * frac;
                            let rect =
                                Rect::new(Point::new(bounds.origin.x, bounds.origin.y + offset), Size::new(bounds.size.width, height));
                            offset += height;
                            rect
                        }
                    };
                    child.group_rects(child_bounds, out);
                }
            }
        }
    }
}

/// State of one collapsible edge dock (`Left`, `Right`, or `Bottom`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockState {
    #[serde(default)]
    pub open: bool,
    pub size: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dragged_ratio: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<LayoutNode>,
}

impl DockState {
    pub fn closed(default_size: f32) -> Self {
        Self { open: false, size: default_size, dragged_ratio: None, root: None }
    }

    pub fn open_with(size: f32, root: LayoutNode) -> Self {
        Self { open: true, size, dragged_ratio: None, root: Some(root) }
    }

    pub fn is_empty(&self) -> bool {
        self.root.as_ref().is_none_or(LayoutNode::is_empty)
    }
}

/// Workspace-level dock placement flags.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DockArrangement {
    #[serde(default)]
    pub bottom_beside: bool,
    #[serde(default)]
    pub bottom_maximized: bool,
}
