use crate::input::{EditorMode, RopeExt};
use anyhow::Result;
use gpui::{App, Context, Hsla, Pixels, SharedString, Task, Window, px};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, InlineCompletionContext, InlineCompletionItem,
    InlineCompletionResponse, InlineCompletionTriggerKind, Position,
};
use ropey::Rope;
use std::{borrow::Cow, ops::Range, rc::Rc, time::Duration};

use super::CompletionMatch;
use super::completion_filter::{RecentCompletions, initial_selection, rank_completions};
use crate::input::{InputBaseState, ShowCompletions};

/// Default debounce duration for inline completions.
const DEFAULT_INLINE_COMPLETION_DEBOUNCE: Duration = Duration::from_millis(300);

/// Display options for the LSP completion popover.
///
/// Accessed through [`super::Lsp::completion_menu`] so embedders can tweak the
/// popover without growing the [`InputBaseState`] API.
///
/// ```
/// use gpui_base::input::CompletionMenuOptions;
/// let options = CompletionMenuOptions {
///     max_width: gpui::px(480.),
/// };
/// let _copied = options;
/// let _again = options;
/// ```
#[derive(Debug, Clone, Copy)]
pub struct CompletionMenuOptions {
    /// Maximum width of the popover.
    ///
    /// Defaults to 320 px, which is fine for most identifiers but can
    /// truncate longer labels. Widen this when hosting an editor that
    /// surfaces long completion labels.
    pub max_width: Pixels,
}

impl Default for CompletionMenuOptions {
    fn default() -> Self {
        Self {
            max_width: px(320.),
        }
    }
}

/// A trait for providing code completions based on the current input state and context.
///
/// dove patch (completion): the editor asks [`Self::completions`] once per
/// word (or trigger character, or explicit request) and filters and ranks the
/// returned list itself on later keystrokes; it asks again only when the
/// response was marked `isIncomplete`.
pub trait CompletionProvider {
    /// Fetches completions based on the given byte offset.
    ///
    /// - The `offset` is in bytes of current cursor.
    /// - `trigger` is `Invoked` for typing an identifier or an explicit
    ///   request, `TriggerCharacter` (with the character) after a character
    ///   [`Self::is_completion_trigger`] accepted, and
    ///   `TriggerForIncompleteCompletions` when refreshing an incomplete list.
    ///
    /// textDocument/completion
    ///
    /// https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_completion
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>>;

    /// Fetches an inline completion suggestion for the given position.
    ///
    /// This is called after a debounce period when the user stops typing.
    /// The provider can analyze the text and cursor position to determine
    /// what inline completion suggestion to show.
    ///
    ///
    /// # Arguments
    /// * `rope` - The current text content
    /// * `offset` - The cursor position in bytes
    ///
    /// textDocument/inlineCompletion
    ///
    /// https://microsoft.github.io/language-server-protocol/specifications/lsp/3.18/specification/#textDocument_inlineCompletion
    fn inline_completion(
        &self,
        _rope: &Rope,
        _offset: usize,
        _trigger: InlineCompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<InlineCompletionResponse>> {
        Task::ready(Ok(InlineCompletionResponse::Array(vec![])))
    }

    /// Returns the debounce duration for inline completions.
    ///
    /// Default: 300ms
    #[inline]
    fn inline_completion_debounce(&self) -> Duration {
        DEFAULT_INLINE_COMPLETION_DEBOUNCE
    }

    /// Fills in the lazily computed parts of `item` (documentation, detail,
    /// additional edits) when the menu highlights it. The item is the one
    /// [`Self::completions`] returned, with its ranges moved to the current
    /// document; the answer's ranges are read in the current document too.
    /// Defaults to the item as is.
    ///
    /// completionItem/resolve
    ///
    /// https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#completionItem_resolve
    fn resolve_completion(&self, item: CompletionItem, _cx: &mut App) -> Task<Result<CompletionItem>> {
        Task::ready(Ok(item))
    }

    /// Called after `item` was inserted, e.g. to run its `command`.
    fn completion_accepted(&self, _item: &CompletionItem, _window: &mut Window, _cx: &mut App) {}

    /// Whether typing `new_text`, which now starts at `offset`, should ask
    /// for completions. Asked only when no completion session continues: an
    /// identifier character that starts a word, or any other character.
    ///
    /// This is called on the main thread.
    fn is_completion_trigger(&self, offset: usize, new_text: &str, cx: &mut App) -> bool;
}

pub(crate) struct InlineCompletion {
    /// Completion item to display as an inline completion suggestion
    pub(crate) item: Option<InlineCompletionItem>,
    /// Task for debouncing inline completion requests
    pub(crate) task: Task<Result<InlineCompletionResponse>>,
}

impl Default for InlineCompletion {
    fn default() -> Self {
        Self {
            item: None,
            task: Task::ready(Ok(InlineCompletionResponse::Array(vec![]))),
        }
    }
}

/// dove patch (inline hint): how the app draws an inline suggestion: the
/// ghost text's colour, and the hint after it ("Tab accept") with the key
/// in a small box.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineCompletionHint {
    pub ghost: Hsla,
    pub key: SharedString,
    pub key_font: SharedString,
    pub key_text: Hsla,
    pub key_background: Hsla,
    pub label: SharedString,
    pub label_font: SharedString,
    pub label_text: Hsla,
    /// More keys and what they do, after the first ("Ctrl →", "one word").
    pub more: Vec<(SharedString, SharedString)>,
    /// Words after the keys in the label's ink ("· qwen3-coder on this computer").
    pub tail: SharedString,
}

/// Characters that make up the word a completion session filters with.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// dove patch (inline hint): where the next word of `text` ends: what comes
/// before the word (spaces, punctuation) and the word itself; a line break
/// first is taken alone.
fn first_word_end(text: &str) -> usize {
    if text.starts_with('\n') {
        return 1;
    }
    let lead = text.find(|ch: char| is_word_char(ch) || ch == '\n').unwrap_or(text.len());
    if text[lead..].starts_with('\n') {
        return lead.max(1);
    }
    text[lead..].find(|ch: char| !is_word_char(ch)).map_or(text.len(), |end| lead + end)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ResolveState {
    #[default]
    Unresolved,
    Resolving,
    Resolved,
}

/// dove patch (completion): what the menu was built from.
///
/// One session covers one word: it starts with a request when a word starts,
/// after a trigger character, or on an explicit request, and later keystrokes
/// in that word refilter `items` instead of asking the provider again.
#[derive(Clone, Debug, Default)]
pub(crate) struct CompletionSession {
    /// The full list the provider returned, in its order, with ranges in the
    /// coordinates of the document at `request_position`.
    items: Vec<Rc<CompletionItem>>,
    resolve: Vec<ResolveState>,
    /// For each row of the menu, its index in `items`.
    sources: Vec<usize>,
    is_incomplete: bool,
    /// The items came from the provider (not, say, a snippet's choices), so
    /// it can resolve them.
    resolvable: bool,
    /// A request was sent and its response has not been stored yet.
    awaiting: bool,
    /// Started by typing an identifier character: deleting the whole word ends it.
    typed: bool,
    /// The caret when `items` were requested.
    request_position: Position,
    /// The leftmost caret since then: text between it and `request_position`
    /// was deleted.
    low_water: Position,
    /// The caret after the last keystroke the session handled. A keystroke
    /// continues the session only from here.
    cursor: usize,
    /// The document revision then: a keystroke continues the session only
    /// when it is the one edit since, so edits that bypass typing (setting
    /// the value, applying edits) end it.
    revision: u64,
    /// Changes whenever `items` are replaced, so late responses and resolves
    /// for an older list are dropped.
    generation: u64,
}

/// Map a position in the document the items were requested for to the
/// current one, where only the text at the caret changed since: on the caret
/// line, `low..request` was replaced by `low..cursor`.
fn map_position(position: Position, request: Position, low: Position, cursor: Position) -> Position {
    if position.line != request.line {
        return position;
    }
    let (column, request, low, cursor) = (
        position.character,
        request.character,
        low.character,
        cursor.character,
    );
    let character = if column < low || (column == low && low < request) {
        column
    } else if column >= request {
        column - request + cursor
    } else {
        cursor
    };
    Position::new(position.line, character)
}

/// The inverse of [`map_position`]: a position in the current document back
/// to the one the items were requested for. Text typed since (between `low`
/// and `cursor`) maps to the request caret.
fn unmap_position(position: Position, request: Position, low: Position, cursor: Position) -> Position {
    if position.line != request.line {
        return position;
    }
    let (column, request, low, cursor) = (
        position.character,
        request.character,
        low.character,
        cursor.character,
    );
    let character = if column < low || (column == low && low < request) {
        column
    } else if column >= cursor {
        column - cursor + request
    } else {
        request
    };
    Position::new(position.line, character)
}

/// Where the item's edit starts, if it has one.
fn edit_start(item: &CompletionItem) -> Option<Position> {
    match item.text_edit.as_ref()? {
        CompletionTextEdit::Edit(edit) => Some(edit.range.start),
        CompletionTextEdit::InsertAndReplace(edit) => Some(edit.insert.start),
    }
}

/// [`map_position`] for where a range starts: a range starting at the request
/// caret, or in text deleted since, takes in what was typed since, so it
/// starts where the typing did (a word that was empty when asked, as right
/// after a `.`, is replaced whole).
fn map_start(position: Position, request: Position, low: Position, cursor: Position) -> Position {
    if position.line == request.line
        && (low.character..=request.character).contains(&position.character)
    {
        Position::new(position.line, low.character)
    } else {
        map_position(position, request, low, cursor)
    }
}

/// A copy of `item` with every range moved: starts by `map_start`, ends by
/// `map_end`.
fn map_item(
    item: &Rc<CompletionItem>,
    map_start: impl Fn(Position) -> Position,
    map_end: impl Fn(Position) -> Position,
) -> Rc<CompletionItem> {
    if item.text_edit.is_none() && item.additional_text_edits.is_none() {
        return item.clone();
    }
    let map_range = |range: &mut lsp_types::Range| {
        range.start = map_start(range.start);
        range.end = map_end(range.end);
    };
    let mut item = CompletionItem::clone(item);
    match item.text_edit.as_mut() {
        Some(CompletionTextEdit::Edit(edit)) => map_range(&mut edit.range),
        Some(CompletionTextEdit::InsertAndReplace(edit)) => {
            map_range(&mut edit.insert);
            map_range(&mut edit.replace);
        }
        None => {}
    }
    for edit in item.additional_text_edits.iter_mut().flatten() {
        map_range(&mut edit.range);
    }
    Rc::new(item)
}

impl InputBaseState<EditorMode> {
    /// React to text typed (or deleted, `new_text` empty) over the pre-edit
    /// `range`: continue the completion session for this word, or start one.
    pub(crate) fn handle_completion_trigger(
        &mut self,
        range: &Range<usize>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.completion_inserting {
            return;
        }

        let Some(provider) = self.extras.lsp.completion_provider.clone() else {
            return;
        };

        // Always schedule inline completion (debounced).
        // It will check if menu is open before showing the suggestion.
        self.schedule_inline_completion(window, cx);

        let cursor = self.cursor();
        // Measure the inserted text in the current document. The replaced range
        // uses pre-edit coordinates, which preceding multi-cursor edits can
        // shift. The active caret ends immediately after the normalized input,
        // including selection replacements and IME commits.
        let Some(start) = cursor.checked_sub(new_text.len()) else {
            return;
        };
        let word_start = self.completion_word_start(cursor);

        if self.continues_completion_session(range, new_text, word_start, cursor) {
            let position = self.text.offset_to_position(cursor);
            let session = &mut self.extras.context_menu_content.completion.session;
            session.cursor = cursor;
            session.revision = self.document_revision;
            if position.character < session.low_water.character {
                session.low_water = position;
            }
            let is_incomplete = session.is_incomplete;
            let refresh = is_incomplete || session.awaiting;
            if new_text.is_empty() && word_start == cursor && session.typed {
                // The word the session was typed for is gone.
                self.end_completion_session(cx);
                return;
            }
            if refresh {
                let trigger_kind = if is_incomplete {
                    CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS
                } else {
                    CompletionTriggerKind::INVOKED
                };
                self.request_completions(
                    provider,
                    CompletionContext {
                        trigger_kind,
                        trigger_character: None,
                    },
                    window,
                    cx,
                );
            }
            let query = self.text.slice(word_start..cursor).to_string();
            self.refilter_completions(query, cx);
            if !refresh && self.extras.context_menu_content.completion.items.is_empty() {
                // Nothing left to show: the next keystroke asks again.
                self.end_completion_session(cx);
            }
            return;
        }

        self.end_completion_session(cx);
        let Some(last) = new_text.chars().last() else {
            return;
        };
        if !provider.is_completion_trigger(start, new_text, cx) {
            return;
        }
        let typed = is_word_char(last);
        let context = if typed {
            CompletionContext {
                trigger_kind: CompletionTriggerKind::INVOKED,
                trigger_character: None,
            }
        } else {
            CompletionContext {
                trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
                trigger_character: Some(last.to_string()),
            }
        };
        self.start_completion_session(word_start, typed, cx);
        self.request_completions(provider, context, window, cx);
    }

    /// Whether an edit over the pre-edit `range` continues the session: it
    /// happened at the caret the session left, the caret is still in the
    /// session's word, and there is a single caret.
    fn continues_completion_session(
        &self,
        range: &Range<usize>,
        new_text: &str,
        word_start: usize,
        cursor: usize,
    ) -> bool {
        let completion = &self.extras.context_menu_content.completion;
        let at_session_caret = if new_text.is_empty() {
            // Backspace: text before the caret went away.
            range.start < range.end && range.end == completion.session.cursor
        } else {
            range.is_empty() && range.start == completion.session.cursor
        };
        completion.trigger_start_offset == Some(word_start)
            && word_start <= cursor
            && at_session_caret
            && self.document_revision == completion.session.revision.wrapping_add(1)
            && self.selections.is_single()
            && self.ime_marked_range.is_none()
    }

    /// The start of the identifier that ends at `offset`.
    fn completion_word_start(&self, offset: usize) -> usize {
        let word_len: usize = self
            .text
            .chars_at(offset)
            .reversed()
            .take_while(|ch| is_word_char(*ch))
            .map(char::len_utf8)
            .sum();
        offset - word_len
    }

    /// dove patch (completion): accept the highlighted completion when
    /// `new_text`, about to be typed, is one of its commit characters. The
    /// character is typed after the insertion.
    pub(crate) fn accept_completion_on_commit_character(
        &mut self,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let completion = &self.extras.context_menu_content.completion;
        if !completion.open || self.completion_inserting {
            return;
        }
        let Some(start) = completion.trigger_start_offset else {
            return;
        };
        let mut chars = new_text.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return;
        };
        let Some(selected) = completion.items.get(completion.selected) else {
            return;
        };
        let commits = selected
            .item
            .commit_characters
            .as_deref()
            .unwrap_or_default();
        if !commits
            .iter()
            .any(|commit| commit.chars().eq(std::iter::once(ch)))
        {
            return;
        }
        let item = selected.item.clone();
        let cursor = self.cursor();
        self.insert_completion(&item, start..cursor, window, cx);
    }

    pub(crate) fn on_action_show_completions(
        &mut self,
        _: &ShowCompletions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_completions(window, cx);
    }

    /// Request completions at the caret and focus the editor, without editing text.
    ///
    /// The current identifier prefix is used to refine the menu. An empty
    /// prefix still asks the provider for suggestions. There is no default
    /// keybinding; applications can dispatch [`ShowCompletions`] in the
    /// `Input && mode == editor` context or call this method from a command.
    ///
    /// Disabled/readonly editors, IME preedit, and an already-open completion
    /// menu are left alone. A new request cancels the previous overlay request
    /// and inline suggestion, and closes the code-action menu.
    pub fn show_completions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled
            || self.readonly
            || self.completion_inserting
            || self.ime_marked_range.is_some()
            || self.extras.context_menu_content.completion.open
        {
            return;
        }
        let Some(provider) = self.extras.lsp.completion_provider.clone() else {
            return;
        };

        let start_offset = self.completion_word_start(self.cursor());

        self.hide_context_menu(cx);
        self.clear_inline_completion(cx);
        self.focus(window, cx);

        self.start_completion_session(start_offset, false, cx);
        self.request_completions(
            provider,
            CompletionContext {
                trigger_kind: CompletionTriggerKind::INVOKED,
                trigger_character: None,
            },
            window,
            cx,
        );
    }

    /// Start a session for the word at `start_offset`, dropping the previous one.
    pub(super) fn start_completion_session(
        &mut self,
        start_offset: usize,
        typed: bool,
        cx: &mut Context<Self>,
    ) {
        self.end_completion_session(cx);
        let cursor = self.cursor();
        let completion = &mut self.extras.context_menu_content.completion;
        completion.trigger_start_offset = Some(start_offset);
        completion.session.typed = typed;
        completion.session.cursor = cursor;
        completion.session.revision = self.document_revision;
    }

    /// End the session: close the menu, forget its items, cancel its request.
    pub(super) fn end_completion_session(&mut self, cx: &mut Context<Self>) {
        let content = &mut self.extras.context_menu_content;
        content.completion_task = Task::ready(());
        let completion = &mut content.completion;
        let generation = completion.session.generation.wrapping_add(1);
        completion.session = CompletionSession {
            generation,
            ..Default::default()
        };
        if completion.open || completion.trigger_start_offset.is_some() || !completion.items.is_empty()
        {
            completion.open = false;
            completion.trigger_start_offset = None;
            completion.query.clear();
            completion.items.clear();
            completion.selected = 0;
            completion.bump();
            cx.notify();
        }
    }

    /// Ask `provider` about the caret for the current session.
    fn request_completions(
        &mut self,
        provider: Rc<dyn CompletionProvider>,
        completion_context: CompletionContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.cursor();
        let revision = self.document_revision;
        let position = self.text.offset_to_position(cursor);
        let content = &mut self.extras.context_menu_content;
        content.code_action.open = false;
        content.completion.session.awaiting = true;
        content.completion.session.cursor = cursor;
        let generation = content.completion.session.generation;

        self.extras.context_menu_content.completion_task =
            cx.spawn_in(window, async move |editor, cx| {
                // dove patch (completion): asked on the next turn, once the
                // keystroke's edit has reached the text's listeners, so a
                // language server hears of the edit before the request about
                // it (a request sent first is answered for the old text).
                let Ok(Some(response)) = editor.update_in(cx, |editor, window, cx| {
                    (editor.document_revision == revision && editor.cursor() == cursor).then(|| {
                        provider.completions(&editor.text, cursor, completion_context, window, cx)
                    })
                }) else {
                    return;
                };
                let response = response.await;
                editor
                    .update_in(cx, |editor, window, cx| {
                        let completion = &editor.extras.context_menu_content.completion;
                        if completion.session.generation != generation
                            || !editor.focus_handle.is_focused(window)
                            || editor.document_revision != revision
                            || editor.cursor() != cursor
                            || editor.ime_marked_range.is_some()
                            || editor.disabled
                            || editor.readonly
                        {
                            return;
                        }
                        let Some(start) = completion.trigger_start_offset else {
                            return;
                        };

                        let (items, is_incomplete) = match response {
                            Ok(CompletionResponse::Array(items)) => (items, false),
                            Ok(CompletionResponse::List(list)) => (list.items, list.is_incomplete),
                            Err(_) => (Vec::new(), false),
                        };
                        editor.store_completion_response(items, is_incomplete, cursor, position);
                        editor.extras.context_menu_content.completion.session.resolvable = true;
                        let query = editor.text.slice(start..cursor).to_string();
                        editor.refilter_completions(query, cx);
                        if !is_incomplete
                            && editor.extras.context_menu_content.completion.items.is_empty()
                        {
                            editor.end_completion_session(cx);
                        }
                    })
                    .ok();
            });
    }

    /// Replace the session's items with a response for the caret at
    /// `request_offset` (`request_position`).
    pub(super) fn store_completion_response(
        &mut self,
        items: Vec<CompletionItem>,
        is_incomplete: bool,
        request_offset: usize,
        request_position: Position,
    ) {
        let session = &mut self.extras.context_menu_content.completion.session;
        session.generation = session.generation.wrapping_add(1);
        session.resolve = vec![ResolveState::Unresolved; items.len()];
        session.items = items.into_iter().map(Rc::new).collect();
        session.sources.clear();
        session.is_incomplete = is_incomplete;
        session.awaiting = false;
        session.request_position = request_position;
        session.low_water = request_position;
        session.cursor = request_offset;
    }

    /// Filter and rank the session's items for `query`, the word before the
    /// caret, and open the menu when something matches.
    pub(super) fn refilter_completions(&mut self, query: String, cx: &mut Context<Self>) {
        let cursor = self.cursor();
        let cursor_position = self.text.offset_to_position(cursor);
        let recent = cx.try_global::<RecentCompletions>();
        let text = &self.text;
        let completion = &mut self.extras.context_menu_content.completion;
        let Some(start) = completion.trigger_start_offset else {
            return;
        };
        let session = &mut completion.session;
        let (request, low) = (session.request_position, session.low_water);
        let moved = request != cursor_position || low != request;
        let map = |position| map_position(position, request, low, cursor_position);
        let start_map = |position| map_start(position, request, low, cursor_position);

        let ranked = rank_completions(session.items.iter().map(Rc::as_ref), |item| {
            // Like VS Code, an item whose edit starts before the word (say at
            // a `$` or `#`) is filtered with the text from there.
            let edit_start = edit_start(item)
                .map(start_map)
                .filter(|position| position.line == cursor_position.line)
                .map(|position| text.position_to_offset(&position));
            match edit_start {
                Some(edit_start) if edit_start < start => {
                    Cow::Owned(text.slice(edit_start..cursor).to_string())
                }
                _ => Cow::Borrowed(query.as_str()),
            }
        });
        completion.selected = initial_selection(
            ranked
                .iter()
                .map(|ranked| session.items[ranked.source].as_ref()),
            &query,
            recent,
        );
        completion.items = ranked
            .iter()
            .map(|ranked| {
                let item = &session.items[ranked.source];
                CompletionMatch {
                    item: if moved {
                        map_item(item, start_map, map)
                    } else {
                        item.clone()
                    },
                    highlights: ranked.highlights.clone(),
                }
            })
            .collect();
        session.sources = ranked.into_iter().map(|ranked| ranked.source).collect();
        completion.query = query;
        completion.open = !completion.items.is_empty();
        completion.bump();
        cx.notify();
    }

    /// dove patch (completion): the menu reports its highlighted row.
    ///
    /// The row is kept for commit characters and for the next time the menu
    /// is mirrored; it does not bump the revision.
    pub fn set_completion_selection(&mut self, ix: usize, _cx: &mut Context<Self>) {
        let completion = &mut self.extras.context_menu_content.completion;
        if ix < completion.items.len() {
            completion.selected = ix;
        }
    }

    /// dove patch (completion): ask the provider to resolve the item at row
    /// `ix` of the menu. Once, per item: an item already resolved or being
    /// resolved is left alone. When the answer arrives for the same list, the
    /// row's item is replaced and the revision bumped, so the menu repaints.
    ///
    /// The provider gets the item with its ranges in the current document,
    /// and answers in the same coordinates (new edits computed against the
    /// text it has now); the answer is moved back to the session's request
    /// coordinates before it is stored, so later keystrokes shift it once.
    pub fn resolve_completion_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.extras.lsp.completion_provider.clone() else {
            return;
        };
        let cursor_position = self.text.offset_to_position(self.cursor());
        let session = &mut self.extras.context_menu_content.completion.session;
        let Some(&source) = session.sources.get(ix) else {
            return;
        };
        if session.resolve[source] != ResolveState::Unresolved {
            return;
        }
        session.resolve[source] = ResolveState::Resolving;
        let generation = session.generation;
        let (request, low) = (session.request_position, session.low_water);
        let current = map_item(
            &session.items[source],
            |position| map_start(position, request, low, cursor_position),
            |position| map_position(position, request, low, cursor_position),
        );
        let resolved = provider.resolve_completion(CompletionItem::clone(&current), cx);
        cx.spawn_in(window, async move |editor, cx| {
            let resolved = resolved.await;
            editor
                .update_in(cx, |editor, _, cx| {
                    let now = editor.text.offset_to_position(editor.cursor());
                    let completion = &mut editor.extras.context_menu_content.completion;
                    let session = &mut completion.session;
                    if session.generation != generation {
                        return;
                    }
                    session.resolve[source] = ResolveState::Resolved;
                    let Ok(resolved) = resolved else {
                        return;
                    };
                    // Back to where the session keeps its items: the caret
                    // was at `cursor_position` when the provider was asked.
                    let unmap = |position| unmap_position(position, request, low, cursor_position);
                    let item = map_item(&Rc::new(resolved), unmap, unmap);
                    session.items[source] = item.clone();
                    let (request, low) = (session.request_position, session.low_water);
                    let item = map_item(
                        &item,
                        |position| map_start(position, request, low, now),
                        |position| map_position(position, request, low, now),
                    );
                    for (row, &row_source) in session.sources.iter().enumerate() {
                        if row_source == source {
                            completion.items[row].item = item.clone();
                        }
                    }
                    completion.bump();
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    /// dove patch (completion): called by [`Self::insert_completion`] before
    /// `item` is inserted. Remembers the pick for the typed prefix and ends
    /// the session (before the insertion, since a snippet's choices open a
    /// menu of their own). Returns whether the provider has yet to resolve
    /// the item: it was accepted before its answer came.
    pub(crate) fn completion_accepting(&mut self, item: &CompletionItem, cx: &mut Context<Self>) -> bool {
        let completion = &self.extras.context_menu_content.completion;
        if completion.trigger_start_offset.is_some() && !completion.query.is_empty() {
            let prefix = completion.query.clone();
            cx.default_global::<RecentCompletions>()
                .record(&prefix, &item.label);
        }
        let session = &completion.session;
        let unresolved = session.resolvable
            && item.additional_text_edits.is_none()
            && session.items.iter().zip(&session.resolve).any(|(source, state)| {
                *state != ResolveState::Resolved
                    && source.label == item.label
                    && source.sort_text == item.sort_text
            });
        self.end_completion_session(cx);
        unresolved
    }

    /// dove patch (completion): `item` was accepted before the provider
    /// resolved it (Enter right after typing): ask now, and apply the
    /// additional edits it answers with (an auto-import) once they come, as
    /// VS Code does. Called before the insertion at `insert_start`, so the
    /// answer is in the text as it is now; its edits before `insert_start`
    /// are applied while the text up to there is unchanged, as one more undo
    /// step.
    pub(crate) fn resolve_accepted_completion(
        &mut self,
        item: &CompletionItem,
        insert_start: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.extras.lsp.completion_provider.clone() else {
            return;
        };
        let text = self.text.clone();
        let resolved = provider.resolve_completion(item.clone(), cx);
        cx.spawn_in(window, async move |editor, cx| {
            let Ok(resolved) = resolved.await else {
                return;
            };
            let Some(additional) = resolved.additional_text_edits.filter(|edits| !edits.is_empty())
            else {
                return;
            };
            editor
                .update_in(cx, |editor, window, cx| {
                    if insert_start > editor.text.len()
                        || editor.text.slice(0..insert_start) != text.slice(0..insert_start)
                    {
                        return;
                    }
                    let edits: Vec<(Range<usize>, String)> = additional
                        .into_iter()
                        .filter_map(|edit| {
                            let start = text.position_to_offset(&edit.range.start);
                            let end = text.position_to_offset(&edit.range.end);
                            (start <= end && end <= insert_start).then(|| (start..end, edit.new_text))
                        })
                        .collect();
                    editor.completion_inserting = true;
                    editor.replace_text_in_ranges(&edits, window, cx);
                    editor.completion_inserting = false;
                })
                .ok();
        })
        .detach();
    }

    /// dove patch (completion): called by [`Self::insert_completion`] after
    /// `item` was inserted: the provider reacts (e.g. runs the item's command).
    pub(crate) fn completion_accepted_hook(
        &mut self,
        item: &CompletionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(provider) = self.extras.lsp.completion_provider.clone() {
            provider.completion_accepted(item, window, cx);
        }
    }

    /// Close the menus. The completion session survives, so the next
    /// keystroke in the same word can reopen it; a pending request is
    /// cancelled and asked again then.
    pub(crate) fn hide_context_menu(&mut self, cx: &mut Context<Self>) {
        self.extras.context_menu_content.completion.open = false;
        self.extras.context_menu_content.code_action.open = false;
        self.extras.context_menu_task = Task::ready(Ok(()));
        self.extras.context_menu_content.completion_task = Task::ready(());
        cx.notify();
    }

    pub(crate) fn is_context_menu_open(&self, _cx: &gpui::App) -> bool {
        self.extras.context_menu_content.completion.open
            || self.extras.context_menu_content.code_action.open
    }

    pub(crate) fn handle_action_for_context_menu(
        &mut self,
        action: Box<dyn gpui::Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let closes_overlay =
            crate::input::Enter::is_primary(&*action) || action.partial_eq(&crate::input::Escape);
        let kind = if self.extras.context_menu_content.completion.open {
            Some(super::InputOverlayKind::Completion)
        } else if self.extras.context_menu_content.code_action.open {
            Some(super::InputOverlayKind::CodeAction)
        } else {
            None
        };
        let Some((kind, handler)) = kind.zip(self.overlay_action_handler.clone()) else {
            return false;
        };
        let handled = handler(kind, action, window, cx);
        if handled && closes_overlay {
            self.hide_context_menu(cx);
        }
        handled
    }

    /// Schedule an inline completion request after debouncing.
    pub(crate) fn schedule_inline_completion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Clear any existing inline completion on text change
        self.clear_inline_completion(cx);

        let Some(provider) = self.extras.lsp.completion_provider.clone() else {
            return;
        };

        let offset = self.cursor();
        let text = self.text.clone();
        let debounce = provider.inline_completion_debounce();
        let background_executor = cx.background_executor().clone();

        self.extras.inline_completion.task = cx.spawn_in(window, async move |editor, cx| {
            // Debounce: wait before fetching to avoid unnecessary requests while typing
            background_executor.timer(debounce).await;

            // Now fetch the inline completion after the debounce period
            let task = editor.update_in(cx, |editor, window, cx| {
                // Check if cursor has moved during debounce
                if editor.cursor() != offset {
                    return None;
                }

                // dove patch (inline hint): the suggestion shows beside the
                // completion menu too; only the code action menu holds it back.
                if editor.extras.context_menu_content.code_action.open {
                    return None;
                }

                let trigger = InlineCompletionContext {
                    trigger_kind: InlineCompletionTriggerKind::Automatic,
                    selected_completion_info: None,
                };

                Some(provider.inline_completion(&text, offset, trigger, window, cx))
            })?;

            let Some(task) = task else {
                return Ok(InlineCompletionResponse::Array(vec![]));
            };

            let response = task.await?;

            editor.update_in(cx, |editor, _window, cx| {
                // Only apply if cursor still hasn't moved
                if editor.cursor() != offset {
                    return;
                }

                // Not over a code action menu opened while it was fetched.
                if editor.extras.context_menu_content.code_action.open {
                    return;
                }

                if let Some(item) = match response.clone() {
                    InlineCompletionResponse::Array(items) => items.into_iter().next(),
                    InlineCompletionResponse::List(comp_list) => comp_list.items.into_iter().next(),
                } {
                    editor.extras.inline_completion.item = Some(item);
                    cx.notify();
                }
            })?;

            Ok(response)
        });
    }

    /// dove patch (inline hint): draw inline suggestions as `hint` says;
    /// `None` (the default) draws the ghost text muted and no hint.
    pub fn set_inline_completion_hint(&mut self, hint: Option<InlineCompletionHint>) {
        self.extras.inline_hint = hint;
    }

    /// Check if an inline completion suggestion is currently displayed.
    /// dove patch (inline hint): public, so the app's own Tab (the next
    /// edit) leaves Tab to a suggestion showing.
    #[inline]
    pub fn has_inline_completion(&self) -> bool {
        self.extras.inline_completion.item.is_some()
    }

    /// Clear the inline completion suggestion.
    pub(crate) fn clear_inline_completion(&mut self, cx: &mut Context<Self>) {
        self.extras.inline_completion = InlineCompletion::default();
        cx.notify();
    }

    /// dove patch (inline hint): accept the inline completion's next word
    /// (with what leads up to it); the rest stays shown. Returns true if
    /// there was a completion. Public so named `dove::AcceptInlineSuggestionWord`
    /// can invoke it directly.
    pub fn accept_inline_completion_word(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(mut item) = self.extras.inline_completion.item.take() else {
            return false;
        };
        let text = item.insert_text.clone();
        let split = first_word_end(&text);
        let cursor = self.cursor();
        let range_utf16 = self.range_to_utf16(&(cursor..cursor));
        self.replace_text_in_range_silent(Some(range_utf16), &text[..split], window, cx);
        if split < text.len() {
            item.insert_text = text[split..].to_string();
            self.extras.inline_completion.item = Some(item);
        }
        cx.notify();
        true
    }

    /// Accept the inline completion, inserting it at the cursor position.
    /// Returns true if a completion was accepted, false if there was none.
    /// dove patch (inline hint): public so named `dove::AcceptInlineSuggestion`
    /// can invoke it directly.
    pub fn accept_inline_completion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(completion_item) = self.extras.inline_completion.item.take() else {
            return false;
        };

        let cursor = self.cursor();
        let range_utf16 = self.range_to_utf16(&(cursor..cursor));
        let completion_text = completion_item.insert_text;
        self.replace_text_in_range_silent(Some(range_utf16), &completion_text, window, cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_right_takes_one_word_of_a_suggestion() {
        assert_eq!(first_word_end("self.debounce * 4"), 4);
        assert_eq!(first_word_end(".debounce * 4"), 9);
        assert_eq!(first_word_end(" * 4"), 4);
        assert_eq!(first_word_end("\n    x"), 1);
        assert_eq!(first_word_end(");\n    x"), 2);
        assert_eq!(first_word_end("word"), 4);
    }

    #[test]
    fn positions_follow_typing_at_the_caret() {
        let at = |character| Position::new(3, character);
        // Requested at column 5 after typing `f` at 4; two more characters typed.
        let (request, low, cursor) = (at(5), at(5), at(7));
        assert_eq!(map_position(at(4), request, low, cursor), at(4));
        assert_eq!(map_position(at(5), request, low, cursor), at(7));
        assert_eq!(map_position(at(9), request, low, cursor), at(11));
        // Other lines are untouched.
        assert_eq!(
            map_position(Position::new(0, 5), request, low, cursor),
            Position::new(0, 5)
        );
    }

    #[test]
    fn positions_follow_deleting_and_retyping() {
        let at = |character| Position::new(0, character);
        // Requested at 5, backspaced to 4, then typed one character.
        let (request, low, cursor) = (at(5), at(4), at(5));
        assert_eq!(map_position(at(4), request, low, cursor), at(4));
        assert_eq!(map_position(at(5), request, low, cursor), at(5));
        assert_eq!(map_position(at(6), request, low, cursor), at(6));
        // Only backspaced.
        let cursor = at(4);
        assert_eq!(map_position(at(5), request, low, cursor), at(4));
        assert_eq!(map_position(at(3), request, low, cursor), at(3));
    }

    #[test]
    fn unmapped_positions_round_trip() {
        let at = |character| Position::new(2, character);
        let round_trip = |column, (request, low, cursor): (u32, u32, u32)| {
            let (request, low, cursor) = (at(request), at(low), at(cursor));
            let mapped = map_position(at(column), request, low, cursor);
            unmap_position(mapped, request, low, cursor)
        };
        // Typed two characters; backspaced one and typed two; backspaced two.
        for column in [0, 4, 5, 8] {
            assert_eq!(round_trip(column, (5, 5, 7)), at(column));
            assert_eq!(round_trip(column, (5, 4, 6)), at(column));
        }
        for column in [0, 3, 8] {
            assert_eq!(round_trip(column, (5, 3, 3)), at(column));
        }
        // Text typed since the request maps to the request caret.
        assert_eq!(unmap_position(at(6), at(5), at(5), at(7)), at(5));
        assert_eq!(unmap_position(Position::new(0, 9), at(5), at(5), at(7)), Position::new(0, 9));
    }

    #[test]
    fn mapped_items_move_every_range() {
        let range = |start, end| lsp_types::Range::new(Position::new(0, start), Position::new(0, end));
        let item = Rc::new(CompletionItem {
            label: "foo".into(),
            text_edit: Some(CompletionTextEdit::Edit(lsp_types::TextEdit::new(
                range(0, 1),
                "foo".into(),
            ))),
            additional_text_edits: Some(vec![lsp_types::TextEdit::new(range(0, 0), "use x;".into())]),
            ..Default::default()
        });
        let request = Position::new(0, 1);
        let cursor = Position::new(0, 3);
        let mapped = map_item(
            &item,
            |position| map_start(position, request, request, cursor),
            |position| map_position(position, request, request, cursor),
        );
        let Some(CompletionTextEdit::Edit(edit)) = &mapped.text_edit else {
            panic!("the edit is kept");
        };
        assert_eq!(edit.range, range(0, 3));
        assert_eq!(mapped.additional_text_edits.as_ref().unwrap()[0].range, range(0, 0));

        // Asked right after `corner.` (an empty word): the edit at the caret
        // takes in `tp`, typed since, so accepting replaces it.
        let member = Rc::new(CompletionItem {
            label: "total_price".into(),
            text_edit: Some(CompletionTextEdit::Edit(lsp_types::TextEdit::new(
                range(7, 7),
                "total_price".into(),
            ))),
            ..Default::default()
        });
        let (request, cursor) = (Position::new(0, 7), Position::new(0, 9));
        let mapped = map_item(
            &member,
            |position| map_start(position, request, request, cursor),
            |position| map_position(position, request, request, cursor),
        );
        let Some(CompletionTextEdit::Edit(edit)) = &mapped.text_edit else {
            panic!("the edit is kept");
        };
        assert_eq!(edit.range, range(7, 9));

        let plain = Rc::new(CompletionItem {
            label: "bar".into(),
            ..Default::default()
        });
        assert!(Rc::ptr_eq(&map_item(&plain, |position| position, |position| position), &plain));
    }
}
