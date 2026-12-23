mod clear_button;
mod content_type;
mod input;
mod token;
pub use gpui_base::input::{
    ActivateToken, InlineToken, InlineTokenClickEvent, InlineTokenContext, InlineTokenError,
    InlineTokenHoverEvent, InlineTokenSpan, InputContent,
};
pub use token::InputToken;
pub mod language_config;
mod number_input;
mod otp_input;
mod overlay;
pub(crate) mod popovers;
mod search;
mod syntax_context;

pub(crate) use clear_button::*;
pub use content_type::*;
#[cfg(not(feature = "tree-sitter"))]
pub struct Tree;
pub use gpui_base::input::CursorBlink;
// dove patch (input motion)
pub use gpui_base::input::InputMotion;
// dove patch (debug gutter)
pub use gpui_base::input::{
    DebugLaneClick, DebugLaneClickHandler, DebugLaneTooltip, DebugMark, DebugMarkCollection,
    DebugMarkKind, InlineValue, InlineValueCollection,
};
// dove patch (line backgrounds)
pub use gpui_base::input::{LineBackground, LineBackgroundCollection};
// dove patch (line gaps)
pub use gpui_base::input::LineGap;
// dove patch (line margin)
pub use gpui_base::input::{LineMargin, MarginLine};
// dove patch (editor gutter)
pub use gpui_base::input::{EditorScrollbarContext, EditorScrollbarRenderer, GutterGeometry};
// dove patch (completion look)
pub use popovers::CompletionLook;
// dove patch (large file perf)
pub use gpui_base::input::RopeBuilder;
// dove patch (inline hint)
pub use gpui_base::input::InlineCompletionHint;
// dove patch (vim hooks)
pub use gpui_base::input::{CursorShape, SyntaxObjectKind};
/// The shared editing engine. Internal to the framework: components reach it
/// through the concrete state of their control, never across the public API.
pub(crate) use gpui_base::input::InputBaseState;
pub use gpui_base::input::{
    Backspace, BufferPoint, CodeActionItem, CodeActionProvider, CompletionMatch,
    CompletionMenuOptions, CompletionProvider, Copy, Cut, DefinitionProvider, Delete,
    DeleteToBeginningOfLine, DeleteToEndOfLine, DeleteToNextWordEnd, DeleteToPreviousWordStart,
    DisplayMap, DisplayPoint, DocumentColorProvider, DocumentRangeSemanticTokensProvider,
    EditorState, Enter, Escape, FoldRange, GoToDefinition, GutterDecoration,
    GutterDecorationCollection, HighlightStyleResolver, HoverPopoverState, HoverProvider, Indent,
    IndentInline, InputEdit, InputEditsEvent, InputEvent, InputHighlighter,
    InputHighlighterFactory, InputState, Lsp, MaskPattern, MoveDown, MoveEnd, MoveHome, MoveLeft,
    MovePageDown, MovePageUp, MoveRight, MoveToEnd, MoveToEndOfLine, MoveToNextWord,
    MoveToPreviousWord, MoveToStart, MoveToStartOfLine, MoveUp, Outdent, OutdentInline,
    OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane, Paste, Point,
    PrepaintCaretGeometry, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Redo,
    Replace, Rope, RopeExt, RopeLines, Search, SelectAll, SelectToEnd, SelectToEndOfLine,
    SelectToNextWordEnd, SelectToPreviousWordStart, SelectToStart, SelectToStartOfLine, Selection,
    ShowCharacterPalette, ShowCompletions, ShowDocumentHandler, TabSize, TextDecoration,
    TextDecorationCollection, TextareaState, ToggleCodeActions, Undo, WrappingIndent,
};
pub use gpui_base::input::{EditorMode, InputMode, InputModeKind, TextareaMode};
#[doc(hidden)]
mod editor;
mod group;
mod state;
mod textarea;
pub use editor::Editor;
pub use gpui_base::input::{
    AutoClosingPair, BracketPair, IndentationRules, LanguageProvider, SyntaxContext,
    SyntaxContextProvider, set_language_config, set_language_provider,
};
pub use group::*;
pub use input::*;
pub use lsp_types::Position;
pub use number_input::{NumberInput, NumberInputEvent, NumberStep, StepAction};
pub use otp_input::*;
pub use state::AnyInputState;
pub use textarea::Textarea;

pub(crate) fn init(cx: &mut gpui::App) {
    language_config::init(cx);
}
