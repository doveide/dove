//! Text input: the shared editing engine and the three states built on it.
//!
//! Nothing here should be `pub` unless it is reachable from outside the crate.
//! A `pub` on an item behind a private module says something the module path
//! contradicts, and it hides the real API surface from anyone reading it.
#![warn(unreachable_pub)]

use gpui::App;

/// Character used by masked editor modes.
pub(crate) const MASK_CHAR: char = '•';

#[path = "editor/auto_close.rs"]
mod auto_close;
mod base;
#[path = "base/blink_cursor.rs"]
pub(crate) mod blink_cursor;
#[path = "base/change.rs"]
mod change;
#[path = "base/cursor.rs"]
mod cursor;
#[path = "editor/decorations.rs"]
mod decorations;
// dove patch (line gaps)
#[path = "editor/line_gaps.rs"]
mod line_gaps;
pub use line_gaps::LineGap;
pub(crate) use line_gaps::{GapRow, GapRows};
// dove patch (line margin)
#[path = "editor/line_margin.rs"]
mod line_margin;
pub use line_margin::{LineMargin, MarginLine};
// dove patch (editor gutter)
#[path = "editor/gutter_geometry.rs"]
mod gutter_geometry;
pub use gutter_geometry::GutterGeometry;
pub(crate) use gutter_geometry::{NO_STRIP, number_digits};
#[path = "editor/diagnostics.rs"]
mod diagnostics;
#[path = "editor/display_map/mod.rs"]
mod display_map;
mod editor;
#[path = "base/element.rs"]
mod element;
#[path = "editor/highlighting.rs"]
mod highlighting;
#[path = "editor/indent.rs"]
mod indent;
#[path = "base/inline_tokens.rs"]
mod inline_tokens;
mod input;
// dove patch (input motion): caret glide, smooth scrolling, typing fade.
#[path = "base/motion.rs"]
mod input_motion;
#[path = "base/token_presentation.rs"]
mod token_presentation;
pub use inline_tokens::{InlineToken, InlineTokenError, InlineTokenSpan, InputContent};
pub(crate) use token_presentation::InlineTokenPresentation;
pub use token_presentation::{
    InlineTokenClickEvent, InlineTokenClickListener, InlineTokenContext, InlineTokenHoverEvent,
    InlineTokenHoverListener, InlineTokenRenderer,
};
#[path = "base/kind.rs"]
mod kind;
#[path = "editor/language.rs"]
mod language;
#[path = "editor/language_config.rs"]
pub mod language_config;
#[path = "base/layout.rs"]
mod layout;
#[path = "editor/lsp/mod.rs"]
mod lsp;
#[path = "base/mask_pattern.rs"]
mod mask_pattern;
#[path = "base/mode.rs"]
mod mode;
#[path = "base/movement.rs"]
mod movement;
#[path = "base/native.rs"]
mod native;
#[path = "base/rope_ext.rs"]
mod rope_ext;
mod scrollbar_presentation;
#[path = "editor/search.rs"]
mod search;
#[path = "base/selection.rs"]
mod selection;
// dove patch (completion)
#[path = "editor/snippet.rs"]
mod snippet;
#[path = "editor/snippet_session.rs"]
mod snippet_session;
#[path = "base/state.rs"]
mod state;
#[path = "base/tab_stops.rs"]
mod tab_stops;
mod textarea;
pub use scrollbar_presentation::{EditorScrollbarContext, EditorScrollbarRenderer};
#[path = "base/touch.rs"]
mod touch;
#[path = "base/undo_manager.rs"]
mod undo_manager;

pub(crate) fn init(cx: &mut App) {
    state::init(cx);
}

pub use crate::number_input::{NumberInputEvent, NumberStep};
pub use base::{InputBase, InputContextMenuCapabilities, InputStyles};
pub use blink_cursor::CursorBlink;
pub use cursor::Selection;
pub use decorations::{
    GutterDecoration, GutterDecorationCollection, LineAnnotation, LineAnnotationClickHandler,
    LineAnnotationCollection,
    OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane,
    RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, TextDecoration,
    TextDecorationCollection,
};
// dove patch (debug gutter)
pub use decorations::{
    DebugLaneClick, DebugLaneClickHandler, DebugLaneTooltip, DebugMark, DebugMarkCollection,
    DebugMarkKind, InlineValue, InlineValueCollection,
};
// dove patch (line backgrounds)
pub use decorations::{LineBackground, LineBackgroundCollection};
pub use diagnostics::{
    Diagnostic, DiagnosticEntry, DiagnosticRelatedInformation, DiagnosticSet, DiagnosticSeverity,
    DiagnosticSummary, DiagnosticTag, RelatedInformation,
};
pub use display_map::{BufferPoint, DisplayMap, DisplayPoint, FoldRange, WrappingIndent};
pub use editor::{Editor, EditorState};
pub use highlighting::{
    DiagnosticColors, FoldIconRenderer, FoldPlaceholderRenderer, HighlightStyleResolver,
    InputEditorStyle, InputHighlighter, InputHighlighterFactory, SharedHighlightStyleResolver,
    SyntaxContext, SyntaxContextProvider,
};
// dove patch (vim hooks)
pub use highlighting::SyntaxObjectKind;
pub use indent::TabSize;
pub use input::{Input, InputState};
pub use input_motion::InputMotion;
pub use kind::{
    EditorExtras, EditorMode, InputExtras, InputMode, InputModeKind, MultiLineMode, TextareaMode,
};
pub(crate) use language::EditorLanguage;
pub use language::{LanguageProvider, set_language_config, set_language_provider};
pub(crate) use language_config::LanguageConfig;
pub use language_config::{AutoClosingPair, BracketPair, IndentationRules};
pub use lsp::{
    CodeActionItem, CodeActionMenuState, CodeActionProvider, CompletionMatch,
    CompletionMenuOptions, CompletionMenuState, CompletionProvider, DefinitionProvider,
    DocumentColorProvider, DocumentRangeSemanticTokensProvider, FuzzyMatch, HoverPopoverState,
    HoverProvider, InputOverlayKind, Lsp, ShowDocumentHandler, fuzzy_match, score_completion,
};
// dove patch (inline hint)
pub use lsp::InlineCompletionHint;
pub use lsp_types::Position;
pub use mask_pattern::MaskPattern;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use native::set_text_content_type;
pub use native::{NativeMenu, NativeMenuItem};
pub use rope_ext::{InputEdit, Point, RopeExt, RopeLines};
// dove patch (large file perf): expose `RopeBuilder` so large files stream
// directly into a `Rope` off the UI thread without a contiguous `String` copy.
pub use ropey::{Rope, RopeBuilder};
pub use search::{SearchMatcher, SearchSession};
pub use state::*;
pub use textarea::{Textarea, TextareaState};
