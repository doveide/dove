//! Thin GPUI adapter layer bridging the 100% GPUI-free [`dove_vim`] engine onto
//! `gpui-base`'s editor and textarea adapter hooks.
//!
//! All modal editing logic lives in `crates/dove-vim`. This module only translates
//! GPUI keystrokes, reads buffer state from `EditorState` / `TextareaState`, applies
//! [`dove_vim::VimEffect`] batches atomically, and builds dynamic GPUI [`KeyContext`]s.

use dove_types::CursorShape as DoveCursorShape;
use dove_vim::{SyntaxObjectKind as DoveSyntaxObjectKind, VimKey, VimShared};
use gpui_kit::component::input::{CursorShape as GpuiCursorShape, SyntaxObjectKind as GpuiSyntaxObjectKind};
use gpui_kit::*;

use crate::types_compat;

mod adapter;
pub mod settings;

pub use adapter::GpuiEditorAdapter;

/// Process-wide Vim configuration flag, user mappings, and shared registers/marks/jump list
/// across open panes.
#[derive(Default)]
pub struct GlobalVimShared {
    pub enabled: bool,
    pub shared: VimShared,
    pub last_system_clipboard: Option<String>,
    pub last_diagnostics: Vec<String>,
}

impl Global for GlobalVimShared {}

/// Initialize the global Vim state on GPUI's `App` and load initial Vim settings and mappings.
pub fn init(cx: &mut App) {
    if cx.try_global::<GlobalVimShared>().is_none() {
        cx.set_global(GlobalVimShared::default());
    }
    settings::sync(cx);
}

/// Whether Vim modal editing is currently enabled globally.
pub fn is_vim_enabled(cx: &App) -> bool {
    cx.try_global::<GlobalVimShared>().is_some_and(|g| g.enabled)
}

/// Enable or disable Vim modal editing globally.
pub fn set_vim_enabled(enabled: bool, cx: &mut App) {
    cx.default_global::<GlobalVimShared>().enabled = enabled;
}

/// Convert renderer-agnostic [`dove_types::CursorShape`] into `gpui-base`'s [`GpuiCursorShape`].
pub const fn cursor_shape_to_gpui(shape: DoveCursorShape) -> GpuiCursorShape {
    match shape {
        DoveCursorShape::Bar => GpuiCursorShape::Bar,
        DoveCursorShape::Block => GpuiCursorShape::Block,
        DoveCursorShape::Underline => GpuiCursorShape::Underline,
        DoveCursorShape::HollowBlock => GpuiCursorShape::HollowBlock,
    }
}

/// Convert `gpui-base`'s [`GpuiCursorShape`] back into [`dove_types::CursorShape`].
pub const fn cursor_shape_from_gpui(shape: GpuiCursorShape) -> DoveCursorShape {
    match shape {
        GpuiCursorShape::Bar => DoveCursorShape::Bar,
        GpuiCursorShape::Block => DoveCursorShape::Block,
        GpuiCursorShape::Underline => DoveCursorShape::Underline,
        GpuiCursorShape::HollowBlock => DoveCursorShape::HollowBlock,
    }
}

/// Convert [`dove_vim::SyntaxObjectKind`] into `gpui-base`'s [`GpuiSyntaxObjectKind`].
pub const fn syntax_object_to_gpui(kind: DoveSyntaxObjectKind) -> GpuiSyntaxObjectKind {
    match kind {
        DoveSyntaxObjectKind::Function => GpuiSyntaxObjectKind::Function,
        DoveSyntaxObjectKind::Class => GpuiSyntaxObjectKind::Class,
        DoveSyntaxObjectKind::Argument => GpuiSyntaxObjectKind::Argument,
        DoveSyntaxObjectKind::Scope => GpuiSyntaxObjectKind::Scope,
    }
}

/// Translate a GPUI [`Keystroke`] into a [`VimKey`] via [`types_compat::keystroke_from_gpui`].
pub fn vim_key_from_gpui(ks: &Keystroke) -> Option<VimKey> {
    let dove_ks = types_compat::keystroke_from_gpui(ks);
    VimKey::from_keystroke(&dove_ks)
}
