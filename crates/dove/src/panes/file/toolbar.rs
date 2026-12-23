//! The selection toolbar ("Dove IDE · Code view"): over a selection, Ask
//! (purple), Fix, Explain and Give to an agent, with its shortcut. And
//! which line a press on the line numbers is on.

use gpui_kit::assets::IconName;
use gpui_kit::base::TextSelection;
use gpui_kit::component::{
    Icon,
    input::{self, OverviewRulerDecoration, OverviewRulerLane, RopeExt as _},
};

use gpui_kit::*;

use super::{Ask, FilePanel};
use crate::{
    kit::{self, Menu, MenuEvent, MenuItem, SelectionToolbarAction, selection_summary, selection_toolbar, selection_toolbar_origin},
    panes::agents_panel::{self, CodeRef},
    theme::{Tokens, tokens, with_alpha},
};

/// Active selection in rendered Markdown mode, driving the floating selection
/// toolbar above the highlighted passage.
pub(super) struct RenderedSelectionPopup {
    pub text: String,
    pub lines: Option<(u32, u32)>,
    pub start: Point<Pixels>,
    pub end: Point<Pixels>,
    pub scroll_y: Pixels,
}

/// The toolbar's height, and how far left of the selection's end it
/// starts.
const HEIGHT: f32 = 37.;
const LEAD: f32 = 11.;

/// Where the toolbar goes in a pane `pane_width` wide: its left edge just
/// before `end_x`, kept 8px inside the pane; its bottom on `top`, or under
/// `bottom` when there is no room above.
pub(crate) fn toolbar_origin(end_x: f32, top: f32, bottom: f32, width: f32, pane_width: f32) -> (f32, f32) {
    let left = (end_x - LEAD).min(pane_width - width - 8.).max(8.);
    let y = if top - HEIGHT >= 0. { top - HEIGHT } else { bottom + 2. };
    (left, y)
}

impl FilePanel {
    /// The selection's mark on the scrollbar (4315's mark/selection: blue
    /// across the track), moved whenever the selection changes. Whole lines
    /// end at the next line's start, which is not marked.
    pub(super) fn sync_selection_mark(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let mut range = editor.selected_range();
        if range.end > range.start && editor.text().offset_to_point(range.end).column == 0 {
            range.end -= 1;
        }
        if range == self.selection_mark.1 {
            return;
        }
        self.selection_mark.1 = range.clone();
        let marks = if range.is_empty() {
            Vec::new()
        } else {
            vec![OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Full).with_color(tokens(cx).blue)]
        };
        self.selection_mark.0.set(marks, cx);
    }

    /// The selection band over the line numbers: 4315 and 11325 light the
    /// selected rows whole, numbers included; the editor paints the code's
    /// part.
    pub(super) fn render_selection_gutter(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.load_error.is_some() || self.rendered || !window.is_window_active() {
            return None;
        }
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        if range.is_empty() || !editor.focus_handle(cx).is_focused(window) {
            return None;
        }
        let rope = editor.text();
        let first = rope.offset_to_point(range.start).row;
        let mut last = rope.offset_to_point(range.end).row;
        if last > first && rope.line_start_offset(last) == range.end {
            last -= 1;
        }
        let visible = editor.visible_row_range()?;
        let pane = self.bounds.get();
        let color = with_alpha(tokens(cx).accent_border, 0x29);
        let rows: Vec<Div> = (first.max(visible.start)..=last.min(visible.end.saturating_sub(1)))
            .filter_map(|row| {
                let start = rope.line_start_offset(row);
                let line = editor.range_to_bounds(&(start..start))?;
                Some(div().absolute().left_0().top(line.top() - pane.top()).w(super::gutter::WIDTH).h(line.size.height).bg(color))
            })
            .collect();
        (!rows.is_empty()).then(|| div().absolute().top_0().left_0().size_full().children(rows).into_any_element())
    }

    /// The toolbar over a selection made in the focused editor, while no
    /// menu or popover covers it — or over a selection in rendered Markdown.
    pub(super) fn render_selection_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.menu.is_some() || self.peek.is_some() || self.quick_fix.is_some() || self.rename.is_some() || self.load_error.is_some() {
            return None;
        }
        if self.rendered {
            return self.render_rendered_selection_toolbar(cx);
        }
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        // Explain's answer under the selection takes the toolbar's place
        // (162146 "Explain the selection").
        if range.is_empty()
            || !editor.focus_handle(cx).is_focused(window)
            || self.is_next_edit_selection(&range)
            || self.ai.explain.is_some()
        {
            return None;
        }
        let rope = editor.text();
        let start = rope.line_start_offset(rope.offset_to_point(range.start).row);
        let first = editor.range_to_bounds(&(start..start))?;
        // A selection of whole lines ends at the next line's start: the
        // toolbar goes by the last selected line's end (4315).
        let end_row = rope.offset_to_point(range.end).row;
        let end_at = if end_row > 0 && rope.line_start_offset(end_row) == range.end && range.start < range.end {
            rope.line_end_offset(end_row - 1).max(range.start)
        } else {
            range.end
        };
        let end = editor.range_to_bounds(&(end_at..end_at)).unwrap_or(first);
        let pane = self.bounds.get();
        let t = tokens(cx);
        let width = 356.;
        let (left, top) = toolbar_origin(
            f32::from(end.right() - pane.left()),
            f32::from(first.top() - pane.top()),
            f32::from(end.bottom() - pane.top()),
            width,
            f32::from(pane.size.width),
        );
        let button = |id: &'static str, label: &'static str, ask: Ask, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .flex_none()
                .px(px(9.))
                .py(px(4.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(t.surface_hover))
                .text_size(px(12.))
                .text_color(t.text)
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.send_to_agents(ask.clone(), window, cx)))
        };
        Some(
            div()
                .id("selection-toolbar")
                .absolute()
                .left(px(left))
                .top(px(top))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.))
                .p(px(4.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_default)
                .rounded(px(9.))
                .shadow(vec![Tokens::drop_shadow(&t, 8., 20., 0x80)])
                .occlude()
                .child(
                    div()
                        .id("toolbar-ask")
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(8.))
                        .pr(px(9.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .bg(with_alpha(t.purple, 0x29))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.purple)
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                        .child("Ask")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_to_agents(Ask::AboutCode, window, cx))),
                )
                .child(button("toolbar-fix", "Fix", Ask::Fix, cx))
                .child(button("toolbar-explain", "Explain", Ask::Explain, cx))
                .child(
                    div()
                        .id("toolbar-give")
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap(px(6.))
                        .px(px(9.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(t.surface_hover))
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_secondary))
                        .child("Give to an agent")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_to_agents(Ask::NewTask, window, cx))),
                )
                .child(kit::kbd("Ctrl I", &t))
                .into_any_element(),
        )
    }

    /// Map the active rendered Markdown selection's source byte range to 1-based
    /// inclusive line numbers in the underlying Markdown file.
    pub(super) fn rendered_selected_lines(&self, cx: &App) -> Option<(u32, u32)> {
        let range = self.rendered_view.as_ref()?.read(cx).selected_source_range()?;
        if range.is_empty() {
            return None;
        }
        let rope = self.editor.read(cx).text();
        let len = rope.len();
        let start = rope.offset_to_point(range.start.min(len));
        let end = rope.offset_to_point(range.end.min(len));
        Some(super::ask::lines_of(start.row, end.row, end.column))
    }

    /// Build a [`CodeRef`] for a rendered Markdown selection.
    pub(super) fn rendered_code_ref(&self, text: String, lines: Option<(u32, u32)>) -> CodeRef {
        let line_count = text.lines().count().max(1) as u32;
        CodeRef { path: self.path.clone(), lines: lines.or(Some((1, line_count))), text: Some(text) }
    }

    /// Settle a left-button drag or multi-click inside rendered Markdown and
    /// open the floating selection toolbar when text is highlighted.
    pub(super) fn finish_rendered_selection_gesture(&mut self, end: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.rendered_selection_press.take() else { return };
        let view = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = TextSelection::selected_text(window, cx);
            let _ = view.update(cx, |this, cx| {
                let selected = this.rendered_view.as_ref().map(|rv| rv.read(cx).selected_text().trim().to_string()).unwrap_or_default();
                if selected.is_empty() || !this.rendered || this.menu.is_some() {
                    if this.rendered_selection_popup.take().is_some() {
                        cx.notify();
                    }
                    return;
                }
                let lines = this.rendered_selected_lines(cx);
                let scroll_y = this.rendered_view.as_ref().map_or(px(0.), |rv| rv.read(cx).list_state().scroll_px_offset_for_scrollbar().y);
                this.rendered_selection_popup = Some(RenderedSelectionPopup { text: selected, lines, start, end, scroll_y });
                cx.notify();
            });
        });
    }

    /// Quote rendered Markdown selection in the agents panel composer.
    fn rendered_ask_selection(&mut self, text: String, lines: Option<(u32, u32)>, window: &mut Window, cx: &mut Context<Self>) {
        self.rendered_selection_popup = None;
        TextSelection::clear(window, cx);
        let code = self.rendered_code_ref(text, lines);
        window.defer(cx, move |window, cx| agents_panel::add_context(code, window, cx));
        cx.notify();
    }

    /// Ask AI to explain a rendered Markdown selection in the agents panel.
    fn rendered_explain_selection(&mut self, text: String, lines: Option<(u32, u32)>, window: &mut Window, cx: &mut Context<Self>) {
        self.rendered_selection_popup = None;
        TextSelection::clear(window, cx);
        let code = self.rendered_code_ref(text, lines);
        let prompt = format!("Explain this passage from `{}`.", self.name);
        window.defer(cx, move |window, cx| agents_panel::ask(prompt, Some(code), window, cx));
        cx.notify();
    }

    /// Copy rendered Markdown selection and dismiss the floating toolbar.
    fn rendered_copy_selection(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.rendered_selection_popup = None;
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        TextSelection::clear(window, cx);
        cx.notify();
    }

    /// Right-click context menu for highlighted text in rendered Markdown.
    pub(super) fn open_rendered_selection_menu(
        &mut self,
        text: String,
        lines: Option<(u32, u32)>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let detail = match lines {
            Some((first, last)) if first == last => format!("{} {first}", self.name),
            Some((first, last)) => format!("{} {first}–{last}", self.name),
            None => selection_summary(&text, None),
        };
        let copy_kbd = crate::palette::keys_in(&input::Copy, &["TextView", "Root"], cx).unwrap_or_default();
        let (ask_text, explain_text, add_text, copy_text) = (text.clone(), text.clone(), text.clone(), text);
        let (ask_view, explain_view, add_view, copy_view) = (weak.clone(), weak.clone(), weak.clone(), weak);
        let items = vec![
            MenuItem::header("Selection", Some(SharedString::from(detail))),
            MenuItem::new("Ask AI about this").ai().on_select(move |window, cx| {
                ask_view.update(cx, |this, cx| this.rendered_ask_selection(ask_text.clone(), lines, window, cx)).ok();
            }),
            MenuItem::new("Explain").ai().on_select(move |window, cx| {
                explain_view.update(cx, |this, cx| this.rendered_explain_selection(explain_text.clone(), lines, window, cx)).ok();
            }),
            MenuItem::new("Add to chat").icon(IconName::Plus).detail("as context").on_select(move |window, cx| {
                add_view.update(cx, |this, cx| this.rendered_ask_selection(add_text.clone(), lines, window, cx)).ok();
            }),
            MenuItem::separator(),
            MenuItem::new("Copy").icon(IconName::Copy).kbd(copy_kbd).on_select(move |window, cx| {
                copy_view.update(cx, |this, cx| this.rendered_copy_selection(copy_text.clone(), window, cx)).ok();
            }),
        ];
        let menu = cx.new(|cx| Menu::new(items, position + point(px(2.), px(2.)), Anchor::TopLeft, window, cx).width(248.));
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, _, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// Floating selection toolbar shown above highlighted text in rendered
    /// Markdown mode.
    fn render_rendered_selection_toolbar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.rendered_selection_popup.as_ref()?;
        let pane = self.bounds.get();
        let current_scroll = self.rendered_view.as_ref().map_or(px(0.), |rv| rv.read(cx).list_state().scroll_px_offset_for_scrollbar().y);
        let scroll_delta = current_scroll - popup.scroll_y;
        let sel_top = f32::from(popup.start.y.min(popup.end.y) - pane.top() + scroll_delta) - 14.;
        let sel_bottom = f32::from(popup.start.y.max(popup.end.y) - pane.top() + scroll_delta) + 12.;
        let center_x = f32::from((popup.start.x + popup.end.x) * 0.5 - pane.left());
        let (left, top) =
            selection_toolbar_origin(center_x, sel_top, sel_bottom, 246., f32::from(pane.size.width), f32::from(pane.size.height))?;
        let t = tokens(cx);
        let weak = cx.weak_entity();
        let lines = popup.lines;
        let (ask_text, explain_text, add_text, copy_text) =
            (popup.text.clone(), popup.text.clone(), popup.text.clone(), popup.text.clone());
        let (ask_view, explain_view, add_view, copy_view) = (weak.clone(), weak.clone(), weak.clone(), weak);
        let actions = vec![
            SelectionToolbarAction {
                id: "md-selection-ask".into(),
                label: "Ask".into(),
                aria_label: "Ask AI about selection".into(),
                icon: Some(IconName::Sparkles),
                tooltip: Some("Ask AI about this passage".into()),
                primary: true,
                on_click: Box::new(move |window, cx| {
                    ask_view.update(cx, |this, cx| this.rendered_ask_selection(ask_text.clone(), lines, window, cx)).ok();
                }),
            },
            SelectionToolbarAction {
                id: "md-selection-explain".into(),
                label: "Explain".into(),
                aria_label: "Explain selection".into(),
                icon: None,
                tooltip: Some("Ask AI to explain this passage".into()),
                primary: false,
                on_click: Box::new(move |window, cx| {
                    explain_view.update(cx, |this, cx| this.rendered_explain_selection(explain_text.clone(), lines, window, cx)).ok();
                }),
            },
            SelectionToolbarAction {
                id: "md-selection-add".into(),
                label: "Add to chat".into(),
                aria_label: "Add selection to chat".into(),
                icon: None,
                tooltip: Some("Attach as context in the chat box".into()),
                primary: false,
                on_click: Box::new(move |window, cx| {
                    add_view.update(cx, |this, cx| this.rendered_ask_selection(add_text.clone(), lines, window, cx)).ok();
                }),
            },
            SelectionToolbarAction {
                id: "md-selection-copy".into(),
                label: SharedString::default(),
                aria_label: "Copy selection".into(),
                icon: Some(IconName::Copy),
                tooltip: Some("Copy".into()),
                primary: false,
                on_click: Box::new(move |window, cx| {
                    copy_view.update(cx, |this, cx| this.rendered_copy_selection(copy_text.clone(), window, cx)).ok();
                }),
            },
        ];
        Some(selection_toolbar("md-selection-toolbar", left, top, actions, self.rendered_toolbar_bounds.clone(), &t, cx))
    }

    /// The 0-based line whose number is under `position`, when it is on
    /// the gutter (the editor's bounds include it; the code starts
    /// [`super::gutter::WIDTH`] in).
    pub(super) fn gutter_line_at(&self, position: Point<Pixels>, cx: &App) -> Option<usize> {
        if self.load_error.is_some() || self.rendered {
            return None;
        }
        let editor = self.editor.read(cx);
        let bounds = editor.input_bounds();
        if !bounds.contains(&position) || position.x >= bounds.left() + super::gutter::WIDTH {
            return None;
        }
        // Only the shown lines: range_to_bounds puts a line above them on
        // the first shown one.
        let rows = editor.visible_row_range()?;
        let rope = editor.text();
        rows.take_while(|&line| line < rope.lines_len()).find(|&line| {
            let start = rope.line_start_offset(line);
            editor.range_to_bounds(&(start..start)).is_some_and(|bounds| position.y >= bounds.top() && position.y < bounds.bottom())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::toolbar_origin;

    #[test]
    fn the_toolbar_sits_above_the_selection_and_inside_the_pane() {
        // 4315: the selection ends at x 441, its first line's top at 437.
        assert_eq!(toolbar_origin(441., 437., 498., 356., 830.), (430., 400.));
        assert_eq!(toolbar_origin(800., 437., 498., 356., 830.), (466., 400.));
        assert_eq!(toolbar_origin(441., 20., 40., 356., 830.), (430., 42.));
    }
}
