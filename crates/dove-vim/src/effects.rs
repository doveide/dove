//! Effects and dispatch outcomes returned by [`crate::VimEngine`].

use std::ops::Range;

use dove_types::CursorShape;
use serde::{Deserialize, Serialize};

use crate::VimMode;

/// Outcome of feeding a keystroke into [`crate::VimEngine`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum FeedResult {
    /// Vim consumed the keystroke; the host must stop propagation and prevent default text input.
    Handled,
    /// Vim did not claim the keystroke; let it fall through to the editor or app keybindings
    /// (for example, idle Normal-mode Escape or app-level chords like `Ctrl+K`).
    Unhandled,
}

/// Pure, renderer-agnostic effect emitted by [`crate::VimEngine`] for the host adapter to apply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VimEffect {
    /// Replace UTF-8 byte `range` with `text`.
    Edit { range: Range<usize>, text: String },
    /// Replace all editor selections (index 0 is the active selection; `start > end` denotes a
    /// reversed selection where the caret sits at `end` of the input range, i.e. the lower offset).
    SetSelections { selections: Vec<Range<usize>>, preferred_column: Option<usize>, preserve_zero_width: bool },
    /// Open an explicit atomic undo transaction (e.g. start of an Insert session).
    BeginUndoGroup,
    /// Close the matching atomic undo transaction (e.g. leaving Insert/Replace mode).
    CommitUndoGroup,
    /// Prevent subsequent edits from coalescing into the previous undo transaction.
    BreakUndoCoalescing,
    /// Undo one transaction.
    Undo,
    /// Redo one transaction.
    Redo,
    /// Update the visual caret shape.
    SetCursorShape(CursorShape),
    /// Block (`true`) or allow (`false`) OS text/dead-key input on the editor.
    SetBlockTextInput(bool),
    /// Notify the host that the Vim mode changed.
    ModeChanged(VimMode),
    /// Briefly flash yanked byte ranges in the editor.
    HighlightYank { ranges: Vec<Range<usize>>, duration_ms: u32 },
    /// Record text into a Vim register.
    SetRegister { name: char, text: String, linewise: bool },
    /// Copy text to the OS system clipboard.
    YankToSystemClipboard { text: String },
    /// Ask the host to arm a mapping/sequence timeout (the engine never owns a timer).
    ArmTimeout { ms: u32 },
    /// Dispatch a named dove command (e.g. `dove::ToggleComments`, `dove::SaveFile`).
    AppCommand { action: String, args: Option<serde_json::Value>, range: Option<Range<usize>> },
}

/// Construct a one-element `Vec<Range<usize>>` without triggering `clippy::single_range_in_vec_init`.
pub(crate) fn one_range(range: Range<usize>) -> Vec<Range<usize>> {
    vec![range]
}
