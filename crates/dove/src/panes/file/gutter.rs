//! The editor's gutter and scrollbar as "Dove IDE · Code view" draws them:
//! line numbers right-aligned in a 44px column with 12px to spare, a 3px
//! bar right after it (git's mark, or the colour of the agent who changed
//! the lines), the code 10px further on; the breakpoint dot left of the
//! numbers. On the right a 6px track 2px from the edge, a rounded thumb, and
//! the agents' marks across the track's full width.

use std::rc::Rc;

use gpui_kit::component::{
    input::{EditorScrollbarContext, EditorState, GutterGeometry},
    scroll::{Scrollbar, ScrollbarHandle as _, ScrollbarMode, ScrollbarThumbStyle},
};
use gpui_kit::*;

use crate::theme::tokens;

/// The numbers' column, its padding, the debug lane and the gap to the code.
pub(super) const GEOMETRY: GutterGeometry = GutterGeometry {
    min_column: px(44.),
    number_left: px(18.),
    number_right: px(12.),
    lane_left: px(3.),
    text_gap: px(10.),
};
/// The gutter's width from the editor's left edge to the code: the numbers'
/// column, the change bar and the gap.
pub(super) const WIDTH: Pixels = px(44. + 3. + 10.);
/// Room above the first line.
const PADDING_TOP: Pixels = px(4.);
/// The scrollbar's track: its width, and its distance from the right edge
/// (2px in 4315). The overview ruler's marks are drawn on the same track.
const TRACK_WIDTH: Pixels = px(6.);
const TRACK_RIGHT: Pixels = px(2.);

/// Give `editor` the design's gutter and scrollbar.
pub(super) fn install(editor: &Entity<EditorState>, cx: &mut App) {
    editor.update(cx, |editor, cx| {
        editor.set_gutter_geometry(Some(GEOMETRY), cx);
        editor.set_padding_top(Some(PADDING_TOP), cx);
        editor.set_scrollbar_track(Some((TRACK_WIDTH, TRACK_RIGHT)));
        editor.set_scrollbar_renderer(Some(Rc::new(scrollbar)));
        // The hover card lights its word as a chip (12972).
        editor.set_hover_highlight(false);
        // A folded line ends in ⋯; clicking it unfolds the block.
        editor.set_fold_placeholder_renderer(Some(Rc::new(fold_placeholder)), cx);
    });
}

/// The pill after a folded line's text: three dots on a veil, as code
/// editors mark a fold. It paints with the theme it finds, so a theme change
/// needs nothing here.
fn fold_placeholder(_line: usize) -> AnyElement {
    const MARGIN: Pixels = px(6.);
    const PILL_WIDTH: Pixels = px(22.);
    const PILL_HEIGHT: Pixels = px(14.);
    const DOT: Pixels = px(2.5);
    canvas(
        |_, _, _| {},
        |bounds, _, window, cx| {
            let t = tokens(cx);
            let pill = Bounds::new(point(bounds.left() + MARGIN, bounds.top()), gpui_kit::size(PILL_WIDTH, PILL_HEIGHT));
            window.paint_quad(fill(pill, t.veil(0x1f)).corner_radii(px(4.)));
            let middle = pill.center();
            for step in [-4., 0., 4.] {
                let dot = Bounds::new(point(middle.x + px(step) - DOT / 2., middle.y - DOT / 2.), gpui_kit::size(DOT, DOT));
                window.paint_quad(fill(dot, t.text_muted).corner_radii(DOT / 2.));
            }
        },
    )
    .w(MARGIN + PILL_WIDTH)
    .h(PILL_HEIGHT)
    .into_any_element()
}

/// The track and thumb, in the theme's veils; the overview ruler's marks
/// are painted under it by the editor.
fn scrollbar(context: EditorScrollbarContext, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let (track, thumb, hover, active) = (t.veil(0x08), t.veil(0x14), t.veil(0x24), t.veil(0x33));
    // The bar sits on the bounds it is given, not on its element: the
    // editor's viewport, less the room on the right.
    let viewport = context.viewport_bounds();
    let inset = Bounds::new(viewport.origin, gpui_kit::size(viewport.size.width - TRACK_RIGHT, viewport.size.height));
    let bar = Scrollbar::new(&context).viewport_bounds(inset).axis(context.axis()).mode(ScrollbarMode::Always).styles(|styles| {
        let thumb_style = |bg: Hsla| move |style: ScrollbarThumbStyle| {
            style.bg(bg).width(TRACK_WIDTH).inset(px(0.)).radius(TRACK_WIDTH / 2.)
        };
        styles
            .track(|style| style.bg(track).width(TRACK_WIDTH))
            .track_hover(|style| style.bg(track).width(TRACK_WIDTH))
            .track_active(|style| style.bg(track).width(TRACK_WIDTH))
            .thumb(thumb_style(thumb))
            .thumb_hover(thumb_style(hover))
            .thumb_active(thumb_style(active))
    });
    div().size_full().relative().child(bar).into_any_element()
}
