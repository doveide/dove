//! GPUI-free workspace layout model for dove.
//!
//! # Architectural rule
//!
//! `dove-layout` is intentionally **100% GPUI-free**: it depends only on
//! `dove-types`, `serde`, `serde_json`, and `anyhow`. Renderer adapters that
//! project [`LayoutTree`] onto GPUI's `DockArea` live strictly in `crates/dove`
//! (`src/layout_compat.rs`).

pub mod model;
pub mod tree;

pub use model::{
    CURRENT_LAYOUT_VERSION, Direction, DockArrangement, DockEdge, DockState, LayoutNode, LayoutRegion, PaneKind, PaneRecord, PaneSummary,
    SplitAxis,
};
pub use tree::{LayoutTree, WorkspaceModel, extract_older_layout_files};
