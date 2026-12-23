//! Vim modal states and their UI-agnostic metadata.

use dove_types::CursorShape;
use serde::{Deserialize, Serialize};

/// Modal state of [`crate::VimEngine`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VimMode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
    VisualBlock,
    Replace,
    OperatorPending,
}

impl VimMode {
    /// Context value emitted for keybinding predicates (`vim_mode == <value>`).
    pub const fn context_value(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Insert => "insert",
            Self::Visual => "visual",
            Self::VisualLine => "visual_line",
            Self::VisualBlock => "visual_block",
            Self::Replace => "replace",
            Self::OperatorPending => "operator",
        }
    }

    /// True whenever Vim holds modal control (every mode outside [`Self::Insert`]).
    pub const fn is_vim_control(self) -> bool {
        !matches!(self, Self::Insert)
    }

    /// True when OS text/dead-key input should be blocked so stray characters never leak
    /// into the buffer. Insert and Replace modes return `false` so IME composes freely.
    pub const fn blocks_text_input(self) -> bool {
        !matches!(self, Self::Insert | Self::Replace)
    }

    /// Visual caret shape for this mode.
    pub const fn cursor_shape(self) -> CursorShape {
        match self {
            Self::Insert => CursorShape::Bar,
            Self::Normal | Self::Visual | Self::VisualLine | Self::VisualBlock => CursorShape::Block,
            Self::Replace | Self::OperatorPending => CursorShape::Underline,
        }
    }

    /// Short human-readable badge label for editor status pills.
    pub const fn pill_label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Visual => "VISUAL",
            Self::VisualLine => "V-LINE",
            Self::VisualBlock => "V-BLOCK",
            Self::Replace => "REPLACE",
            Self::OperatorPending => "NORMAL",
        }
    }

    /// True when in any visual selection mode.
    pub const fn is_visual(self) -> bool {
        matches!(self, Self::Visual | Self::VisualLine | Self::VisualBlock)
    }
}
