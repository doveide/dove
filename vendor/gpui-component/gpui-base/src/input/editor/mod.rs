use gpui::{App, Div, Entity, InteractiveElement as _, IntoElement, RenderOnce, Stateful, Window};

use super::{EditorMode, InputBaseState, InputModeKind};

/// State for source-code editing.
///
/// This is the shared editing engine in its code-editor kind. Languages, line
/// numbers, folding, indent guides, diagnostics, decorations, and the LSP
/// providers exist on this kind only, so an ordinary input or textarea never
/// exposes them.
pub type EditorState = InputBaseState<EditorMode>;

impl InputModeKind for EditorMode {
    const MULTI_LINE: bool = true;
    const CODE_EDITOR: bool = true;

    type Extras = super::EditorExtras;

    fn hover_definition_style(
        state: &InputBaseState<Self>,
        _cx: &App,
    ) -> Option<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        state.hover_definition_style()
    }

    fn hover_definition_hitbox(
        state: &InputBaseState<Self>,
        window: &mut Window,
        _cx: &App,
    ) -> Option<gpui::Hitbox> {
        state.hover_definition_hitbox(window)
    }

    fn reset_language_features(state: &mut InputBaseState<Self>) {
        state.extras.lsp.reset();
    }

    fn reset_annotations(state: &mut InputBaseState<Self>) {
        state.extras.hover_popover = None;
        state.extras.decorations.clear();
        state.extras.range_decorations.clear();
        state.extras.gutter_decorations.clear();
        state.extras.overview_ruler_decorations.clear();
        // dove patch (line annotations)
        state.extras.line_annotations.clear();
        // dove patch (debug gutter)
        state.extras.debug_marks.clear();
        state.extras.inline_values.clear();
        // dove patch (line backgrounds)
        state.extras.line_backgrounds.clear();
        // dove patch (completion)
        state.extras.snippet_session = None;
    }

    fn editing_syntax_context(state: &InputBaseState<Self>, offset: usize) -> super::SyntaxContext {
        state.syntax_context_at(offset)
    }

    fn adjust_annotations(
        state: &mut InputBaseState<Self>,
        range: &std::ops::Range<usize>,
        new_len: usize,
    ) {
        state.extras.decorations.adjust_for_edit(range, new_len);
        state
            .extras
            .range_decorations
            .adjust_for_edit(range, new_len);
        state
            .extras
            .gutter_decorations
            .adjust_for_edit(range, new_len);
        state
            .extras
            .overview_ruler_decorations
            .adjust_for_edit(range, new_len);
        // dove patch (line annotations)
        state
            .extras
            .line_annotations
            .adjust_for_edit(range, new_len);
        // dove patch (debug gutter)
        state.extras.debug_marks.adjust_for_edit(range, new_len);
        state.extras.inline_values.adjust_for_edit(range, new_len);
        // dove patch (line backgrounds)
        state.extras.line_backgrounds.adjust_for_edit(range, new_len);
        // dove patch (completion)
        if let Some(session) = state.extras.snippet_session.as_mut() {
            session.adjust_for_edit(range, new_len);
        }
    }

    fn refresh_language_features(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        let text = state.text().clone();
        state.extras.lsp.update(&text, window, cx);
    }

    fn accept_inline_completion(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.accept_inline_completion(window, cx)
    }

    // dove patch (inline hint)
    fn accept_inline_completion_word(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.accept_inline_completion_word(window, cx)
    }

    fn has_inline_completion(state: &InputBaseState<Self>) -> bool {
        state.has_inline_completion()
    }

    // dove patch (completion)
    fn move_snippet_tabstop(
        state: &mut InputBaseState<Self>,
        forward: bool,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.move_snippet_tabstop(forward, window, cx)
    }

    // dove patch (completion)
    fn leave_snippet(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.leave_snippet(cx)
    }

    fn on_click(
        state: &mut InputBaseState<Self>,
        event: &gpui::MouseDownEvent,
        offset: usize,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.handle_click_hover_definition(event, offset, window, cx)
    }

    fn clear_hover_state(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.clear_hover_state(cx);
    }

    fn on_text_typed(
        state: &mut InputBaseState<Self>,
        range: &std::ops::Range<usize>,
        text: &str,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_completion_trigger(range, text, window, cx);
    }

    // dove patch (inline hint): a fresh line asks for an inline suggestion.
    fn on_line_break(
        state: &mut InputBaseState<Self>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.schedule_inline_completion(window, cx);
    }

    // dove patch (completion)
    fn before_text_typed(
        state: &mut InputBaseState<Self>,
        text: &str,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.accept_completion_on_commit_character(text, window, cx);
    }

    fn clear_inline_completion(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.clear_inline_completion(cx);
    }

    fn hide_context_menu(
        state: &mut InputBaseState<Self>,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.hide_context_menu(cx);
    }

    fn is_context_menu_open(state: &InputBaseState<Self>, cx: &App) -> bool {
        state.is_context_menu_open(cx)
    }

    fn handle_context_menu_action(
        state: &mut InputBaseState<Self>,
        action: Box<dyn gpui::Action>,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) -> bool {
        state.handle_action_for_context_menu(action, window, cx)
    }

    fn on_hover_definition(
        state: &mut InputBaseState<Self>,
        offset: usize,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_hover_definition(offset, window, cx);
    }

    fn on_mouse_move(
        state: &mut InputBaseState<Self>,
        offset: usize,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        state.handle_mouse_move(offset, event, window, cx);
    }

    fn drive_highlighter(
        highlighter: &std::rc::Rc<std::cell::RefCell<Option<Box<dyn super::InputHighlighter>>>>,
        edit: super::InputEdit,
        text: &ropey::Rope,
        folding: bool,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        let mut highlighter = highlighter.borrow_mut();
        let Some(highlighter) = highlighter.as_mut() else {
            return;
        };
        highlighter.update(Some(edit), text, folding, window, cx);
    }

    fn drive_highlighter_batch(
        highlighter: &std::rc::Rc<std::cell::RefCell<Option<Box<dyn super::InputHighlighter>>>>,
        edits: &[(super::InputEdit, ropey::Rope)],
        folding: bool,
        window: &mut Window,
        cx: &mut gpui::Context<InputBaseState<Self>>,
    ) {
        let mut highlighter = highlighter.borrow_mut();
        let Some(highlighter) = highlighter.as_mut() else {
            return;
        };
        highlighter.update_batch(edits, folding, window, cx);
    }

    fn register_actions(
        element: Stateful<Div>,
        entity: &Entity<InputBaseState<Self>>,
        window: &mut Window,
    ) -> Stateful<Div> {
        element
            .key_context("Input mode=editor")
            .on_action(window.listener_for(entity, InputBaseState::on_action_toggle_code_actions))
            .on_action(window.listener_for(entity, InputBaseState::on_action_show_completions))
            .on_action(window.listener_for(entity, InputBaseState::on_action_go_to_definition))
    }
}

impl EditorState {
    /// The LSP providers and their cached results.
    ///
    /// This exists on the editor alone: an ordinary input or textarea has no
    /// language server, and no field to reach one through.
    pub fn lsp(&self) -> &super::Lsp {
        &self.extras.lsp
    }

    /// The LSP providers, mutably. Configure the providers through this.
    pub fn lsp_mut(&mut self) -> &mut super::Lsp {
        &mut self.extras.lsp
    }

    /// Syntax context at `offset`, or `Code` when the language has no provider.
    pub(crate) fn syntax_context_at(&self, offset: usize) -> super::SyntaxContext {
        self.mode.syntax_context_at(&self.text, offset)
    }

    /// dove patch (breadcrumb symbols): the definition enclosing `offset`, as
    /// the highlighter's syntax tree has it; see
    /// [`InputHighlighter::symbol_at`](super::InputHighlighter::symbol_at).
    pub fn symbol_at(&self, offset: usize) -> Option<gpui::SharedString> {
        let super::mode::LayoutMode::CodeEditor { highlighter, .. } = &self.mode else {
            return None;
        };
        highlighter.borrow().as_ref()?.symbol_at(&self.text, offset)
    }

    /// dove patch (vim hooks): byte range of the innermost syntax text object
    /// of `kind` enclosing `offset`, as the highlighter's syntax tree has it;
    /// see [`InputHighlighter::syntax_node_range`](super::InputHighlighter::syntax_node_range).
    pub fn syntax_node_range(
        &self,
        offset: usize,
        kind: super::SyntaxObjectKind,
        inner: bool,
    ) -> Option<std::ops::Range<usize>> {
        let super::mode::LayoutMode::CodeEditor { highlighter, .. } = &self.mode else {
            return None;
        };
        highlighter
            .borrow()
            .as_ref()?
            .syntax_node_range(&self.text, offset, kind, inner)
    }

    /// dove patch (minimap): the highlighter's revision (see
    /// [`InputHighlighter::revision`](super::InputHighlighter::revision)):
    /// [`Self::syntax_styles`] answers the same until it changes. `None`
    /// without a highlighter, or one that can't tell.
    pub fn syntax_revision(&self) -> Option<u64> {
        let super::mode::LayoutMode::CodeEditor { highlighter, .. } = &self.mode else {
            return None;
        };
        highlighter.borrow().as_ref()?.revision()
    }

    /// dove patch (minimap): the syntax styles of the text's bytes `range`,
    /// as the editor paints them before semantic tokens, diagnostics and
    /// decorations: ordered runs covering the range. Empty without a
    /// highlighter.
    pub fn syntax_styles(
        &self,
        range: std::ops::Range<usize>,
    ) -> Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        let super::mode::LayoutMode::CodeEditor { highlighter, .. } = &self.mode else {
            return Vec::new();
        };
        highlighter.borrow().as_ref().map_or_else(Vec::new, |highlighter| {
            highlighter.styles(&range, self.editor_style.highlight_styles.as_ref())
        })
    }
}

/// An unstyled source-code editor.
#[derive(IntoElement)]
pub struct Editor {
    state: Entity<EditorState>,
}

impl Editor {
    pub fn new(state: &Entity<EditorState>) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl RenderOnce for Editor {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.state
    }
}

/// What a code editor exposes to the renderer. See [`crate::input::InputExtras`].
impl crate::input::InputExtras for super::EditorExtras {
    fn decoration_layers(&self) -> Vec<&[super::TextDecoration]> {
        self.decorations.iter().collect()
    }

    fn range_decorations(&self, ranges: &[std::ops::Range<usize>]) -> Vec<&super::RangeDecoration> {
        self.range_decorations.intersecting(ranges)
    }

    fn gutter_decorations_width(&self) -> Option<gpui::Pixels> {
        self.gutter_decorations
            .has_collections()
            .then_some(self.gutter_decorations_width)
    }

    fn gutter_decorations(&self, range: std::ops::Range<usize>) -> Vec<&super::GutterDecoration> {
        self.gutter_decorations.intersecting(&[range])
    }

    fn overview_ruler_decorations(&self) -> Vec<&super::OverviewRulerDecoration> {
        self.overview_ruler_decorations.iter().flatten().collect()
    }

    fn overview_ruler_revision(&self) -> u64 {
        self.overview_ruler_decorations.revision()
    }

    // dove patch (line annotations)
    fn line_annotations(&self, ranges: &[std::ops::Range<usize>]) -> Vec<&super::LineAnnotation> {
        self.line_annotations.intersecting(ranges)
    }

    // dove patch (line backgrounds)
    fn line_backgrounds(&self, ranges: &[std::ops::Range<usize>]) -> Vec<&super::LineBackground> {
        self.line_backgrounds.intersecting(ranges)
    }

    // dove patch (line annotations)
    fn line_annotation_click(&self) -> Option<&super::LineAnnotationClickHandler> {
        self.line_annotation_click.as_ref()
    }

    // dove patch (debug gutter)
    fn has_debug_lane(&self) -> bool {
        self.debug_marks.has_collections()
    }

    // dove patch (debug gutter)
    fn debug_marks(&self, ranges: &[std::ops::Range<usize>]) -> Vec<&super::DebugMark> {
        self.debug_marks.intersecting(ranges)
    }

    // dove patch (debug gutter)
    fn inline_values(&self, ranges: &[std::ops::Range<usize>]) -> Vec<&super::InlineValue> {
        self.inline_values.intersecting(ranges)
    }

    // dove patch (debug gutter)
    fn debug_lane_click(&self) -> Option<&super::DebugLaneClickHandler> {
        self.debug_lane_click.as_ref()
    }

    // dove patch (debug gutter)
    fn debug_lane_hover_color(&self) -> Option<gpui::Hsla> {
        self.debug_lane_hover
    }

    // dove patch (debug gutter)
    fn debug_lane_tooltip(&self) -> Option<&super::DebugLaneTooltip> {
        self.debug_lane_tooltip.as_ref()
    }

    fn semantic_token_styles(
        &self,
        text: &ropey::Rope,
        range: &std::ops::Range<usize>,
        resolver: &dyn crate::input::HighlightStyleResolver,
    ) -> Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> {
        self.lsp.semantic_tokens_for_range(text, range, resolver)
    }

    fn document_color_swatches(
        &self,
        text: &ropey::Rope,
        range: &std::ops::Range<usize>,
    ) -> Vec<(std::ops::Range<usize>, gpui::Hsla)> {
        self.lsp.document_colors_for_range(text, range)
    }

    fn hover_symbol_range(&self) -> Option<std::ops::Range<usize>> {
        self.hover_popover
            .as_ref()
            .map(|session| session.symbol_range.clone())
    }

    fn inline_completion_item(&self) -> Option<&lsp_types::InlineCompletionItem> {
        self.inline_completion.item.as_ref()
    }

    // dove patch (inline hint)
    fn inline_completion_hint(&self) -> Option<&crate::input::InlineCompletionHint> {
        self.inline_hint.as_ref()
    }

    fn context_menu_capabilities(&self) -> (bool, bool) {
        (
            self.lsp.definition_provider.is_some(),
            !self.lsp.code_action_providers.is_empty(),
        )
    }
}
