use super::*;
use crate::input::EditorMode;
use std::ops::Range;

use gpui::Task;
use lsp_types::{CompletionItem, Hover};

/// dove patch (completion): one row of the completion menu, an item that
/// matched the typed word.
#[derive(Clone, Debug)]
pub struct CompletionMatch {
    pub item: Rc<CompletionItem>,
    /// Byte ranges into `item.label` to paint as matched.
    pub highlights: Vec<Range<usize>>,
}

#[derive(Clone, Debug, Default)]
pub struct CompletionMenuState {
    pub open: bool,
    /// Where the word the menu completes starts.
    pub trigger_start_offset: Option<usize>,
    /// The text from `trigger_start_offset` to the caret.
    pub query: String,
    /// dove patch (completion): the items that match `query`, best first.
    pub items: Vec<CompletionMatch>,
    /// dove patch (completion): the highlighted row, see
    /// [`InputBaseState::set_completion_selection`].
    pub selected: usize,
    revision: u64,
    pub(super) session: CompletionSession,
}

impl CompletionMenuState {
    /// Bumped whenever the content changes.
    ///
    /// A renderer that mirrors this menu compares revisions to decide whether
    /// to rebuild, so it never has to compare the item list itself.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

#[derive(Clone, Debug, Default)]
pub struct CodeActionMenuState {
    pub open: bool,
    pub items: Vec<CodeActionItem>,
    revision: u64,
}

impl CodeActionMenuState {
    /// Bumped whenever the content changes. See [`CompletionMenuState::revision`].
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

#[derive(Clone, Debug)]
pub struct HoverPopoverState {
    pub symbol_range: Range<usize>,
    pub hover: Hover,
}

pub(crate) struct ContextMenuContent {
    pub(crate) completion: CompletionMenuState,
    pub(crate) code_action: CodeActionMenuState,
    /// dove patch (completion): the pending completion request.
    pub(crate) completion_task: Task<()>,
}

impl Default for ContextMenuContent {
    fn default() -> Self {
        Self {
            completion: CompletionMenuState::default(),
            code_action: CodeActionMenuState::default(),
            completion_task: Task::ready(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOverlayKind {
    Completion,
    CodeAction,
}

impl InputBaseState<EditorMode> {
    /// Show `items` as the completion menu for the word starting at
    /// `trigger_start_offset`, filtered and ranked by `query`.
    pub fn present_completion_items(
        &mut self,
        trigger_start_offset: usize,
        query: impl Into<String>,
        items: Vec<CompletionItem>,
        cx: &mut Context<Self>,
    ) {
        // dove patch (completion): the items start a session like a response.
        self.start_completion_session(trigger_start_offset, false, cx);
        let cursor = self.cursor();
        let position = self.text.offset_to_position(cursor);
        self.store_completion_response(items, false, cursor, position);
        self.refilter_completions(query.into(), cx);
    }

    pub fn present_code_actions(&mut self, items: Vec<CodeActionItem>, cx: &mut Context<Self>) {
        self.extras.context_menu_content.code_action.items = items;
        self.extras.context_menu_content.code_action.open = !self
            .extras
            .context_menu_content
            .code_action
            .items
            .is_empty();
        self.extras.context_menu_content.code_action.bump();
        cx.notify();
    }

    pub fn present_hover(
        &mut self,
        symbol_range: Range<usize>,
        hover: Hover,
        cx: &mut Context<Self>,
    ) {
        self.extras.hover_popover = Some(HoverPopoverState {
            symbol_range,
            hover,
        });
        cx.notify();
    }

    pub fn present_diagnostic(
        &mut self,
        diagnostic: crate::input::DiagnosticEntry,
        cx: &mut Context<Self>,
    ) {
        self.diagnostic_popover = Some(Rc::new(diagnostic));
        cx.notify();
    }

    pub fn clear_diagnostic_popover(&mut self, cx: &mut Context<Self>) {
        if self.diagnostic_popover.take().is_some() {
            cx.notify();
        }
    }

    pub fn route_overlay_action(
        &mut self,
        action: Box<dyn gpui::Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_action_for_context_menu(action, window, cx)
    }

    pub fn set_overlay_action_handler(
        &mut self,
        handler: impl Fn(
            InputOverlayKind,
            Box<dyn gpui::Action>,
            &mut Window,
            &mut Context<InputBaseState<EditorMode>>,
        ) -> bool
        + 'static,
    ) {
        self.overlay_action_handler = Some(Rc::new(handler));
    }

    pub fn has_overlay_action_handler(&self) -> bool {
        self.overlay_action_handler.is_some()
    }

    pub fn dismiss_completion_overlay(&mut self, cx: &mut Context<Self>) {
        if self.extras.context_menu_content.completion.open {
            self.extras.context_menu_content.completion.open = false;
            cx.notify();
        }
    }

    pub fn dismiss_code_action_overlay(&mut self, cx: &mut Context<Self>) {
        if self.extras.context_menu_content.code_action.open {
            self.extras.context_menu_content.code_action.open = false;
            cx.notify();
        }
    }

    /// Insert a completion item the way VS Code does: its text edit, or its
    /// insert text / label over `fallback_range` (the word typed so far),
    /// at every cursor, with its additional text edits (auto-imports) in the
    /// same undo step. Snippet items expand their tabstops; continuation lines
    /// take the indentation of the line unless the item asks for `asIs`.
    ///
    /// Item ranges are in the current document's editor coordinates.
    pub fn insert_completion(
        &mut self,
        item: &CompletionItem,
        fallback_range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // dove patch (completion): snippets, additional edits, multi-cursor.
        let unresolved = self.completion_accepting(item, cx);
        let to_range = |range: &lsp_types::Range| {
            let start = self.text.position_to_offset(&range.start);
            let end = self.text.position_to_offset(&range.end);
            start.min(end)..start.max(end)
        };
        let (range, text) = match item.text_edit.as_ref() {
            Some(lsp_types::CompletionTextEdit::Edit(edit)) => {
                (to_range(&edit.range), edit.new_text.as_str())
            }
            // VS Code's default insert mode: the text replaces what was typed,
            // not the rest of the word after the cursor.
            Some(lsp_types::CompletionTextEdit::InsertAndReplace(edit)) => {
                (to_range(&edit.insert), edit.new_text.as_str())
            }
            None => {
                let end = fallback_range.end.min(self.text.len());
                (
                    fallback_range.start.min(end)..end,
                    item.insert_text.as_deref().unwrap_or(&item.label),
                )
            }
        };
        let additional = item
            .additional_text_edits
            .iter()
            .flatten()
            .map(|edit| (to_range(&edit.range), edit.new_text.clone()))
            .collect();
        if unresolved {
            self.resolve_accepted_completion(item, range.start, window, cx);
        }
        self.insert_snippet(
            crate::input::snippet_session::SnippetInsertion {
                range,
                text,
                is_snippet: item.insert_text_format == Some(lsp_types::InsertTextFormat::SNIPPET),
                adjust_indentation: item.insert_text_mode != Some(lsp_types::InsertTextMode::AS_IS),
                additional,
            },
            window,
            cx,
        );
        self.focus(window, cx);
        self.completion_accepted_hook(item, window, cx);
    }

    #[doc(hidden)]
    pub fn completion_menu_state(&self) -> &CompletionMenuState {
        &self.extras.context_menu_content.completion
    }

    #[doc(hidden)]
    pub fn code_action_menu_state(&self) -> &CodeActionMenuState {
        &self.extras.context_menu_content.code_action
    }

    pub fn hover_popover(&self) -> Option<&HoverPopoverState> {
        self.extras.hover_popover.as_ref()
    }

    pub fn dismiss_lsp_overlays(&mut self, cx: &mut Context<Self>) {
        self.hide_context_menu(cx);
        self.clear_hover_state(cx);
    }
}
