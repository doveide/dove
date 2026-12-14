//! The chat's turn navigator: a minimal column of dots floating along the
//! left edge of the chat viewport, one per user turn (windowed when a chat
//! grows long). The dot for the turn currently in view lights up; hovering the
//! rail opens a floating scrollable outline of all prompts so you can scan and
//! jump to any turn in one click, or click a dot directly.

use std::{cell::Cell, ops::Range, rc::Rc, time::SystemTime};

use dove_agents::Item;
use gpui_kit::component::{
    h_flex,
    scroll::{Scrollbar, ScrollbarMode, ScrollbarThumbStyle},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    chat::{self, Row},
    task_view::TaskView,
};
use crate::{
    kit::Control as _,
    panes::agent::code_context,
    theme::{Tokens, with_alpha},
};

/// Minimum number of turns before the navigator appears.
pub(super) const MIN_TURNS: usize = 2;
/// Minimum chat viewport dimensions (logical px) for the navigator to show.
const MIN_VIEWPORT_WIDTH: f32 = 180.;
const MIN_VIEWPORT_HEIGHT: f32 = 120.;
/// Height of each clickable dot slot (zero gap between slots so there are no
/// dead click zones along the rail).
const DOT_SLOT_HEIGHT_PX: f32 = 11.;
/// Vertical room reserved above and below the rail inside the chat viewport.
const RAIL_MARGIN_Y_PX: f32 = 72.;
const MIN_VISIBLE_DOTS: usize = 5;
const MAX_VISIBLE_DOTS: usize = 24;
/// Fixed row height inside the hover outline popover (px) and vertical gap.
const POPOVER_ROW_HEIGHT_PX: f32 = 26.;
const POPOVER_ROW_GAP_PX: f32 = 1.;
/// Header + card vertical chrome reserved inside the hover popover (px).
const POPOVER_CHROME_Y_PX: f32 = 34.;
/// Focal band from the top of the viewport used to pick the active turn.
const ACTIVE_FOCAL_FRACTION: f32 = 0.25;
const ACTIVE_FOCAL_MAX_PX: f32 = 120.;
/// Maximum characters kept in a single-line prompt preview.
const PREVIEW_CHARS: usize = 72;

/// One navigable turn in the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TurnMarker {
    /// Index in [`TaskView::rows`] to scroll to.
    pub row: usize,
    /// 1-based display number among navigable turns.
    pub number: usize,
    /// Clean single-line preview of the user's message (or attachment summary).
    pub label: SharedString,
    /// Local wall-clock time (`HH:MM`), when known.
    pub time: Option<SharedString>,
    /// Whether this turn is an unsent/failed message.
    pub failed: bool,
}

/// Which slice of turns renders as dots in the vertical rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DotWindow {
    pub range: Range<usize>,
    pub has_more_above: bool,
    pub has_more_below: bool,
}

/// Snapshot of what the turn navigator last rendered, checked after list
/// layout so active-dot and window transitions redraw at most once and cost
/// zero frames at idle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct NavSnapshot {
    pub visible: bool,
    pub active: usize,
    pub window_start: usize,
    pub window_end: usize,
}

/// UI state owned by [`TaskView`] for the turn navigator rail and popover.
pub(super) struct TurnNavState {
    pub open: bool,
    /// Pointer is currently over the dot rail or the hover bridge beside it.
    pub rail_hovered: bool,
    /// Pointer is currently over the floating outline popover card.
    pub popover_hovered: bool,
    pub hovered_dot: Option<usize>,
    /// Dot just clicked; suppresses immediate re-open while the cursor stays
    /// on that exact dot until it moves elsewhere or leaves the rail.
    pub dismissed_dot: Option<usize>,
    /// Turn explicitly jumped to; held until the user scrolls or switches
    /// sessions so clicking a short turn near the bottom stays highlighted.
    pub pinned: Rc<Cell<Option<usize>>>,
    /// Scrollbar pixel offset where the pinned jump settled, so dragging the
    /// scrollbar away clears `pinned` just like wheel scrolling does.
    pub pinned_y: Rc<Cell<Option<Pixels>>>,
    /// Active turn index to scroll into view inside the popover once its list
    /// has laid out for the first time after opening.
    pub pending_scroll: Rc<Cell<Option<usize>>>,
    /// Cached count of navigable turns from the last `rebuild`, used by
    /// `render_row` in O(1) to reserve left gutter space only when shown.
    pub turn_count: usize,
    /// Snapshot from the last render, compared in `TaskView`'s layout watch.
    pub rendered: Rc<Cell<NavSnapshot>>,
    pub scroll: ScrollHandle,
}

impl Default for TurnNavState {
    fn default() -> Self {
        Self {
            open: false,
            rail_hovered: false,
            popover_hovered: false,
            hovered_dot: None,
            dismissed_dot: None,
            pinned: Rc::new(Cell::new(None)),
            pinned_y: Rc::new(Cell::new(None)),
            pending_scroll: Rc::new(Cell::new(None)),
            turn_count: 0,
            rendered: Rc::new(Cell::new(NavSnapshot::default())),
            scroll: ScrollHandle::new(),
        }
    }
}

impl TurnNavState {
    pub fn reset(&mut self) {
        self.open = false;
        self.rail_hovered = false;
        self.popover_hovered = false;
        self.hovered_dot = None;
        self.dismissed_dot = None;
        self.pinned.set(None);
        self.pinned_y.set(None);
        self.pending_scroll.set(None);
        self.rendered.set(NavSnapshot::default());
    }
}

/// Whether `row` marks the start of a navigable turn.
pub(super) fn is_turn_row(row: &Row) -> bool {
    matches!(row, Row::User { .. } | Row::Said(_) | Row::Brief(_))
}

/// Collect navigable turns from the chat's current rows.
pub(super) fn collect_turns(rows: &[Row], items: &[Item], times: &[SystemTime], unsent: Option<usize>) -> Vec<TurnMarker> {
    let mut markers = Vec::new();
    for (row_ix, row) in rows.iter().enumerate() {
        match row {
            Row::User { item, .. } => {
                let number = markers.len() + 1;
                let label = items.get(*item).map_or_else(|| SharedString::from(format!("Prompt {number}")), |it| turn_label(it, number));
                let time = times.get(*item).copied().map(|sent| SharedString::from(chat::local(sent).format("%H:%M").to_string()));
                markers.push(TurnMarker { row: row_ix, number, label, time, failed: unsent == Some(*item) });
            }
            Row::Said(text) => {
                let number = markers.len() + 1;
                let preview = chat::preview(text, PREVIEW_CHARS);
                let label = if preview.is_empty() { SharedString::from(format!("Prompt {number}")) } else { SharedString::from(preview) };
                markers.push(TurnMarker { row: row_ix, number, label, time: None, failed: false });
            }
            Row::Brief(text) => {
                let number = markers.len() + 1;
                let preview = chat::preview(text, PREVIEW_CHARS);
                let label = if preview.is_empty() { SharedString::from("Brief") } else { SharedString::from(preview) };
                markers.push(TurnMarker { row: row_ix, number, label, time: None, failed: false });
            }
            _ => {}
        }
    }
    markers
}

/// Extract a clean one-line prompt label from a user item, stripping reply
/// quotes, code-context wrappers and editor selection markers, and falling
/// back to an attachment summary when the prompt had no text.
pub(super) fn turn_label(item: &Item, number: usize) -> SharedString {
    if let Item::User { text, attachments, .. } = item {
        let (_, said) = chat::split_quote(text);
        let (said, quotes) = code_context::sent(said);
        let said = chat::without_selection(&said);
        let preview = chat::preview(said, PREVIEW_CHARS);
        if !preview.is_empty() {
            return SharedString::from(preview);
        }
        let images = attachments.iter().filter(|attachment| attachment.is_image()).count();
        let files = attachments.len().saturating_sub(images) + quotes.len();
        let mut parts = Vec::new();
        if images > 0 {
            parts.push(if images == 1 { "1 image".to_string() } else { format!("{images} images") });
        }
        if files > 0 {
            parts.push(if files == 1 { "1 file".to_string() } else { format!("{files} files") });
        }
        if !parts.is_empty() {
            return SharedString::from(parts.join(" · "));
        }
    }
    SharedString::from(format!("Prompt {number}"))
}

/// Whether the navigator should appear for `turn_count` turns inside a viewport
/// of `(viewport_width, viewport_height)`. Zero dimensions mean the viewport
/// has not been laid out yet (first frame) and are allowed through.
pub(super) fn should_show(turn_count: usize, viewport_width: f32, viewport_height: f32) -> bool {
    turn_count >= MIN_TURNS
        && (viewport_width <= 0. || viewport_width >= MIN_VIEWPORT_WIDTH)
        && (viewport_height <= 0. || viewport_height >= MIN_VIEWPORT_HEIGHT)
}

/// Safe `(width, max_height)` in logical pixels for the hover outline popover
/// so it never clips horizontally or vertically in narrow or short panes.
pub(super) fn popover_dimensions(viewport_width: f32, viewport_height: f32) -> (f32, f32) {
    let width = if viewport_width > 0. { (viewport_width - 36.).clamp(152., 260.) } else { 228. };
    let max_height = if viewport_height > 0. { (viewport_height - 32.).clamp(108., 320.) } else { 240. };
    (width, max_height)
}

/// Concrete height of the scrollable list viewport inside the hover popover so
/// Taffy/GPUI always clips and scrolls cleanly without overflowing the card.
pub(super) fn popover_list_height(turn_count: usize, popover_max_height: f32) -> f32 {
    let content =
        if turn_count == 0 { 0. } else { turn_count as f32 * POPOVER_ROW_HEIGHT_PX + (turn_count - 1) as f32 * POPOVER_ROW_GAP_PX };
    let available = (popover_max_height - POPOVER_CHROME_Y_PX).max(POPOVER_ROW_HEIGHT_PX * 2.);
    content.min(available)
}

/// Whether a bottom-aligned `ListState` is at its end. When a long chat still
/// has unmeasured rows above the viewport, `ListState::is_scrolled_to_end`
/// returns `None`; in that case `logical_scroll_top().item_ix >= row_count`
/// tells us accurately whether we are anchored at the bottom or scrolled up.
pub(super) fn is_at_end(reported: Option<bool>, scroll_top_item: usize, row_count: usize) -> bool {
    reported.unwrap_or(scroll_top_item >= row_count)
}

/// Which slice of `0..total` turns renders as dots in the rail so the rail
/// never overflows the chat viewport vertically.
pub(super) fn dot_window(total: usize, active: usize, viewport_height: f32) -> DotWindow {
    if total == 0 {
        return DotWindow { range: 0..0, has_more_above: false, has_more_below: false };
    }
    let max_dots = if viewport_height > 0. {
        ((viewport_height - RAIL_MARGIN_Y_PX) / DOT_SLOT_HEIGHT_PX).floor().clamp(MIN_VISIBLE_DOTS as f32, MAX_VISIBLE_DOTS as f32) as usize
    } else {
        MAX_VISIBLE_DOTS
    };
    if total <= max_dots {
        return DotWindow { range: 0..total, has_more_above: false, has_more_below: false };
    }
    let active = active.min(total - 1);
    let half = max_dots / 2;
    let start = active.saturating_sub(half).min(total - max_dots);
    let end = start + max_dots;
    DotWindow { range: start..end, has_more_above: start > 0, has_more_below: end < total }
}

/// Pick the active turn index (`0..markers.len()`) from the list's scroll
/// position and measured item tops.
pub(super) fn active_turn(
    markers: &[TurnMarker],
    scroll_top_item: usize,
    at_end: bool,
    viewport_top: Option<f32>,
    viewport_height: Option<f32>,
    item_top: impl Fn(usize) -> Option<f32>,
) -> usize {
    if markers.is_empty() {
        return 0;
    }
    if at_end {
        return markers.len() - 1;
    }
    let focal_y = match (viewport_top, viewport_height) {
        (Some(top), Some(height)) if height > 0. => Some(top + (height * ACTIVE_FOCAL_FRACTION).min(ACTIVE_FOCAL_MAX_PX)),
        _ => None,
    };
    let mut best = 0;
    for (ix, marker) in markers.iter().enumerate() {
        let reached = match (focal_y, item_top(marker.row)) {
            (Some(focal), Some(top)) => top <= focal,
            _ => marker.row <= scroll_top_item,
        };
        if reached {
            best = ix;
        }
    }
    best
}

/// Compute the current [`NavSnapshot`] directly from `list` and the row
/// indices of the chat's turns. Used both during render and in the post-layout
/// canvas watch.
pub(super) fn compute_snapshot(
    list: &ListState,
    turn_rows: &[usize],
    row_count: usize,
    pinned: Option<usize>,
    suppressed: bool,
) -> NavSnapshot {
    if suppressed {
        return NavSnapshot::default();
    }
    let viewport = list.viewport_bounds();
    let vw = f32::from(viewport.size.width);
    let vh = f32::from(viewport.size.height);
    if !should_show(turn_rows.len(), vw, vh) {
        return NavSnapshot::default();
    }
    let active = match pinned.filter(|ix| *ix < turn_rows.len()) {
        Some(ix) => ix,
        None => {
            let markers: Vec<TurnMarker> = turn_rows
                .iter()
                .enumerate()
                .map(|(ix, &row)| TurnMarker { row, number: ix + 1, label: SharedString::default(), time: None, failed: false })
                .collect();
            let top = list.logical_scroll_top();
            let at_end = is_at_end(list.is_scrolled_to_end(), top.item_ix, row_count);
            let vtop = (vh > 0.).then(|| f32::from(viewport.top()));
            let vheight = (vh > 0.).then_some(vh);
            active_turn(&markers, top.item_ix, at_end, vtop, vheight, |row| list.bounds_for_item(row).map(|bounds| f32::from(bounds.top())))
        }
    };
    let window = dot_window(turn_rows.len(), active, vh);
    NavSnapshot { visible: true, active, window_start: window.range.start, window_end: window.range.end }
}

impl TaskView {
    /// Whether the chat's left-edge turn navigator is active for the current
    /// transcript (used by `render_row` to leave a clean left gutter).
    pub(super) fn has_turn_nav(&self) -> bool {
        self.turn_nav.turn_count >= MIN_TURNS && self.rewind.is_none() && self.editing.is_none()
    }

    /// Row indices of navigable turns in `self.rows`.
    pub(super) fn turn_rows(&self) -> Vec<usize> {
        self.rows.iter().enumerate().filter_map(|(ix, row)| is_turn_row(row).then_some(ix)).collect()
    }

    /// Jump the chat to turn `turn_ix` (at `row`), highlight it, and tuck the
    /// hover popover out of the way so the jumped-to message is unobstructed.
    pub(super) fn jump_to_turn(&mut self, turn_ix: usize, row: usize, cx: &mut Context<Self>) {
        if row >= self.rows.len() {
            return;
        }
        self.list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
        self.turn_nav.pinned.set(Some(turn_ix));
        self.turn_nav.pinned_y.set(None);
        self.turn_nav.open = false;
        self.turn_nav.rail_hovered = false;
        self.turn_nav.popover_hovered = false;
        self.turn_nav.hovered_dot = None;
        self.turn_nav.dismissed_dot = Some(turn_ix);
        self.turn_nav.pending_scroll.set(None);
        cx.notify();
    }

    /// Close the hover outline popover if it is open; returns whether it was
    /// open (used by Esc handling).
    pub(super) fn dismiss_turn_nav(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.turn_nav.open {
            return false;
        }
        self.turn_nav.open = false;
        self.turn_nav.rail_hovered = false;
        self.turn_nav.popover_hovered = false;
        self.turn_nav.hovered_dot = None;
        self.turn_nav.pending_scroll.set(None);
        cx.notify();
        true
    }

    fn open_turn_nav(&mut self, active: usize, cx: &mut Context<Self>) {
        if !self.turn_nav.open {
            self.turn_nav.open = true;
            self.turn_nav.dismissed_dot = None;
            self.turn_nav.pending_scroll.set(Some(active));
            cx.notify();
        }
    }

    /// Close the hover popover once both the rail/bridge and the occluded
    /// popover card report unhovered (deferred one microtask so crossing from
    /// rail/bridge onto the occluded card never flickers closed).
    fn schedule_turn_nav_close(&mut self, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = view.update(cx, |this, cx| {
                if !this.turn_nav.rail_hovered && !this.turn_nav.popover_hovered {
                    let changed = this.turn_nav.open || this.turn_nav.hovered_dot.is_some();
                    this.turn_nav.open = false;
                    this.turn_nav.hovered_dot = None;
                    this.turn_nav.dismissed_dot = None;
                    this.turn_nav.pending_scroll.set(None);
                    if changed {
                        cx.notify();
                    }
                }
            });
        });
    }

    fn on_rail_hover(&mut self, hovered: bool, active: usize, cx: &mut Context<Self>) {
        self.turn_nav.rail_hovered = hovered;
        if hovered {
            if self.turn_nav.dismissed_dot.is_none() {
                self.open_turn_nav(active, cx);
            }
        } else {
            self.schedule_turn_nav_close(cx);
        }
    }

    fn on_popover_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.turn_nav.popover_hovered = hovered;
        if !hovered {
            self.schedule_turn_nav_close(cx);
        }
    }

    fn hover_turn_dot(&mut self, turn_ix: usize, hovered: bool, active: usize, cx: &mut Context<Self>) {
        let mut changed = false;
        if hovered {
            if self.turn_nav.hovered_dot != Some(turn_ix) {
                self.turn_nav.hovered_dot = Some(turn_ix);
                changed = true;
            }
            if !self.turn_nav.open && self.turn_nav.dismissed_dot != Some(turn_ix) {
                self.turn_nav.open = true;
                self.turn_nav.dismissed_dot = None;
                self.turn_nav.pending_scroll.set(Some(active));
                changed = true;
            }
        } else {
            if self.turn_nav.hovered_dot == Some(turn_ix) {
                self.turn_nav.hovered_dot = None;
                changed = true;
            }
            if self.turn_nav.dismissed_dot == Some(turn_ix) {
                self.turn_nav.dismissed_dot = None;
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Render the floating left-edge dot rail and (on hover) its turn outline
    /// popover.
    pub(super) fn render_turn_nav(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let suppressed = self.rewind.is_some() || self.editing.is_some();
        if suppressed {
            self.turn_nav.rendered.set(NavSnapshot::default());
            return None;
        }
        let shown = self.shown().read(cx);
        let markers = collect_turns(&self.rows, shown.items(), shown.times(), self.unsent);
        let viewport = self.list.viewport_bounds();
        let vw = f32::from(viewport.size.width);
        let vh = f32::from(viewport.size.height);
        if !should_show(markers.len(), vw, vh) {
            self.turn_nav.rendered.set(NavSnapshot::default());
            return None;
        }
        let active = match self.turn_nav.pinned.get().filter(|ix| *ix < markers.len()) {
            Some(ix) => ix,
            None => {
                let top = self.list.logical_scroll_top();
                let at_end = is_at_end(self.list.is_scrolled_to_end(), top.item_ix, self.rows.len());
                let vtop = (vh > 0.).then(|| f32::from(viewport.top()));
                let vheight = (vh > 0.).then_some(vh);
                active_turn(&markers, top.item_ix, at_end, vtop, vheight, |row| {
                    self.list.bounds_for_item(row).map(|bounds| f32::from(bounds.top()))
                })
            }
        };
        let window = dot_window(markers.len(), active, vh);
        self.turn_nav.rendered.set(NavSnapshot { visible: true, active, window_start: window.range.start, window_end: window.range.end });

        let open = self.turn_nav.open;
        let hovered_dot = self.turn_nav.hovered_dot;
        let rail_dots = window.range.clone().map(|turn_ix| {
            let marker = &markers[turn_ix];
            let is_active = turn_ix == active;
            let is_hovered = hovered_dot == Some(turn_ix);
            let is_edge_fade = !is_active
                && !is_hovered
                && ((window.has_more_above && turn_ix == window.range.start) || (window.has_more_below && turn_ix + 1 == window.range.end));
            let dot_size = if is_active {
                px(5.)
            } else if is_hovered {
                px(4.5)
            } else if is_edge_fade {
                px(2.5)
            } else {
                px(3.5)
            };
            let dot_color = if is_hovered {
                t.blue
            } else if is_active {
                if marker.failed { t.red } else { t.text }
            } else if marker.failed {
                with_alpha(t.red, 0x99)
            } else if is_edge_fade {
                with_alpha(t.text_muted, 0x45)
            } else {
                with_alpha(t.text_muted, 0x70)
            };
            let row = marker.row;
            div()
                .id(("chat-turn-dot", turn_ix))
                .control(accesskit::Role::Button, SharedString::from(format!("Jump to turn {}: {}", marker.number, marker.label)), t)
                .w(px(14.))
                .h(px(DOT_SLOT_HEIGHT_PX))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    this.hover_turn_dot(turn_ix, *hovered, active, cx);
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.jump_to_turn(turn_ix, row, cx);
                }))
                .child(div().size(dot_size).rounded_full().bg(dot_color))
        });

        let rail = v_flex()
            .id("chat-turn-nav-rail")
            .w(px(14.))
            .py(px(5.))
            .items_center()
            .rounded(px(6.))
            .when(open, |this| this.bg(t.veil(0x0c)))
            .children(rail_dots);

        let (pop_w, pop_h) = popover_dimensions(vw, vh);
        let list_h = popover_list_height(markers.len(), pop_h);
        let card_h = list_h + POPOVER_CHROME_Y_PX;

        let trigger = h_flex()
            .id("chat-turn-nav-trigger")
            .items_center()
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.on_rail_hover(*hovered, active, cx);
            }))
            .child(rail)
            // Full-card-height transparent bridge while open so sliding the
            // pointer diagonally from any dot onto the popover never closes it.
            .when(open, |this| this.child(div().w(px(6.)).h(px(card_h))));

        let popover = open.then(|| {
            let total = markers.len();
            let scrollable = total as f32 * POPOVER_ROW_HEIGHT_PX > list_h + 1.;
            let list_rows = markers.iter().enumerate().map(|(turn_ix, marker)| {
                let is_active = turn_ix == active;
                let row = marker.row;
                let dot_color = if marker.failed {
                    t.red
                } else if is_active {
                    t.blue
                } else {
                    with_alpha(t.text_muted, 0x60)
                };
                h_flex()
                    .id(("chat-turn-row", turn_ix))
                    .control(accesskit::Role::Button, SharedString::from(format!("Turn {}: {}", marker.number, marker.label)), t)
                    .w_full()
                    .h(px(POPOVER_ROW_HEIGHT_PX))
                    .flex_none()
                    .gap(px(7.))
                    .px(px(8.))
                    .when(scrollable, |this| this.pr(px(12.)))
                    .rounded(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .when(is_active, |this| this.bg(t.veil(0x12)))
                    .hover(|this| this.bg(t.veil(0x0e)))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        let next = if *hovered {
                            Some(turn_ix)
                        } else if this.turn_nav.hovered_dot == Some(turn_ix) {
                            None
                        } else {
                            this.turn_nav.hovered_dot
                        };
                        if next != this.turn_nav.hovered_dot {
                            this.turn_nav.hovered_dot = next;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.jump_to_turn(turn_ix, row, cx);
                    }))
                    .child(div().flex_none().size(px(5.)).rounded_full().bg(dot_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .when(is_active, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                            .when(!is_active, |this| this.text_color(t.text_secondary))
                            .child(marker.label.clone()),
                    )
                    .when_some(marker.time.clone(), |this, time| {
                        this.child(div().flex_none().text_size(px(10.5)).text_color(t.text_faint).child(time))
                    })
            });

            // Once the list has laid out its rows on the first frame after
            // opening, scroll the active turn into view inside the popover.
            let scroll_sync = {
                let pending = self.turn_nav.pending_scroll.clone();
                let scroll = self.turn_nav.scroll.clone();
                let view = cx.weak_entity();
                canvas(
                    move |_, window, _| {
                        if let Some(ix) = pending.take() {
                            scroll.scroll_to_item(ix);
                            window.on_next_frame(move |_, cx| {
                                view.update(cx, |_, cx| cx.notify()).ok();
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            };

            let list_body = div()
                .relative()
                .w_full()
                .h(px(list_h))
                .overflow_hidden()
                .child(
                    v_flex()
                        .id("chat-turn-nav-list")
                        .size_full()
                        .gap(px(POPOVER_ROW_GAP_PX))
                        .overflow_y_scroll()
                        .track_scroll(&self.turn_nav.scroll)
                        .children(list_rows),
                )
                .child(scroll_sync)
                .when(scrollable, |this| this.child(popover_scrollbar(&self.turn_nav.scroll, t)));

            let card = v_flex()
                .id("chat-turn-nav-popover")
                .w(px(pop_w))
                .overflow_hidden()
                .p(px(5.))
                .gap(px(4.))
                .rounded(px(9.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.veil(0x1f))
                .shadow(vec![t.drop_shadow(8., 24., 0x80)])
                .occlude()
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.on_popover_hover(*hovered, cx);
                }))
                .child(
                    h_flex()
                        .flex_none()
                        .w_full()
                        .h(px(20.))
                        .px(px(6.))
                        .items_center()
                        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child("Turns"))
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(t.text_faint)
                                .child(SharedString::from(format!("{} / {total}", active + 1))),
                        ),
                )
                .child(list_body);

            crate::motion::pop_in("chat-turn-nav-pop", card, 4., cx)
        });

        let nav = h_flex().id("chat-turn-nav").items_center().child(trigger).children(popover);

        Some(div().absolute().left(px(2.)).top_0().bottom_0().flex().items_center().child(nav).into_any_element())
    }
}

/// Thin vertical scrollbar for the turn-outline popover when a chat has many
/// prompts.
fn popover_scrollbar(scroll: &ScrollHandle, t: &Tokens) -> impl IntoElement {
    let (thumb, hover, active) = (t.veil(0x1a), t.veil(0x2e), t.veil(0x40));
    let thumb_style = |bg: Hsla| move |style: ScrollbarThumbStyle| style.bg(bg).width(px(4.)).inset(px(0.)).radius(px(2.));
    div().absolute().top_0().left_0().size_full().child(Scrollbar::vertical(scroll).mode(ScrollbarMode::Always).styles(|styles| {
        styles
            .track(|style| style.width(px(6.)))
            .track_hover(|style| style.width(px(6.)))
            .track_active(|style| style.width(px(6.)))
            .thumb(thumb_style(thumb))
            .thumb_hover(thumb_style(hover))
            .thumb_active(thumb_style(active))
    }))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use dove_agents::{Attachment, Item};

    use super::*;

    fn user_item(id: &str, text: &str, attachments: Vec<Attachment>) -> Item {
        Item::User { id: id.into(), text: text.into(), attachments }
    }

    fn marker(row: usize, number: usize) -> TurnMarker {
        TurnMarker { row, number, label: format!("Turn {number}").into(), time: None, failed: false }
    }

    #[test]
    fn hides_for_fewer_than_two_turns_or_cramped_viewports() {
        assert!(!should_show(0, 400., 600.));
        assert!(!should_show(1, 400., 600.));
        assert!(should_show(2, 400., 600.));
        assert!(should_show(3, 0., 0.), "unmeasured first frame should be allowed");
        assert!(!should_show(5, 160., 600.), "too narrow");
        assert!(!should_show(5, 400., 100.), "too short");
        assert!(should_show(5, 344., 420.), "narrow laptop sliding agents panel fits");
    }

    #[test]
    fn popover_dimensions_and_list_height_clamp_without_overflow() {
        let (w_narrow, h_narrow) = popover_dimensions(200., 160.);
        assert!((152. ..=164.).contains(&w_narrow));
        assert!((108. ..=128.).contains(&h_narrow));

        let (w_code, h_code) = popover_dimensions(344., 520.);
        assert_eq!(w_code, 260.);
        assert_eq!(h_code, 320.);

        let (w_wide, h_wide) = popover_dimensions(960., 800.);
        assert_eq!(w_wide, 260.);
        assert_eq!(h_wide, 320.);

        // 3 turns size snugly to content; 35 turns clamp cleanly inside card max height.
        let h_3 = popover_list_height(3, 320.);
        assert_eq!(h_3, 3. * POPOVER_ROW_HEIGHT_PX + 2. * POPOVER_ROW_GAP_PX);
        let h_35 = popover_list_height(35, 320.);
        assert_eq!(h_35, 320. - POPOVER_CHROME_Y_PX);
        assert!(h_35 + POPOVER_CHROME_Y_PX <= 320.01);
    }

    #[test]
    fn is_at_end_handles_unmeasured_long_lists() {
        assert!(is_at_end(Some(true), 10, 70));
        assert!(!is_at_end(Some(false), 68, 70));
        // Long chat with unmeasured items above viewport (`None`):
        // anchored at bottom (item_ix == row_count) -> true;
        // scrolled up to row 62 -> false.
        assert!(is_at_end(None, 70, 70));
        assert!(!is_at_end(None, 62, 70));
        assert!(!is_at_end(None, 0, 70));
    }

    #[test]
    fn dot_window_shows_all_dots_when_they_fit_and_slides_for_long_chats() {
        let small = dot_window(3, 2, 500.);
        assert_eq!(small.range, 0..3);
        assert!(!small.has_more_above);
        assert!(!small.has_more_below);

        let start = dot_window(80, 0, 300.);
        assert_eq!(start.range.start, 0);
        assert!(!start.has_more_above);
        assert!(start.has_more_below);
        assert!(start.range.len() <= MAX_VISIBLE_DOTS && start.range.len() >= MIN_VISIBLE_DOTS);

        let mid = dot_window(80, 40, 300.);
        assert!(mid.range.contains(&40));
        assert!(mid.has_more_above);
        assert!(mid.has_more_below);

        let end = dot_window(80, 79, 300.);
        assert_eq!(end.range.end, 80);
        assert!(end.has_more_above);
        assert!(!end.has_more_below);
        assert!(end.range.contains(&79));

        let short = dot_window(50, 25, 130.);
        assert_eq!(short.range.len(), MIN_VISIBLE_DOTS);
        assert!(short.range.contains(&25));
    }

    #[test]
    fn active_turn_tracks_bottom_scroll_top_and_focal_band() {
        let markers = vec![marker(1, 1), marker(4, 2), marker(8, 3), marker(12, 4)];

        assert_eq!(active_turn(&markers, 12, true, Some(0.), Some(500.), |_| None), 3);
        assert_eq!(active_turn(&markers, 0, false, Some(0.), Some(500.), |_| None), 0);
        assert_eq!(active_turn(&markers, 6, false, Some(0.), Some(500.), |_| None), 1);

        let active = active_turn(&markers, 6, false, Some(0.), Some(500.), |row| match row {
            8 => Some(95.),
            12 => Some(410.),
            _ => None,
        });
        assert_eq!(active, 2);

        let still_prev = active_turn(&markers, 6, false, Some(0.), Some(500.), |row| match row {
            8 => Some(180.),
            _ => None,
        });
        assert_eq!(still_prev, 1);

        assert_eq!(active_turn(&[], 0, true, None, None, |_| None), 0);
    }

    #[test]
    fn collect_turns_extracts_clean_labels_and_fallbacks() {
        let items = vec![
            user_item("u0", "> quoted earlier reply\n\nFix the sidebar width on narrow screens", Vec::new()),
            Item::Assistant { id: "a0".into(), text: "Done".into() },
            user_item("u1", "", vec![Attachment::from_path(Path::new("/tmp/mock.png"))]),
            user_item("u2", "   \n", vec![Attachment::from_path(Path::new("/tmp/a.rs")), Attachment::from_path(Path::new("/tmp/b.rs"))]),
            user_item("u3", "", Vec::new()),
        ];
        let times = vec![
            UNIX_EPOCH + Duration::from_secs(3600),
            UNIX_EPOCH + Duration::from_secs(3660),
            UNIX_EPOCH + Duration::from_secs(3720),
            UNIX_EPOCH + Duration::from_secs(3780),
            UNIX_EPOCH + Duration::from_secs(3840),
        ];
        let rows = vec![
            Row::Day("Today 01:00".into()),
            Row::User { item: 0, user: 0 },
            Row::Reply { item: 1 },
            Row::User { item: 2, user: 1 },
            Row::User { item: 3, user: 2 },
            Row::User { item: 4, user: 3 },
        ];
        let markers = collect_turns(&rows, &items, &times, Some(4));
        assert_eq!(markers.len(), 4);
        assert_eq!(markers[0].row, 1);
        assert_eq!(markers[0].number, 1);
        assert_eq!(markers[0].label.as_ref(), "Fix the sidebar width on narrow screens");
        assert!(markers[0].time.is_some());
        assert!(!markers[0].failed);

        assert_eq!(markers[1].row, 3);
        assert_eq!(markers[1].label.as_ref(), "1 image");

        assert_eq!(markers[2].row, 4);
        assert_eq!(markers[2].label.as_ref(), "2 files");

        assert_eq!(markers[3].row, 5);
        assert_eq!(markers[3].label.as_ref(), "Prompt 4");
        assert!(markers[3].failed);
    }

    #[test]
    fn collect_turns_supports_worker_brief_and_said_rows() {
        let rows = vec![
            Row::Brief("From the plan: audit the parser".into()),
            Row::Said("Also check UTF-8 boundaries".into()),
            Row::Said("Add a regression test".into()),
        ];
        let markers = collect_turns(&rows, &[], &[], None);
        assert_eq!(markers.len(), 3);
        assert_eq!(markers[0].row, 0);
        assert_eq!(markers[0].label.as_ref(), "From the plan: audit the parser");
        assert_eq!(markers[1].row, 1);
        assert_eq!(markers[1].label.as_ref(), "Also check UTF-8 boundaries");
        assert_eq!(markers[2].row, 2);
        assert_eq!(markers[2].label.as_ref(), "Add a regression test");
    }

    #[test]
    fn stress_collect_and_window_hundreds_of_turns() {
        let count = 250;
        let items: Vec<Item> =
            (0..count).map(|i| user_item(&format!("u{i}"), &format!("Prompt number {i} with details"), vec![])).collect();
        let rows: Vec<Row> = (0..count).map(|i| Row::User { item: i, user: i }).collect();
        let markers = collect_turns(&rows, &items, &[], None);
        assert_eq!(markers.len(), count);
        for active in [0, 1, 12, 125, 248, 249] {
            let win = dot_window(markers.len(), active, 640.);
            assert!(win.range.contains(&active), "window {:?} must include active {active}", win.range);
            assert!(win.range.len() <= MAX_VISIBLE_DOTS);
            assert_eq!(win.has_more_above, win.range.start > 0);
            assert_eq!(win.has_more_below, win.range.end < markers.len());
        }
    }
}
