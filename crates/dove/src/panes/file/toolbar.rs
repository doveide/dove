//! The selection toolbar ("Dove IDE · Code view"): over a selection, Ask
//! (purple), Fix, Explain and Give to an agent, with its shortcut. And
//! which line a press on the line numbers is on.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{OverviewRulerDecoration, OverviewRulerLane, RopeExt as _},
};

use gpui_kit::*;

use super::{Ask, FilePanel};
use crate::{
    kit,
    theme::{Tokens, tokens, with_alpha},
};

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
                Some(
                    div()
                        .absolute()
                        .left_0()
                        .top(line.top() - pane.top())
                        .w(super::gutter::WIDTH)
                        .h(line.size.height)
                        .bg(color),
                )
            })
            .collect();
        (!rows.is_empty()).then(|| div().absolute().top_0().left_0().size_full().children(rows).into_any_element())
    }

    /// The toolbar over a selection made in the focused editor, while no
    /// menu or popover covers it.
    pub(super) fn render_selection_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.menu.is_some() || self.peek.is_some() || self.quick_fix.is_some() || self.rename.is_some() || self.load_error.is_some() || self.rendered {
            return None;
        }
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        // Explain's answer under the selection takes the toolbar's place
        // (162146 "Explain the selection").
        if range.is_empty() || !editor.focus_handle(cx).is_focused(window) || self.is_next_edit_selection(&range) || self.ai.explain.is_some() {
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
                .hover(|style| style.bg(t.veil(0x12)))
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
                .border_color(t.veil(0x1f))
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
                        .hover(|style| style.bg(t.veil(0x12)))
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
