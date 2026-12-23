//! UI-agnostic primitive value types shared across dove's core crates.
//!
//! # Architectural rule
//!
//! `dove-types` is intentionally **100% GPUI-free** (pure Rust + `serde`).
//! Core domain crates (`dove-config`, `dove-theme`, `dove-editor`, `dove-vim`,
//! `dove-terminal-core`, `dove-app`, `dove-layout`) depend on `dove-types` and
//! `dove-scheduler` rather than `gpui`, `gpui-kit`, `gpui-base`, or
//! `gpui-component`. Conversions to renderer-specific types live strictly in
//! `crates/dove` (or a future graphics backend crate).

pub mod color;
pub mod editor;
pub mod geometry;
pub mod input;

pub use color::{Color, ColorParseError, FontStyle, FontWeight, HighlightStyle, Hsla, Oklab, Oklch, Rgba, UnderlineStyle, best_foreground};
pub use editor::{BufferId, CursorShape, PaneId, TabId, TextPoint, TextRange};
pub use geometry::{Point, Rect, Size};
pub use input::{CommandId, KeyBindingContextPredicate, KeyContext, Keystroke, KeystrokeParseError, Modifiers, PredicateParseError};
