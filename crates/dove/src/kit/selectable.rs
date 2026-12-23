//! Selectable styled text (syntax-highlighted code blocks, command output,
//! diff previews, notices) participating in GPUI Base's window-level
//! [`TextSelection`], plus the shared floating selection toolbar helper used
//! in chat and rendered Markdown panes.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::base::{TextSelectionCoverage, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};
use gpui_kit::component::{
    ActiveTheme as _, Icon, h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::Control as _,
    theme::{Tokens, with_alpha},
};

/// Extra highlight width painted when a multi-line selection includes a
/// line's trailing newline (including blank lines), matching code editors.
const NEWLINE_TAIL: Pixels = px(6.);

/// Floating selection toolbar dimensions used for placement clamping.
pub const TOOLBAR_HEIGHT: f32 = 34.;

/// Syntax-highlighted or plain text that participates in window-scoped
/// [`gpui_kit::base::TextSelection`]: drag selection, double-click word
/// selection, triple-click line selection, cross-element selection with
/// neighboring [`TextView`](gpui_kit::component::text::TextView)s, I-beam
/// hover cursor, and `Ctrl+C`/`Cmd+C`.
pub struct SelectableStyledText {
    id: ElementId,
    handle: Option<TextSelectionHandle>,
    text: SharedString,
    styled_text: StyledText,
    focus_handle: Option<FocusHandle>,
}

struct RetainedSelection {
    handle: TextSelectionHandle,
    last_run: Rc<RefCell<Option<TextSelectionRun>>>,
    _refresh: Subscription,
}

pub struct SelectableLayoutState {
    handle: TextSelectionHandle,
    last_run: Rc<RefCell<Option<TextSelectionRun>>>,
}

impl SelectableStyledText {
    /// Selectable text that owns and retains its own [`TextSelectionHandle`].
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self { id: id.into(), handle: None, styled_text: StyledText::new(text.clone()), text, focus_handle: None }
    }

    /// Selectable text backed by a caller-owned [`TextSelectionHandle`] (for
    /// example on a streaming code block that preserves its selection across
    /// updates and lets its host inspect which block holds the selection).
    pub fn with_handle(id: impl Into<ElementId>, handle: TextSelectionHandle, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self { id: id.into(), handle: Some(handle), styled_text: StyledText::new(text.clone()), text, focus_handle: None }
    }

    /// Syntax or semantic highlight runs over [`Self`]'s text.
    pub fn highlights(mut self, highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>) -> Self {
        self.styled_text = self.styled_text.with_highlights(highlights);
        self
    }

    /// Focus `focus_handle` when a selection starts inside this element, so
    /// `Ctrl+C`/`Cmd+C` routes to `Root`'s selection copy instead of an
    /// unrelated focused input (such as the chat composer).
    pub fn focus_handle(mut self, focus_handle: FocusHandle) -> Self {
        self.focus_handle = Some(focus_handle);
        self
    }

    fn init_handle(handle: TextSelectionHandle, focus_handle: Option<FocusHandle>, window: &Window, cx: &mut App) -> RetainedSelection {
        let last_run: Rc<RefCell<Option<TextSelectionRun>>> = Rc::new(RefCell::new(None));
        let handle_for_copy = handle.clone();
        let run_for_copy = last_run.clone();
        handle.copy_with(
            move |cx| {
                let Some(snapshot) = handle_for_copy.snapshot(cx) else {
                    return String::new();
                };
                let Some(run) = run_for_copy.borrow().clone() else {
                    return String::new();
                };
                if snapshot.window_points().is_none() {
                    return if snapshot.coverage() == TextSelectionCoverage::Full { run.text().to_string() } else { String::new() };
                }
                let projection = handle_for_copy.update_runs(std::slice::from_ref(&run), cx);
                projection
                    .ranges()
                    .first()
                    .and_then(|range| range.as_ref())
                    .and_then(|range| run.text().get(range.clone()))
                    .map(str::to_string)
                    .unwrap_or_default()
            },
            cx,
        );
        if let Some(focus) = focus_handle {
            handle.focus_with(move |window, cx| focus.focus(window, cx), cx);
        }
        let refresh = handle.refresh_window_on_change(window, cx);
        RetainedSelection { handle, last_run, _refresh: refresh }
    }
}

impl IntoElement for SelectableStyledText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableStyledText {
    type RequestLayoutState = SelectableLayoutState;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let explicit = self.handle.clone();
        let focus = self.focus_handle.clone();
        let fallback = self.text.clone();
        let (handle, last_run) = window.with_element_state(
            global_id.expect("SelectableStyledText must have a stable element id"),
            |retained: Option<RetainedSelection>, window| {
                let state = match (retained, explicit) {
                    (Some(existing), Some(target)) if existing.handle.entity_id() == target.entity_id() => existing,
                    (_, Some(target)) => Self::init_handle(target, focus, window, cx),
                    (Some(existing), None) => existing,
                    (None, None) => {
                        let handle = TextSelectionHandle::new(fallback.as_ref(), cx);
                        Self::init_handle(handle, focus, window, cx)
                    }
                };
                let pair = (state.handle.clone(), state.last_run.clone());
                (pair, state)
            },
        );
        let (layout_id, ()) = self.styled_text.request_layout(global_id, inspector_id, window, cx);
        (layout_id, SelectableLayoutState { handle, last_run })
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled_text.prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_cursor_style(CursorStyle::IBeam, hitbox);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .in_paint_order()
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&state.handle, window, cx);
        state.handle.register(registration, window, cx);
        let layout = self.styled_text.layout().clone();
        let run = TextSelectionRun::new(self.text.clone(), layout.clone(), bounds);
        *state.last_run.borrow_mut() = Some(run.clone());
        let projection = state.handle.update_runs(&[run], cx);
        let color = cx.theme().selection;
        for range in projection.ranges().iter().flatten().cloned() {
            paint_selection_range(self.text.as_ref(), &layout, range, color, window);
        }
        self.styled_text.paint(global_id, inspector_id, bounds, &mut (), &mut (), window, cx);
    }
}

/// Paint selection background quads for `range` in `text`, fitting each
/// logical line tightly to its glyphs instead of stretching short code lines
/// to the width of the longest line.
fn paint_selection_range(text: &str, layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
    if range.start >= range.end || range.end > text.len() {
        return;
    }
    let line_height = layout.line_height();
    let bounds = layout.bounds();
    let mut line_start = 0;
    for raw_line in text.split('\n') {
        let line_end = line_start + raw_line.len();
        let has_newline = line_end < text.len();
        let sel_start = range.start.max(line_start);
        let sel_end = range.end.min(line_end);
        let newline_selected = has_newline && range.start <= line_end && range.end > line_end;
        if (sel_start < sel_end || newline_selected)
            && let (Some(start), Some(end)) = (layout.position_for_index(sel_start), layout.position_for_index(sel_end))
        {
            if start.y == end.y {
                let right = if newline_selected { end.x + NEWLINE_TAIL } else { end.x };
                if right > start.x {
                    window.paint_quad(fill(Bounds::from_corners(start, point(right, start.y + line_height)), color));
                }
            } else {
                for quad in wrapped_quad_bounds(start, end, bounds, line_height, newline_selected) {
                    window.paint_quad(fill(quad, color));
                }
            }
        }
        line_start = line_end + usize::from(has_newline);
        if line_start > range.end {
            break;
        }
    }
}

/// Quads for a selection that spans multiple soft-wrapped visual rows inside a
/// single logical line.
fn wrapped_quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    newline_selected: bool,
) -> Vec<Bounds<Pixels>> {
    let mut quads = vec![Bounds::from_corners(start, point(bounds.right(), start.y + line_height))];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(point(bounds.left(), start.y + line_height), point(bounds.right(), end.y)));
    }
    let end_x = if newline_selected { end.x + NEWLINE_TAIL } else { end.x };
    if end_x > bounds.left() {
        quads.push(Bounds::from_corners(point(bounds.left(), end.y), point(end_x, end.y + line_height)));
    }
    quads
}

/// Join per-line highlighted code `(line_text, line_highlights)` with `'\n'`
/// into a single `SharedString` and byte-offset highlight list ready for
/// [`SelectableStyledText`].
pub fn flatten_code_lines(
    lines: &[(SharedString, Vec<(Range<usize>, HighlightStyle)>)],
) -> (SharedString, Vec<(Range<usize>, HighlightStyle)>) {
    if lines.is_empty() {
        return (SharedString::default(), Vec::new());
    }
    let total_bytes: usize = lines.iter().map(|(text, _)| text.len()).sum::<usize>() + lines.len().saturating_sub(1);
    let total_highlights: usize = lines.iter().map(|(_, h)| h.len()).sum();
    let mut joined = String::with_capacity(total_bytes);
    let mut highlights = Vec::with_capacity(total_highlights);
    for (ix, (line, line_highlights)) in lines.iter().enumerate() {
        if ix > 0 {
            joined.push('\n');
        }
        let base = joined.len();
        joined.push_str(line.as_ref());
        for (range, style) in line_highlights {
            let start = range.start.min(line.len());
            let end = range.end.min(line.len());
            if start < end && line.is_char_boundary(start) && line.is_char_boundary(end) {
                highlights.push((base + start..base + end, *style));
            }
        }
    }
    (SharedString::from(joined), highlights)
}

/// Format selected code as a Markdown fenced block when `language` is known,
/// choosing a fence longer than any backtick run inside `code`.
pub fn markdown_fenced_code(code: &str, language: Option<&str>) -> String {
    let trimmed = code.trim_end_matches('\n');
    let max_run = trimmed.as_bytes().split(|b| *b != b'`').map(<[u8]>::len).max().unwrap_or(0);
    let fence = "`".repeat(max_run.max(2) + 1);
    let lang = language.unwrap_or_default().trim();
    format!("{fence}{lang}\n{trimmed}\n{fence}")
}

/// Compact summary for a selection context menu header detail (e.g.
/// `"rust · 3 lines"`, `"4 lines"`, `"6 words"`, `"12 chars"`).
pub fn selection_summary(text: &str, language: Option<&str>) -> String {
    let trimmed = text.trim();
    let line_count = trimmed.lines().count();
    let size = if line_count > 1 {
        format!("{line_count} lines")
    } else {
        let words = trimmed.split_whitespace().count();
        if words > 1 {
            format!("{words} words")
        } else {
            let chars = trimmed.chars().count();
            if chars == 1 { "1 char".to_string() } else { format!("{chars} chars") }
        }
    };
    match language.map(str::trim).filter(|lang| !lang.is_empty()) {
        Some(lang) => format!("{lang} · {size}"),
        None => size,
    }
}

/// Position a floating selection toolbar relative to its container: centered
/// horizontally on the selection (clamped 8px inside `pane_width`), sitting
/// above `sel_top` when there is room or below `sel_bottom` otherwise.
/// Returns `None` when the selection has scrolled completely outside the
/// container `[0, pane_height]`.
pub fn selection_toolbar_origin(
    center_x: f32,
    sel_top: f32,
    sel_bottom: f32,
    toolbar_width: f32,
    pane_width: f32,
    pane_height: f32,
) -> Option<(f32, f32)> {
    if pane_width <= 0. || pane_height <= 0. || sel_bottom < 0. || sel_top > pane_height {
        return None;
    }
    let gap = 6.;
    let pad = 8.;
    let left = (center_x - toolbar_width * 0.5).min(pane_width - toolbar_width - pad).max(pad);
    let top = if sel_top - TOOLBAR_HEIGHT - gap >= 6. {
        sel_top - TOOLBAR_HEIGHT - gap
    } else {
        (sel_bottom + gap).min((pane_height - TOOLBAR_HEIGHT - pad).max(6.)).max(6.)
    };
    Some((left, top))
}

/// One action button in a floating selection toolbar.
pub struct SelectionToolbarAction {
    pub id: SharedString,
    pub label: SharedString,
    pub aria_label: SharedString,
    pub icon: Option<IconName>,
    pub tooltip: Option<SharedString>,
    pub primary: bool,
    pub on_click: Box<dyn Fn(&mut Window, &mut App)>,
}

/// Render a floating selection toolbar matching Dove's code-editor selection
/// toolbar (`panes/file/toolbar.rs`), recording its window bounds into
/// `bounds_slot` so clicks on the toolbar aren't treated as outside dismissals.
pub fn selection_toolbar(
    id: impl Into<ElementId>,
    left: f32,
    top: f32,
    actions: Vec<SelectionToolbarAction>,
    bounds_slot: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    t: &Tokens,
    cx: &App,
) -> AnyElement {
    let pill = h_flex()
        .id(id)
        .relative()
        .flex_none()
        .gap(px(2.))
        .p(px(4.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(9.))
        .shadow(vec![Tokens::drop_shadow(t, 8., 20., 0x80)])
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(canvas(move |bounds, _, _| bounds_slot.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .children(actions.into_iter().map(|action| {
            let on_click = action.on_click;
            let icon_only = action.label.is_empty();
            let primary_bg = with_alpha(t.purple, 0x29);
            let primary_hover = with_alpha(t.purple, 0x3b);
            let subtle_hover = t.surface_hover;
            let button = h_flex()
                .id(action.id.clone())
                .control(accesskit::Role::Button, action.aria_label, t)
                .flex_none()
                .gap(px(5.))
                .when(icon_only, |this| this.px(px(6.)).py(px(5.)))
                .when(!icon_only && action.primary, |this| this.pl(px(8.)).pr(px(9.)).py(px(4.)))
                .when(!icon_only && !action.primary, |this| this.px(px(8.)).py(px(4.)))
                .rounded(px(6.))
                .cursor_pointer()
                .when(action.primary, |this| {
                    this.bg(primary_bg).hover(move |style| style.bg(primary_hover)).font_weight(FontWeight::MEDIUM).text_color(t.purple)
                })
                .when(!action.primary, |this| {
                    this.hover(move |style| style.bg(subtle_hover)).text_color(if icon_only { t.text_secondary } else { t.text })
                })
                .text_size(px(12.))
                .when_some(action.icon, |this, icon| {
                    this.child(Icon::new(icon).size(px(13.)).text_color(if action.primary {
                        t.purple
                    } else if icon_only {
                        t.text_secondary
                    } else {
                        t.text_muted
                    }))
                })
                .when(!icon_only, |this| this.child(action.label))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_click(window, cx);
                });
            match action.tooltip {
                Some(tip) => button.managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)).into_any_element(),
                None => button.into_any_element(),
            }
        }));
    div().absolute().left(px(left)).top(px(top)).child(crate::motion::pop_in("selection-toolbar-pop", pill, 4., cx)).into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::{flatten_code_lines, markdown_fenced_code, selection_summary, selection_toolbar_origin};
    use gpui_kit::{HighlightStyle, SharedString};

    #[test]
    fn flatten_code_lines_joins_lines_and_offsets_highlights() {
        let kw = HighlightStyle::default();
        let lines = vec![
            (SharedString::from("fn a() {"), vec![(0..2, kw)]),
            (SharedString::from("    1"), vec![(4..5, kw), (0..99, kw)]),
            (SharedString::from("}"), vec![]),
        ];
        let (joined, highlights) = flatten_code_lines(&lines);
        assert_eq!(joined.as_ref(), "fn a() {\n    1\n}");
        // Line 0: 0..2; Line 1 starts at byte 9 ("fn a() {\n"), so 4..5 -> 13..14, clamped 0..5 -> 9..14.
        assert_eq!(highlights.len(), 3);
        assert_eq!(highlights[0].0, 0..2);
        assert_eq!(highlights[1].0, 13..14);
        assert_eq!(highlights[2].0, 9..14);
        assert_eq!(&joined[highlights[0].0.clone()], "fn");
        assert_eq!(&joined[highlights[1].0.clone()], "1");
        assert_eq!(&joined[highlights[2].0.clone()], "    1");
    }

    #[test]
    fn flatten_code_lines_handles_empty_and_multibyte_utf8() {
        assert_eq!(flatten_code_lines(&[]).0.as_ref(), "");
        let style = HighlightStyle::default();
        let lines = vec![
            (SharedString::from("let φ = 1.618;"), vec![(4..6, style), (5..6, style)]),
            (SharedString::from("φ"), vec![(0..2, style)]),
        ];
        let (joined, highlights) = flatten_code_lines(&lines);
        // Byte 5 is inside 'φ' (2 bytes at 4..6), so 5..6 is dropped safely.
        assert_eq!(highlights.len(), 2);
        assert_eq!(&joined[highlights[0].0.clone()], "φ");
        assert_eq!(&joined[highlights[1].0.clone()], "φ");
    }

    #[test]
    fn markdown_fenced_code_uses_longer_fence_when_code_contains_backticks() {
        assert_eq!(markdown_fenced_code("let x = 1;\n", Some("rust")), "```rust\nlet x = 1;\n```");
        assert_eq!(markdown_fenced_code("```rust\nfn main() {}\n```", Some("markdown")), "````markdown\n```rust\nfn main() {}\n```\n````");
    }

    #[test]
    fn selection_summary_formats_lines_words_chars_and_language() {
        assert_eq!(selection_summary("a\nb\nc", Some("rust")), "rust · 3 lines");
        assert_eq!(selection_summary("one two three", None), "3 words");
        assert_eq!(selection_summary("fibonacci", Some("rust")), "rust · 9 chars");
        assert_eq!(selection_summary("x", None), "1 char");
    }

    #[test]
    fn selection_toolbar_origin_places_above_below_and_clamps_inside_pane() {
        // Room above: sits 6px above sel_top, centered on center_x.
        assert_eq!(selection_toolbar_origin(200., 120., 140., 220., 400., 500.), Some((90., 80.)));
        // Near left edge: clamped to 8px.
        assert_eq!(selection_toolbar_origin(30., 120., 140., 220., 400., 500.), Some((8., 80.)));
        // Near right edge: clamped to pane_width - width - 8.
        assert_eq!(selection_toolbar_origin(380., 120., 140., 220., 400., 500.), Some((172., 80.)));
        // Near top edge: flips below sel_bottom + 6.
        assert_eq!(selection_toolbar_origin(200., 20., 40., 220., 400., 500.), Some((90., 46.)));
        // Scrolled completely out of viewport: hidden.
        assert_eq!(selection_toolbar_origin(200., -40., -5., 220., 400., 500.), None);
        assert_eq!(selection_toolbar_origin(200., 520., 540., 220., 400., 500.), None);
    }

    #[test]
    fn selectable_code_supports_drag_multiclick_and_cross_textview_selection() {
        use gpui_kit::base::{Root, TextSelection, TextSelectionHandle};
        use gpui_kit::component::text::{TextView, TextViewState};
        use gpui_kit::component::v_flex;
        use gpui_kit::{
            AppContext as _, Context, HighlightStyle, IntoElement, Modifiers, MouseButton, ParentElement as _, Render, Styled as _, Window,
            WindowOptions, div, point, px,
        };

        struct CodeAndProse {
            prose: gpui_kit::Entity<TextViewState>,
            code_handle: TextSelectionHandle,
            code_text: SharedString,
            highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
        }

        impl Render for CodeAndProse {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .size_full()
                    .p(px(10.))
                    .gap(px(8.))
                    .child(div().w(px(300.)).child(TextView::new(&self.prose).selectable(true)))
                    .child(
                        div().w(px(300.)).whitespace_nowrap().text_size(px(12.)).line_height(px(18.)).child(
                            super::SelectableStyledText::with_handle("code-test", self.code_handle.clone(), self.code_text.clone())
                                .highlights(self.highlights.clone()),
                        ),
                    )
            }
        }

        let cx = gpui_test::TestAppContext::single();
        let handle = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let content = cx.new(|cx| {
                    let code_text = SharedString::from("pub fn fibonacci(n: u32) -> u64 {\n    n as u64\n}");
                    CodeAndProse {
                        prose: cx.new(|cx| TextViewState::markdown("Intro prose line", cx)),
                        code_handle: TextSelectionHandle::new(code_text.as_ref(), cx),
                        code_text,
                        highlights: vec![(0..3, HighlightStyle::default()), (4..6, HighlightStyle::default())],
                    }
                });
                cx.new(|cx| Root::new(content, window, cx))
            })
            .expect("the test platform opens windows")
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        // Drag-select across both prose (TextView) and the syntax-highlighted code block.
        vcx.simulate_mouse_down(point(px(12.), px(18.)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(point(px(280.), px(95.)), Some(MouseButton::Left), Modifiers::default());
        vcx.simulate_mouse_up(point(px(280.), px(95.)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();

        let cross = vcx.update(TextSelection::selected_text);
        assert!(cross.contains("Intro prose line"), "expected prose in cross-selection, got: {cross:?}");
        assert!(cross.contains("pub fn fibonacci"), "expected code in cross-selection, got: {cross:?}");
        let prose_pos = cross.find("Intro prose line").unwrap();
        let code_pos = cross.find("pub fn fibonacci").unwrap();
        assert!(prose_pos < code_pos, "expected prose before code in reading order, got: {cross:?}");

        // Clear and drag-select strictly inside the multi-line code block.
        vcx.update(TextSelection::clear);
        vcx.run_until_parked();
        vcx.simulate_mouse_down(point(px(12.), px(46.)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(point(px(240.), px(72.)), Some(MouseButton::Left), Modifiers::default());
        vcx.simulate_mouse_up(point(px(240.), px(72.)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();

        let code_only = vcx.update(TextSelection::selected_text);
        assert!(code_only.contains("pub fn fibonacci"), "expected first code line selected, got: {code_only:?}");
        assert!(code_only.contains("n as u64"), "expected second code line selected, got: {code_only:?}");
        assert!(!code_only.contains("Intro prose"), "expected prose excluded, got: {code_only:?}");

        // Double-click a word inside the syntax-highlighted code block.
        vcx.update(TextSelection::clear);
        vcx.run_until_parked();
        let word_pos = point(px(72.), px(46.));
        vcx.simulate_event(gpui_kit::MouseDownEvent {
            position: word_pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_event(gpui_kit::MouseUpEvent {
            position: word_pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
        });
        vcx.run_until_parked();

        let word = vcx.update(TextSelection::selected_text);
        assert_eq!(word, "fibonacci", "expected double-click to select identifier, got: {word:?}");

        // Triple-click selects the entire logical line.
        vcx.simulate_event(gpui_kit::MouseDownEvent {
            position: word_pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 3,
            first_mouse: false,
        });
        vcx.simulate_event(gpui_kit::MouseUpEvent {
            position: word_pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 3,
        });
        vcx.run_until_parked();

        let line = vcx.update(TextSelection::selected_text);
        assert_eq!(line, "pub fn fibonacci(n: u32) -> u64 {", "expected triple-click to select logical line, got: {line:?}");
    }

    #[test]
    fn stop_propagating_click_does_not_stick_selection() {
        use gpui_kit::base::{Root, TextSelection, TextSelectionHandle};
        use gpui_kit::component::text::{TextView, TextViewState};
        use gpui_kit::component::v_flex;
        use gpui_kit::{
            AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _,
            Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, WindowOptions, div, point, px,
        };

        struct CodeWithButton {
            code_handle: TextSelectionHandle,
            code_text: SharedString,
            prose: Entity<TextViewState>,
            clicked: bool,
        }

        impl Render for CodeWithButton {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .size_full()
                    .p(px(12.))
                    .gap(px(8.))
                    .child(div().w(px(360.)).text_size(px(12.)).line_height(px(18.)).child(super::SelectableStyledText::with_handle(
                        "test-code-btn",
                        self.code_handle.clone(),
                        self.code_text.clone(),
                    )))
                    .child(div().w(px(360.)).text_size(px(12.)).line_height(px(18.)).child(TextView::new(&self.prose).selectable(true)))
                    .child(div().id("stop-prop-btn").w(px(120.)).h(px(28.)).child("Dismiss").on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.clicked = true;
                            cx.notify();
                        },
                    )))
            }
        }

        let cx = gpui_test::TestAppContext::single();
        let content_entity = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = content_entity.clone();
        let handle = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let content = cx.new(|cx| {
                    let code_text = SharedString::from("let next = prev + curr;\nprev = curr;");
                    CodeWithButton {
                        code_handle: TextSelectionHandle::new(code_text.as_ref(), cx),
                        code_text,
                        prose: cx.new(|cx| TextViewState::markdown("Trailing prose line", cx)),
                        clicked: false,
                    }
                });
                *slot.borrow_mut() = Some(content.clone());
                cx.new(|cx| Root::new(content, window, cx))
            })
            .expect("the test platform opens windows")
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        // Click the button below the prose that calls `cx.stop_propagation()` in `on_click`.
        vcx.simulate_click(point(px(40.), px(90.)), Modifiers::default());
        vcx.run_until_parked();
        let clicked = vcx.read(|cx| content_entity.borrow().as_ref().unwrap().read(cx).clicked);
        assert!(clicked, "expected stop-propagating button click to fire");

        // Now drag-select inside the first line of the code block. Before the
        // MouseUp capture fix, `is_selecting` stayed stuck from the button click
        // and this drag spilled down through the trailing prose.
        vcx.simulate_mouse_down(point(px(12.), px(18.)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(point(px(120.), px(18.)), Some(MouseButton::Left), Modifiers::default());
        vcx.simulate_mouse_up(point(px(120.), px(18.)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();

        let selected = vcx.update(TextSelection::selected_text);
        assert!(selected.contains("let next"), "expected first code line selected, got: {selected:?}");
        assert!(
            !selected.contains("Trailing prose"),
            "selection must not spill into prose after clicking stop-propagating button, got: {selected:?}"
        );
    }

    #[test]
    fn selectable_text_hands_off_focus_and_copies_multibyte_utf8() {
        use gpui_kit::base::{Root, TextSelection};
        use gpui_kit::component::v_flex;
        use gpui_kit::{
            AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _,
            Render, SharedString, Styled as _, Window, WindowOptions, div, point, px,
        };

        struct FocusHandoffView {
            host_focus: FocusHandle,
            other_focus: FocusHandle,
            text: SharedString,
        }

        impl Render for FocusHandoffView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                v_flex()
                    .size_full()
                    .p(px(10.))
                    .gap(px(8.))
                    .track_focus(&self.host_focus)
                    .child(div().w(px(300.)).text_size(px(12.)).line_height(px(18.)).child(
                        super::SelectableStyledText::new("utf8-focus-test", self.text.clone()).focus_handle(self.host_focus.clone()),
                    ))
                    .child(div().id("other-input").track_focus(&self.other_focus).w(px(300.)).h(px(24.)))
            }
        }

        let cx = gpui_test::TestAppContext::single();
        let view_slot = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = view_slot.clone();
        let handle = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let content = cx.new(|cx| {
                    let host_focus = cx.focus_handle();
                    let other_focus = cx.focus_handle();
                    other_focus.focus(window, cx);
                    FocusHandoffView { host_focus, other_focus, text: SharedString::from("let φ = \"café — 日本語\";") }
                });
                *slot.borrow_mut() = Some(content.clone());
                cx.new(|cx| Root::new(content, window, cx))
            })
            .expect("the test platform opens windows")
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let initially_other = vcx.update(|window, cx| view_slot.borrow().as_ref().unwrap().read(cx).other_focus.is_focused(window));
        assert!(initially_other, "expected other input to start focused");

        vcx.simulate_mouse_down(point(px(12.), px(18.)), MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(point(px(260.), px(18.)), Some(MouseButton::Left), Modifiers::default());
        vcx.simulate_mouse_up(point(px(260.), px(18.)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();

        let host_focused = vcx.update(|window, cx| view_slot.borrow().as_ref().unwrap().read(cx).host_focus.is_focused(window));
        assert!(host_focused, "selecting text should move focus to host focus handle");

        let selected = vcx.update(TextSelection::selected_text);
        assert!(selected.contains("φ"), "expected multi-byte Greek character in selection, got: {selected:?}");
        assert!(selected.contains("café"), "expected accented UTF-8 text in selection, got: {selected:?}");
    }
}
