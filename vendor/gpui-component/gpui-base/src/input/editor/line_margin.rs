// dove patch (line margin): a column the application draws left of the
// gutter, line by line, as an editor's blame shows who changed each line.
//! The editor lays out its lines; the application gets where each visible
//! buffer line sits and returns one element that fills the column. The
//! host moves the line numbers right by the column's width itself (with its
//! `GutterGeometry`), so the column is the gutter's leftmost part.

use std::rc::Rc;

use gpui::{AnyElement, App, Pixels, Window};

/// One visible buffer line: `top` from the top of the editor's visible
/// area, `height` its rows (more than one when soft wrapped).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarginLine {
    pub line: usize,
    pub top: Pixels,
    pub height: Pixels,
}

type RenderMargin = Rc<dyn Fn(&[MarginLine], &mut Window, &mut App) -> AnyElement>;

/// Set with `EditorState::set_line_margin`.
#[derive(Clone)]
pub struct LineMargin {
    pub width: Pixels,
    render: RenderMargin,
}

impl LineMargin {
    /// A column `width` wide drawn by `render` from the visible lines.
    pub fn new(width: Pixels, render: impl Fn(&[MarginLine], &mut Window, &mut App) -> AnyElement + 'static) -> Self {
        Self { width, render: Rc::new(render) }
    }

    pub(crate) fn render(&self, lines: &[MarginLine], window: &mut Window, cx: &mut App) -> AnyElement {
        (self.render)(lines, window, cx)
    }
}

impl std::fmt::Debug for LineMargin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineMargin").field("width", &self.width).finish()
    }
}
