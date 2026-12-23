# Vendored crates

## gpui-pre, gpui-pre-windows: drop shadows outside their element

`gpui-pre/` and `gpui-pre-windows/` are `gpui-pre` and `gpui-pre-windows`
0.3.12 from crates.io (snapshots of zed@d2a4fb6; Apache-2.0, see each crate's
`LICENSE-APACHE`), patched with the changes this file describes. The
workspace `Cargo.toml` points `[patch.crates-io]` at these copies, so
everything that depends on `gpui-pre` (dove, gpui-kit, gpui-component) builds
against them. `vendor/` is excluded from the workspace, so they are not
members.

Every change is marked with a `dove patch` comment (`grep -rn "dove patch"`).

Drop shadows (`box_shadow` without `inset`) are clipped to outside their
element, as in CSS, so a glow or focus ring around a translucent element does
not show through its fill: `shadow_fragment` in
`gpui-pre-windows/src/shaders.hlsl` fades a drop shadow out inside the
element's rounded rect. DirectX only; Metal and wgpu still draw the shadow
under the element, so a ring is drawn there another way ("rings without the
shadow clip" below).
`shadow-clip.patch` is this change as a diff against the crates.io sources.

### Attribution

The shadow clip is taken from **sonorahq/gpui**
(https://github.com/sonorahq/gpui, commit 6f271bf, `shadow_fragment` in
`crates/gpui_windows/src/shaders.hlsl`), Sonora's fork of GPUI, licensed
Apache-2.0. Its NOTICE:

> Copyright 2022 - 2025 Zed Industries, Inc.
>
> Licensed under the Apache License, Version 2.0 (the "License"); you may not
> use this file except in compliance with the License. You may obtain a copy
> of the License at http://www.apache.org/licenses/LICENSE-2.0
>
> Unless required by applicable law or agreed to in writing, software
> distributed under the License is distributed on an "AS IS" BASIS, WITHOUT
> WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied. See the
> License for the specific language governing permissions and limitations
> under the License.
>
> This repository is a fork of GPUI from the Zed repository
> (https://github.com/zed-industries/zed). Sonora contributors have modified
> the files since the fork.

### Updating GPUI

1. Copy the new `gpui-pre-X` and `gpui-pre-windows-X` from
   `~/.cargo/registry/src/index.crates.io-*/` over `gpui-pre/` and
   `gpui-pre-windows/` (delete `.cargo-ok`), and bump the versions in the
   workspace `Cargo.toml` together with gpui-kit.
2. From the repository root: `git apply --directory=vendor
   vendor/shadow-clip.patch`, or by hand where it no longer applies (one
   small, commented hunk).
3. Put back every other `dove patch` change: `git diff -- vendor/gpui-pre
   vendor/gpui-pre-windows` shows what the copy dropped, and the sections
   below describe each change. Files dove added (`damage.rs`,
   `scroll_motion.rs`, ...) are not in the crates and stay as they are.
4. Regenerate `shadow-clip.patch` (instructions at its top) and build dove.

## gpui-pre: rings without the shadow clip

- `gpui-pre/src/window.rs` (`paint_drop_shadows`): off Windows, a drop shadow
  with no blur and no offset (a focus ring, the selected row's ring in Files)
  is painted as a border quad, the element grown by the spread with that
  width, instead of a shadow. Metal and wgpu paint a shadow under the whole
  element, so a translucent control looked filled with the ring's colour
  instead of ringed. Windows keeps the clipped shadow. Marked `// dove patch`.

## gpui-pre: eased mouse-wheel scrolling

- `gpui-pre/src/scroll_motion.rs` (new): `ScrollMotion { smooth }` global (re-exported as `gpui::ScrollMotion`, smooth when unset) and the `WheelScroll` 120ms cubic ease-out toward an accumulating wheel target, timed by the executor clock; `elements/div.rs` (`paint_scroll_listener`, `clamp_scroll_position`, `Interactivity::last_scroll_max`, new `ScrollHandle::scroll_by_wheel`), `gestures.rs` (`OngoingScroll::wheel`/`wheel_from`/`wheel_at`) and `elements/list.rs` (new `ListState::scroll_by_wheel`, `push_wheel`, `run_wheel_frame`, `StateInner::push_wheel`/`step_wheel`/`shown_scroll_top`) ease `ScrollDelta::Lines` on overflow-scroll divs, `uniform_list` and `list`; pixel deltas stay direct. A list's eased step moves from the top its view shows (`shown_scroll_top`), not from a bottom-aligned list's logical top, which at its end lies past the last item and clamped every step back to the end. Marked `// dove patch`.
- `gpui-component/gpui-base/src/scrollbar.rs`: `ScrollbarHandle::scroll_by_wheel` (default jumps; `ScrollHandle`, `UniformListScrollHandle` and `ListState` ease). `scrollable_mask.rs` and `scroll_bounce.rs` route wheel lines through it instead of `set_offset`; two `scroll_bounce` tests advance the clock past the ease. Marked `// dove patch`.

## gpui-base: input motion

- `gpui-component/gpui-base/src/input/base/motion.rs` (new, module `input::input_motion`): `InputMotion { smooth_caret, smooth_scroll, typing_animation }` global (re-exported as `gpui_base::input::InputMotion` and `gpui_component::input::InputMotion`; all on when unset, all off when unset under GPUI's test scheduler), `CaretMotion` (critically damped caret spring; keys, typing and clicks glide over 70 ms + 12 ms per row, capped at 160 ms, stiffened to land within 0.25 px; jumps past 40 rows, when its old place is outside the view the scroll lands on, while a drag selection follows the pointer, and on focus), `ScrollTween` (120 ms cubic ease-out, retargetable, ends when something else moves the scroll), `TypedGlyphs` (90 ms fade and 2 px rise of keystroke text). Wired through `base/state.rs` (`on_scroll_wheel`, `clamp_scroll_offset`, `scroll_to_with_padding`, `caret_opacity` replacing `show_cursor`, `note_typed`, drag hints in `on_drag_move` and its auto-scroll), `base/touch.rs` (drag hint in `extend_edge_drag_to`), `base/element.rs` (`layout_cursors` returns a `ScrollFollow`, `prepaint` steps the scroll and caret, `fade_typed_runs`, `paint`), `base/blink_cursor.rs` (`BlinkCursor::opacity`, blink and focus fades), `editor/display_map/text_wrapper.rs` (`LineLayout::paint_glyphs`) and `inline_line.rs` (`InputLine::shaped`). Marked `// dove patch`.

## gpui-base: a caret blinks only where it is seen

- `gpui-component/gpui-base/src/input/base/state.rs`: the blink cursor's observer stops the blink instead of redrawing when the caret isn't shown (`InputBaseState::caret_shown`: focused or its context menu open, enabled, in the active window); the window going inactive stops it; `InputBaseState::focus` starts it only in the active window. GPUI sends no focus or blur events in an inactive window, so a caret started there (a click, a programmatic `focus`) never got its blur and blinked, redrawing the window twice a second, for good, also after focus moved on.
- `gpui-component/gpui-base/src/input/base/blink_cursor.rs`: with `App::reduce_motion` the caret stays on and no timer runs.

Marked `// dove patch (idle frames)`.

## gpui-component: a spinner turns in steps

- `gpui-component/src/spinner.rs`: a spinning `Spinner` turns in steps 100 ms apart (`TICK`), 24 to a turn (15°, a third of the 8-spoke loader's symmetry) at the default speed, linear. It no longer animates with `with_animation`, which asked for every frame. The angle comes from one clock shared by every spinner (`epoch`), rounded down to the step. New `spinner::step_time(window, cx)` returns that step's time and schedules one timer for the view being drawn (`Window::current_view`), at most one per view (`PENDING`); the timer notifies the view at the next step. The spinner calls it, and so do dove's progress rings, so their redraws land in the same frames. With `App::reduce_motion` the spinner is still and runs no timer.
- Test: `spinning_redraws_its_view_once_a_step` (three draws in one step give one redraw, then one redraw per step). The crate's tests don't build from the root (see the debug gutter's note for gpui-base); the same test ran from dove's tests against the vendored crate.

A redraw marks every view up to the window's root dirty. A tool card's 12px spinner therefore redrew the whole window about 30 times a second for as long as an agent ran a tool: 327 of 372 frames in 15 s of a running `bash` came from the spinner's animation frame, at 4–6 ms each. Marked `// dove patch (spinner frames)`.

## gpui-component: popup style (menus and tooltips)

- `gpui-component/src/popup_style.rs` (new, `gpui_component::popup_style::PopupStyle`): a global the host installs (`PopupStyle::install`, dove does it in `theme::apply`) with the look of drawn popup menus and tooltips: fill, hairline, shadows, row geometry, colours, the mono shortcut label, the entrance and highlight springs, and `draw_native_menus`. Unset, everything below keeps the stock look.
- `menu/popup_menu.rs`: with a style, `PopupMenu` renders through `render_styled`/`render_styled_item` (so dropdown, tab and context menus all do): a card (radius, padding), 30px rows at radius 8 with a 15px icon slot, nowrap labels (ending in "…" when wider than the menu's widest), the shortcut as one mono label (its parts resolved once per item into `key_chips`, joined with spaces), section labels, inset hairline separators, a spring-eased highlight for the hovered or selected row, disabled rows at reduced opacity, and a spring entrance (fade, 6px drop, widening from 94% of the width it measured on its first frame, `natural_width`). `rebuild` resets that state. The hover handler and the submenu layer are factored out (`hover_listener`, `render_submenu_layer`) and shared with the stock path; `render_key_binding` looks bindings up through `find_key_binding`.
- `menu/menu_item.rs`: `MenuItemElement::bare()` skips its own hover, selected and disabled colours.
- `kbd.rs`: `Kbd::parts` returns a keystroke's modifiers and key one per entry; `Kbd::format` joins them (same output as before).
- `native_menu/mod.rs`, `native_menu/fallback.rs`: with `draw_native_menus`, `NativeMenu::show` draws the menu with the fallback `PopupMenu` overlay on every platform instead of the OS menu, and the focused input keeps its selection drawn while the menu has focus (`set_selection_focus`). The fallback's `dead_code` allowances are gone (it is reachable everywhere now).
- `input/input.rs`: the default input context menu lists Go to Definition and Show Code Actions only when a language server provides them, and gives every item a Lucide icon (`gpui_kit_assets::IconName`).
- `tooltip.rs`: with a style, `Tooltip` is a small card (radius, 5×9 padding, 12px text, hairline, shadow, its keys as one mono label, a margin that is the gap to its anchor) and `render_tooltip` uses its fade-and-rise duration and distance. `ManagedTooltipExt` is public, so the host can give any stateful element the trigger-anchored tooltip with `TooltipDefaults`' delay and grace-period switching (`.managed_tooltip(...)`).
- `gpui-base/src/tooltip.rs`: `TooltipOverlay` keeps the view it built for the shown request (`view`) instead of building a new one on every frame of the enter animation.

All marked `// dove patch (popup style)` (or `// dove patch` in `gpui-base/src/tooltip.rs`).

## gpui-component: toast alignment

- `gpui-component/src/notification.rs`, `Notification::render`: the icon and the close button sit in the toast's row, each in a box one text line (20px) tall, and the title and message use a 20px line, so both centre on the first line of the message. They were absolutely placed: the icon 2px below the text's centre and the close button in the top-right corner. The close button keeps its space while hidden, so a long message never runs under it. The right padding (`pr_2p5`, against `pl_4` on the left) puts the ✕'s ink as far from the right edge as the icon's is from the left (14px at dove's 13px rem).
- The side controls align to the first line's visible capital-height centre using the theme font's ascent, descent magnitude and cap height, rather than the geometric line-box centre. This keeps the success check and hover close icon level with both single-line and wrapped messages; Windows font metrics expose descent as a negative value.

Marked `// dove patch (toast-alignment)`.

## gpui-base: a textarea that submits on Enter takes the key

- `gpui-component/gpui-base/src/input/base/state.rs`, `InputBaseState::enter`: in a multi-line input with `submit_on_enter`, a plain Enter (or Ctrl+Enter) emits `PressEnter` and no longer calls `cx.propagate()`; a single-line input still propagates it (a dialog confirms on it). Propagating left the keystroke unhandled, so `Window::dispatch_keystroke` (the automation's and the tests' path) then typed Enter's `"\n"` at the caret before the subscriber read the value: with the caret in "line fo|ur", Enter sent "line fou" and "r" on two lines. While an IME composes (a marked range), a submitting Enter does nothing, so it never sends a half-composed word. Shift+Enter still breaks the line at the caret.
- Tests: `test_submit_on_enter_*` (mid-text Enter submits the text unchanged, Shift+Enter breaks the line at the caret, Ctrl+Enter, an empty field, composing).

dove's composer (the chat, the watch view, the desktop dock, the orchestration view, review replies) and the review comment field use it. Marked `// dove patch (submit on enter)`.

## gpui-base: diff line numbers

- `gpui-component/gpui-base/src/input/base/state.rs`: `InputBaseState::line_number_labels` and `EditorState::set_line_number_labels(Option<Rc<[u32]>>)`, the number drawn for each buffer line (0 draws none). The agent watch view shows a diff as editor text and numbers each line with its old or new file line.
- `input/base/element.rs`: `layout_line_numbers` sizes the column for the largest label, and the line-number shaping draws the label (blank for 0) instead of `line + 1`.

Marked `// dove patch (diff line numbers)`.

## gpui-base: line annotations

- `gpui-component/gpui-base/src/input/editor/decorations.rs`: `LineAnnotation { range, severity, message }` (first line of the message only) and `LineAnnotationCollection` (`set`, `clear`, `dispose`, `get_ranges`), made with `EditorState::create_line_annotations_collection`. Ranges track edits as gutter decorations do (empty ranges kept).
- `input/base/kind.rs`, `input/editor/mod.rs`: `EditorExtras::line_annotations` and `line_annotation_click`, `InputExtras::line_annotations` (visible spans) and `line_annotation_click`, cleared and edit-adjusted with the other decorations; `input/mod.rs` exports the types.
- `EditorState::set_line_annotation_click(Option<LineAnnotationClickHandler>)` (`Rc<dyn Fn(usize, &mut Window, &mut App)>`): with a handler, each pill gets a `BlockMouseExceptScroll` hitbox (its part right of the gutter), a pointing hand, and a capture-phase left press that focuses the editor, moves the cursor to the annotation's start and calls the handler with that offset.
- `input/base/element.rs`: `layout_line_annotations` lays out, for each visible line, its most severe annotation as a pill 18px after the line's last glyph (on its last wrapped row): an 11% tint of the severity's `DiagnosticColors` colour, radius 6, padding 1×8, a 12px Lucide icon (circle-x, triangle-alert, info, lightbulb), a 6px gap and the message in the theme's sans font at 12px. Painted after the text and before the gutter, clipped to the input's bounds. `visible_buffer_spans` is factored out of `layout_range_decorations` and shared.

dove's file panes feed it the build's problems (`panes/problems.rs`, `EditorProblems`). Marked `// dove patch (line annotations)`.

## gpui-base, gpui-component: breadcrumb symbols

- `gpui-component/gpui-base/src/input/editor/highlighting.rs`: `InputHighlighter::symbol_at(text, offset)` (default `None`); `input/editor/mod.rs`: `EditorState::symbol_at(offset)`.
- `gpui-component/src/highlighter/input_adapter.rs`: the tree-sitter highlighter answers it from its tree: the innermost function, method or type definition around the offset (C, C++, Rust, Go, TypeScript/JavaScript, Python node kinds), qualified by the enclosing types (`Queue::submit`; `.` outside C, C++ and Rust), or the enclosing namespaces/modules when there is neither. The last answer is cached by offset, tree root and text length.

dove's file pane breadcrumb shows it as `{} Name`. Marked `// dove patch (breadcrumb symbols)`.

## gpui-base, gpui-component: minimap

- `gpui-component/gpui-base/src/input/editor/highlighting.rs`: `InputHighlighter::revision()` (default `None`); `input/editor/mod.rs`: `EditorState::syntax_revision()` and `EditorState::syntax_styles(range)` (the highlighter's styles through the editor's own style resolver, as the editor paints them before semantic tokens, diagnostics and decorations).
- `gpui-component/src/highlighter/highlighter.rs`: `SyntaxHighlighter::revision()`, a number taken from one global counter whenever the text, the tree or the injection layers change (`edit_tree`, `update_edits`, `apply_background_tree`) and when the highlighter is built, so no two highlighters share one; `input_adapter.rs` answers `InputHighlighter::revision` with it.

dove's minimap colours its code with these styles and keeps them per line until the revision changes. Marked `// dove patch (minimap)`.

## gpui-base, gpui-component: debug gutter

- `gpui-component/gpui-base/src/input/editor/decorations.rs`: `DebugMarkKind` (`Breakpoint`, `ConditionalBreakpoint`, `Logpoint`, `DisabledBreakpoint`, `UnverifiedBreakpoint`, `ExecutionPointer`, `FramePointer`), `DebugMark { range, kind, color }` and `DebugMarkCollection` (`set`, `clear`, `dispose`, `get`, the marks with their tracked ranges), `InlineValue { range, text, color }` (line breaks become spaces; `with_color`) and `InlineValueCollection` (`set`, `clear`, `dispose`), `DebugLaneClick { line, button, position, modifiers, row }` (`row`: the pressed row's piece of the lane in window coordinates, to place a menu or card by the line) and `DebugLaneClickHandler` (`Rc<dyn Fn(&DebugLaneClick, &mut Window, &mut App)>`). `EditorState::create_debug_marks_collection`, `create_inline_values_collection`, `set_debug_lane_click(Option<DebugLaneClickHandler>)` and `set_debug_lane_hover_color(Option<Hsla>)`. Both kinds implement `TrackedDecoration` (empty ranges kept) and are normalized like the other decorations.
- `input/base/kind.rs`, `input/editor/mod.rs`: `EditorExtras::debug_marks`, `inline_values`, `debug_lane_click`, `debug_lane_hover`; `InputExtras::has_debug_lane` (any debug mark collection, even empty), `debug_marks` and `inline_values` (visible spans), `debug_lane_click`, `debug_lane_hover_color`; cleared and edit-adjusted with the other decorations. `input/mod.rs` exports the types, and `gpui-component/src/input/mod.rs` re-exports them (`gpui_component::input`, `gpui_kit::component::input`).
- `input/base/element.rs`:
  - `layout_line_numbers` reserves a 14px debug lane right of the numbers and fold icons, left of the decoration strip (or the line number margin), while a debug mark collection exists, and keeps it off the numbers with the line number margin when there are no fold icons; `layout_fold_icons` moves the icons left of it; `debug_lane_offset` places it.
  - `layout_debug_lane` (prepaint, after the input's hitbox): each visible line's rows (folded and wrapped rows map to their buffer line) and an 11px box per mark on its line's first row, vertically centred (x+3; pointers 7×11 at x+5), breakpoints before pointers, culled to the viewport; with a click handler or hover colour, a `Normal` hitbox over the lane.
  - `paint_debug_lane` (after the fold icons): the hover circle (on a line without a breakpoint), then each mark (`paint_debug_mark`: circle; circle with a 5×1.5 `=` pair cut in the gutter background; diamond; 1.5px ring; the ring at 55% opacity; filled triangle; 1.5px triangle outline), a pointing hand, a capture-phase left/right press that stops propagation (no caret move, selection or fold toggle) and calls the handler, and a mouse-move repaint when the hovered line changes.
  - With a host gutter geometry, an execution or frame pointer draws as a 13px `arrow-right` (shaft and open head, 1.25px stroke, in the mark's colour) 2px after the numbers' column, over the decoration strip, instead of the triangle in the lane (`DebugLaneMark::arrow`, `debug_arrow_path`).
  - A pointer made `DebugMark::with_chip(color)` (getter `chip`) draws its arrow on a fill of that colour, as tall as the arrow and 2px past each side (`DebugLaneMark::chip`): the design's arrow on a panic's line.
  - A tooltip (`DebugLaneTooltip`, `Rc<dyn Fn(usize, &Window, &App) -> Option<AnyElement>>`, set with `EditorState::set_debug_lane_tooltip`, read through `InputExtras::debug_lane_tooltip`): in `layout_debug_lane`, while the pointer is over the lane on a line without a breakpoint, the element it builds for that buffer line is kept (`DebugLaneLayout::tooltip`), and prepaint lays it out at its own size and defers it (priority 1, unclipped) 16px right of the hover circle's left edge and 17px below its top. Exported with the other debug gutter types.
  - `layout_inline_values`: each visible line's values joined by three spaces in insertion order, shaped in the editor's font, italic, at 12px (each in its colour, else `muted_foreground`), 18px after the line's last glyph on its last wrapped row; painted after the text, clipped to the text area. `layout_line_annotations` takes them and puts a line's pill 18px after its values.
  - A value made `InlineValue::with_background(color)` (getter `background`) draws on a chip instead: upright at 11.5px, on a 15px-high fill of that colour with a 4px radius and 6px padding each side, centred on the row; the annotation pill moves past the chip's full width.
  - Tests: the lane is reserved only while a collection exists; marks track an inserted line and pointers draw last; a press on the lane reports its buffer line (with a fold above) and keeps the cursor and the fold; inline values follow the line end and push the annotation pill after them. gpui-base's manifest has no dev-dependencies and the workspace enables no `test-support`, so `cargo test -p gpui-base` from the root does not build its tests; they run from a scratch package outside the workspace whose `[lib] path` is `vendor/gpui-component/gpui-base/src/lib.rs`, with gpui-base's dependencies, the dev-dependencies `indoc = "2"` and `gpui_platform = { package = "gpui-pre-platform", version = "=0.3.12" }`, the `[patch.crates-io]` of `gpui-pre`/`gpui-pre-windows` and an empty `[workspace]`: `cargo test --features test-support --lib`.

Marked `// dove patch (debug gutter)`.

## gpui-base: line backgrounds

- `gpui-component/gpui-base/src/input/editor/decorations.rs`: `LineBackground { range, color }` (every line the range touches is filled; an empty range fills its line) and `LineBackgroundCollection` (`set`, `clear`, `dispose`, `get_ranges`), made with `EditorState::create_line_backgrounds_collection`. Ranges track edits as gutter decorations do (empty ranges kept).
- `input/base/kind.rs`, `input/editor/mod.rs`: `EditorExtras::line_backgrounds`, `InputExtras::line_backgrounds` (visible spans), cleared and edit-adjusted with the other decorations; `input/mod.rs` exports the types, and `gpui-component/src/input/mod.rs` re-exports them (`gpui_kit::component::input`).
- `input/base/element.rs`: `line_background_fills` picks each visible buffer line's fill (the last background covering it; a clear one only marks lines and leaves the fill to the others); `paint` fills the line's full row, text area and gutter, right after the folded-line backgrounds and before the active line's highlight, the selections and the text.

dove's disassembly view draws its source ↔ assembly colour bands with it, and the debugger its execution line. Marked `// dove patch (line backgrounds)`.

## gpui-base: remove a panel by id

- `gpui-component/gpui-base/src/dock/dock_area.rs`: `DockArea::remove_panel_id` is public (it was the private body of `remove_panel`). dove closes every pane by its `PanelId` (the tab's ✕, the menus, the bottom bar's block menu), so all of them go through the same removal and `on_removed` as a typed `remove_panel`. Marked `// dove patch (remove by id)`.

## gpui-component: close guard

- `gpui-component/src/dock/panel.rs`: `Panel::confirm_close(&mut self, window, cx) -> bool` (default `true`), mirrored on `PanelView` and its `Entity<T>` implementation, so a host holding any panel's handle can ask it before closing it. `false` means the panel asks first and removes itself once answered.

dove closes every pane through one path (`Workspace::close_panel`): the pane's `confirm_close` (a file with unsaved changes asks to save, a Flock block confirms stopping a running turn), then removal from the dock by id. Marked `// dove patch (close guard)`.

## gpui-base: empty centre

- `gpui-component/gpui-base/src/dock/dock_area.rs`: `DockAreaRenderer::render_empty_center(root, window, cx) -> Option<AnyElement>` (default `None`), which `DockArea::render` draws in place of the centre's root split while the centre holds no visible panel. `root` is the centre's root split, the node a panel dropped there is inserted beside.

dove's skin draws its empty canvas line there and takes a dragged tab dropped on it into the centre. Marked `// dove patch (empty centre)`.

## gpui-base, gpui-component: dock arrangement

- `gpui-component/gpui-base/src/dock/dock_area.rs`: `DockArrangement { bottom_beside, bottom_maximized, closed_bottom_strip }`, read and set with `DockArea::arrangement` / `set_arrangement` and handed to renderers on `DockContext::arrangement`. With `bottom_beside` the centre's column is a row and the bottom dock's size is a width; with `bottom_maximized` (and the bottom dock open) the centre is not drawn and the bottom dock fills its column; without `closed_bottom_strip` a closed bottom dock takes no room (default: the 29px strip, as before). Exported from `gpui-base/src/dock/mod.rs` and `gpui-component/src/dock/mod.rs`.

dove's Code view uses it for Settings › Layout's "Bottom panel sits right of the editor", the bottom panel's maximize (frame "Code tab · panes: resize, hide, split and move") and a bottom panel hidden without a strip. Marked `// dove patch (dock arrangement)`.

## gpui-base, gpui-component: hover cards

- `gpui-component/gpui-base/src/input/base/state.rs`: `InputBaseState::host_hover_cards` and `EditorState::set_host_hover_cards(bool)` / `host_hover_cards()`: the application draws the LSP hover and the diagnostic under the pointer itself, from `hover_popover()` and `diagnostic_popover()`.
- `gpui-component/src/input/overlay.rs`: with it set, `lsp_snapshot` reports neither, so the stock `HoverPopover` and `DiagnosticPopover` are never built for that editor. The hover delay, the hover request and the diagnostic lookup under the pointer are unchanged.

dove's file panes set it and draw one hover card for both (`crates/dove/src/chrome/hover_card`). Marked `// dove patch (hover cards)`.

## gpui-base, gpui-component: completion

The editor's completion works like VS Code's suggest widget: the provider is asked once per word, the editor filters and ranks the list itself, and accepting applies snippets, auto-imports and commands.

- `gpui-component/gpui-base/src/input/editor/lsp/completions.rs`:
  - A session per word (`CompletionSession` in `CompletionMenuState`): a request when a word starts, after a trigger character or on `ShowCompletions`; later keystrokes in the same word (at the caret the session left, one edit since, a single caret, no IME) refilter the stored items (`refilter_completions`) instead of asking again. It asks again (`TriggerForIncompleteCompletions`) only when the list was `isIncomplete` or the answer is still pending; deleting back past a typed word's start, moving the caret, an edit that isn't typing, or a list that no longer matches ends it. Late answers and resolves for an older list are dropped by a generation counter; the old guards (focus, revision, caret, IME, disabled, readonly) stay.
  - The provider is asked on the next turn, not inside the keystroke: an `InputEditsEvent` reaches its listeners only once the keystroke's update ends, so a request sent inside it went out before the language client's `didChange` for that keystroke, and the server answered for the text before it.
  - Item ranges stay in the coordinates of the request; `map_position`/`map_item` move every `textEdit` and `additionalTextEdits` range to the current text on each refilter (text typed or deleted at the caret since), a range starting at the request caret keeps its start there (`map_start`: asked right after `corner.`, clangd's edit takes in the `tp` typed since), `unmap_position` takes a resolved item back, so each range is shifted once. An item whose edit starts before the word (at a `.`, `$`, `#`) is filtered with the text from its edit's start.
  - `CompletionProvider`: `resolve_completions` (never called) is replaced by `resolve_completion(item, cx) -> Task<Result<CompletionItem>>` (default: the item; the item and the answer are in the current text) and `completion_accepted(item, window, cx)` (default nothing). The `CompletionHighlighter` / `highlight_prefix` / `highlight_contains` / `highlight_characters` API is removed: the editor sends the matched ranges.
  - `InputBaseState::set_completion_selection(ix)` (the menu's highlighted row, for commit characters), `resolve_completion_at(ix)` (once per item; the answer replaces the row's item and bumps the revision so the docs band repaints), `completion_accepting` (records the pick for its prefix, ends the session; called first by `insert_completion`), `resolve_accepted_completion` (an item accepted before its resolve answered is resolved then, and the additional edits before the insertion, an auto-import, are applied as their own undo step when the text up to the insertion is unchanged, as VS Code does) and `completion_accepted_hook` (calls `completion_accepted`; called last).
  - Commit characters: `accept_completion_on_commit_character` accepts the highlighted item when the typed character is one of its `commitCharacters`, then the character is typed after it. `base/kind.rs` `InputModeKind::before_text_typed`, called from `replace_text_in_range` for typed text (not IME, silent or history replays); `editor/mod.rs` implements it.
  - `hide_context_menu` also cancels the pending request; the session survives it, so the next keystroke in the word refilters.
- `gpui-component/gpui-base/src/input/editor/lsp/completion_filter.rs` (new): `fuzzy_match(query, target) -> Option<FuzzyMatch { score, ranges }>`, VS Code's fuzzy score: the query's characters in order, case-insensitive, the first on a word start (`matchOnWordStartOnly`), bonuses for the target's start, word starts and camelCase humps, consecutive runs and exact case; `score_completion` matches the `filterText` (else the label) and maps the ranges to the label when one contains the other ignoring case (else no highlights rather than wrong ones). `rank_completions`: score, then `sortText` (else label), stable in the server's order. `initial_selection`: the matching `preselect` item, else the most recent pick for the longest remembered prefix (`RecentCompletions`, a global map prefix → label capped at 500, like `recentlyUsedByPrefix`), else 0. `input/mod.rs` exports `CompletionMatch`, `FuzzyMatch`, `fuzzy_match`, `score_completion`.
- `gpui-component/gpui-base/src/input/editor/lsp/overlay.rs`: `CompletionMatch { item: Rc<CompletionItem>, highlights }`; `CompletionMenuState::items: Vec<CompletionMatch>` (filtered, ranked) and `selected`; `present_completion_items` starts a session with the given items. `insert_completion` inserts like VS Code: the `textEdit` (the `insert` range of an `InsertReplaceEdit`, VS Code's default), else `insertText`/label over the typed word (before, it inserted at the range end and doubled the prefix); snippets when `insertTextFormat` is 2; continuation lines indented like the line unless `insertTextMode` is `asIs`; the `additionalTextEdits` in the same undo step; at every caret.
- `gpui-component/gpui-base/src/input/editor/snippet.rs` (new, text only): the LSP snippet grammar (tabstops, nested placeholders, choices, variables with defaults, regex transforms of variables and mirrors with `/upcase`, `/downcase`, `/capitalize`, `/camelcase`, `/pascalcase` and `+if`/`?if:else`/`-else`, escapes); mirrors take their tabstop's text, unknown variables become placeholders holding their name, a final tabstop at the end when there is no `$0`, anything that doesn't parse is text. `SnippetSession` keeps every tabstop's occurrences per inserted copy, steps through them, rewrites transform mirrors when their tabstop is left, follows edits (`adjust_for_edit`) and splices a snippet inserted inside the active tabstop into the running session.
- `gpui-component/gpui-base/src/input/editor/snippet_session.rs` (new): `insert_snippet(SnippetInsertion)` (per caret, one undo step, selections recorded), `move_snippet_tabstop` (the active tabstop's occurrences become the selections, placeholders selected, mirrors as extra carets; the final tabstop ends the session; a caret outside the snippet ends it and the key keeps its meaning), `leave_snippet`, choices offered in the completion menu, and the variables an editor knows (`TM_SELECTED_TEXT`, `TM_CURRENT_LINE`, `TM_CURRENT_WORD`, `TM_LINE_INDEX`, `TM_LINE_NUMBER`, `CLIPBOARD`). `base/kind.rs`: `EditorExtras::snippet_session`, `InputModeKind::move_snippet_tabstop` and `leave_snippet`; `editor/mod.rs` adjusts the session with the other annotations and clears it with them.
- Keys: `editor/indent.rs` Tab goes to the inline suggestion first (it accepts it and closes the menu), then the open completion menu (it accepts), then the next tabstop, then indents; Shift+Tab goes to the previous tabstop, then outdents. `base/state.rs` Escape leaves the snippet (after closing a menu). `base/movement.rs` PageUp/PageDown go to the open menu.
- `gpui-component/src/input/popovers/completion_menu.rs`: mirrors `items` and `selected` (scrolled into view); rows of 24px, 1px apart: the kind's word coloured by group (callables magenta, values blue, types yellow, the rest muted), the label with the matched characters bold and blue, `labelDetails.detail` muted after it, `labelDetails.description` (else `detail`) muted, right-aligned and truncated, deprecated items struck through; 12 rows high. Up/Down wrap, PageUp/PageDown move 12 rows and clamp, the pointer highlights; every move reports the row (`set_completion_selection`) and resolves it 100ms after it rests (`resolve_completion_at`). Enter and Tab (`IndentInline`) accept, Escape closes. A band under the rows shows the highlighted item's documentation, its first paragraph (markdown or text), hidden when it has none. The GPUI-free parts are in `completion_rows.rs` (new): the icon for every `CompletionItemKind`, highlight ranges kept within the label, steps, the description and docs parts. `src/input/overlay.rs` mirrors the editor's state into the menu; `src/input/mod.rs` re-exports `CompletionMatch`.
- `gpui-component/src/inspector.rs`: the inspector's completion items filter on `.name` (the text from their edit's start) instead of the prefix typed when they were asked for, which the client-side filter would hide.
- Tests: the scorer (camelCase and word starts, prefix before scattered matches, exact case, `sortText` ties, highlights in multibyte labels, preselect and recent picks), the position maps, the session (refiltering without asking again, incomplete lists asked again, the request going out after the edit is reported, deleting the word or moving away, commit characters, recent picks, resolving once, edits following the typed word, resolved edits shifted once, accepting before the resolve), the snippet parser and session (nesting, escapes, choices, mirrors, transforms, `$0` at the end, Tab and Shift+Tab, ranges after typing, nested snippets, multiple carets, one undo step), in `completion_filter.rs`, `completions.rs`, `snippet.rs`, `snippet_session.rs` and `base/state.rs`; `completion_rows.rs`, and in `src/input/overlay.rs` Tab accepting the highlighted item once. gpui-base's run from the scratch package described under "debug gutter"; gpui-component's from a scratch package outside the workspace made from its manifest (`[lib] path` into a copy of the upstream layout: `crates/component/src` and `crates/base/src` copied from `vendor/`, `crates/assets`, `examples/fixtures` and `themes` from the gpui-component checkout at the root's rev, which its `include_bytes!`/fixtures read), the `gpui-base` dependency at `vendor/gpui-component/gpui-base`, the same dev-dependencies and `[patch.crates-io]`, the root's `Cargo.lock` and `.cargo/config.toml`, `cargo +1.99.1-x86_64-pc-windows-msvc test --offline --features test-support --lib`.

dove's side (`crates/dove-lsp/src/client.rs` capabilities, `completionItem/resolve` and `itemDefaults`; `crates/dove/src/lsp.rs` resolve, commands, `allCommitCharacters` and the open documents' words; Ctrl+Space in `crates/dove/src/actions.rs`) is ordinary dove code. Marked `// dove patch (completion)`.

## gpui-base, gpui-component: line gaps

- `gpui-component/gpui-base/src/input/editor/line_gaps.rs` (new): `LineGap { line, height, render }`, room above a buffer line for an element the application draws there, and `GapRows`, the gaps placed on a frame's display rows (`upto`, `row_at`, `total`).
- `input/base/state.rs`: `EditorState::set_line_gaps(Vec<LineGap>)` replaces the gaps; `refresh_gap_rows` places them each frame (a gap with no height is kept: it moves no line and its element floats over the lines below, as the debugger's panic card); scrolling and the content height count them. `buffer_line_at_y` and `y_of_buffer_line` turn a content y into a (fractional) buffer line and back, wrapped rows, folds and gaps counted: the minimap scrolls by them.
- `input/editor/display_map/text_wrapper.rs`: each `LineLayout` carries its own `gap`, so hit testing, carets, selections and wrapped rows measure past it without knowing about it; a point in a gap is on the line's first row.
- `input/base/element.rs`: rows are laid out with the gaps between them (line numbers, fold icons, the debug lane, inline values, annotations, folded-line marks, the visible-row range); each visible gap's element is prepainted across the editor's whole width, its horizontal paddings and gutter included, above the text. `input/editor/indent.rs`: indent guides skip the gaps. `input/mod.rs` and `gpui-component/src/input/mod.rs` export the types.

dove's file panes draw an agent's change in them (the "Worker changed 4 lines here" bar and the lines it removed, struck through), Ctrl+I's change, and the file on disk while comparing (`crates/dove/src/panes/file/`). Marked `// dove patch (line gaps)`.

## gpui-base, gpui-component: line margin and line notes

- `gpui-component/gpui-base/src/input/editor/line_margin.rs` (new): `LineMargin { width, render }` and `MarginLine { line, top, height }`; `input/base/state.rs`: `EditorState::set_line_margin(Option<LineMargin>)`. `input/base/element.rs`: `prepaint_line_margin` hands the render function every visible buffer line's place (below its gap, past the inline completion's ghost lines, from the visible area's top) and prepaints the one element it returns at the gutter's left edge, `width` wide; it is painted over the gutter and under the line gaps, clipped to the input. The host moves its gutter geometry right by the width.
- `input/editor/decorations.rs`: `LineAnnotation::note(range, message, color)`, a quiet note: ranked after every diagnostic, laid out as plain text in its colour (no pill, no icon), right-aligned 16px from the editor's right edge but never over the line's text or inline values, and taking no clicks; `input/base/state.rs`: `line_note_bounds()`, where the last frame drew one (published with the layout at the end of prepaint).
- `input/mod.rs` and `gpui-component/src/input/mod.rs` export the types.

dove's file panes draw git blame with them: who changed each line in the margin, and who changed the line you're on in a note (`crates/dove/src/panes/file/blame.rs`). Marked `// dove patch (line margin)` and `// dove patch (line notes)`.

## gpui-base: fold here

- `gpui-component/gpui-base/src/input/editor/display_map/fold_map.rs`: `candidate_around(line)`, the start of the innermost fold candidate holding a buffer line; `display_map.rs`: `DisplayMap::fold_start_around`.
- `input/base/state.rs`: `EditorState::toggle_fold_around(line)` folds that range, or unfolds it when folded; `false` when no range holds the line.

dove's editor binds it to Ctrl Shift [ and the line-number menu's Fold. Marked `// dove patch (fold here)`.

## gpui-base, gpui-component: editor gutter

- `gpui-component/gpui-base/src/input/editor/gutter_geometry.rs` (new): `GutterGeometry { min_column, number_left, number_right, lane_left, text_gap }`, a gutter laid out to the host's numbers: right-aligned numbers in a column at least `min_column` wide, the decoration strip after it, then `text_gap` to the text; the debug lane at `lane_left`; the fold chevrons right of the numbers (see "fold chevrons under a host gutter"). `columns()` and `number_digits()` with tests.
- `input/base/state.rs`: `line_number_text_size(size)` (numbers smaller than the text), `set_gutter_geometry(Option<GutterGeometry>)` and its getter `gutter_geometry()` (the Run view places a breakpoint's menu by the debug lane), `set_padding_top(Option<Pixels>)` (room above the first line instead of what the input's size gives) and `set_scrollbar_track(Option<(width, right)>)` (where the host's scrollbar draws its track, for the overview ruler's marks).
- `input/base/state.rs` + `element.rs`: `set_bright_line_numbers(Option<Vec<usize>>)`: those lines' numbers are drawn in the active line number colour instead of the cursor line's (dove lights the working agent's caret line, as every editor frame lights L44).
- `input/base/element.rs`: `layout_line_numbers` returns the geometry's text x; numbers are painted right-aligned at the column's end; decoration-strip bars are full height and square; the debug lane sits at `lane_left`; overview-ruler marks are drawn on the host's track at its full width.
- `input/editor/highlighting.rs`: `editor_line_number` / `editor_active_line_number` theme colours; `gpui-component/src/input/input.rs` passes them. `input/mod.rs` and `gpui-component/src/input/mod.rs` export `GutterGeometry`, `EditorScrollbarContext` and `EditorScrollbarRenderer`.
- `gpui-component/editor-gutter.patch` holds the whole dove patch of gpui-base's and gpui-component's input (editor) code, their Cargo.tomls and the go highlights against upstream gpui-component@39ab849, to re-apply on an update (regenerated with `git diff --no-index` of the upstream and vendored trees).

dove's file panes set it (`crates/dove/src/panes/file/gutter.rs`): a 44px column with 12px right padding, the 3px role bar, code at 57px, 4px top padding, a 6px scrollbar track 2px from the right. Marked `// dove patch (editor gutter)`.

## gpui-base: match chips

- `gpui-component/gpui-base/src/input/editor/decorations.rs`: `RangeDecorationStyle::Chip { height, radius }`, a fill drawn as one rounded box per row piece of the range, `height` tall and centred on the row.
- `input/base/element.rs`: `layout_range_decorations` lays it out; `rounded_box` builds the path.

dove's find bar marks its matches with it, 18px tall with radius 3 as "Editor · more interactions" draws them (`crates/dove/src/panes/file/find.rs`). Marked `// dove patch (match chips)`.

## gpui-base: line selection

- `gpui-component/gpui-base/src/input/base/element.rs`: under a gutter geometry, the lines a selection covers whole (from their start through their line break) are one band across the whole editor, gutter included (`layout_whole_lines`); the partial lines before and after are drawn as before.

dove's code editor draws a selection of whole lines that way ("Dove IDE · Code view", lines 46-48). Marked `// dove patch (line selection)`.

## gpui-base: hover chip

- `gpui-component/gpui-base/src/input/base/state.rs`: `EditorState::{set_hover_highlight, hover_highlight}`, whether the editor lights the symbol its hover is about (on by default).
- `input/base/element.rs`: `layout_hover_highlight` draws nothing when it is off.

dove's code editor turns it off: its hover card draws the word as a rounded chip, 18px tall and 1px wider than the word on each side, as "Dove IDE · Hover on a symbol" does (`crates/dove/src/chrome/hover_card/mod.rs`, `CardAnchor`). Marked `// dove patch (hover chip)`.

## gpui-component: popup gap

- `gpui-component/src/input/input.rs`: a code editor's frame lays its children out without the input's 6px gap. An open popup (the completion menu) is an in-flow child of that frame, and the gap before it made the editor 6px narrower while the menu was open (its right edge, change bars and scrollbar moved left). Marked `// dove patch (popup gap)`.

## gpui-component: completion look

- `gpui-component/src/input/popovers/completion_menu.rs`: `CompletionLook` (background, border, shadow, radius, width, the selected row, label/detail/kind colours, the docs band's colours, the UI font, and `nudge`: margins that move the menu from its caret point), read as a global the app sets; without one the menu follows the theme. With it: 12 rows of 24px with a 1px gap in a 5px inset, and the highlighted item's documentation (its first paragraph) in a band under the rows.
- `popovers/completion_rows.rs`: `kind_word(kind)`, the word a row shows for its kind ("method", "field", at most six letters), tested. `popovers/mod.rs` and `input/mod.rs` export `CompletionLook`.

dove installs it from its theme (`panes::file::install_completion_look`), drawn as "Typing: completions and AI suggestion". Marked `// dove patch (completion look)`.

## gpui-base, gpui-component: inline hint

- `gpui-component/gpui-base/src/input/editor/lsp/completions.rs`: `InlineCompletionHint { ghost, key, key_font, key_text, key_background, label, label_font, label_text, more, tail }` and `EditorState::set_inline_completion_hint(Option<…>)`; the inline suggestion shows beside the completion menu too (only the code-action menu holds it back). `more` lists further keys with what they do ("Ctrl →", "one word"), `tail` the words after them ("· qwen3-coder on this computer"). `accept_inline_completion_word` takes the suggestion's next word (`first_word_end`, tested: what comes before the word and the word itself, a line break alone) and leaves the rest showing.
- `input/base/kind.rs`, `input/editor/mod.rs`: `InputModeKind::inline_completion_hint` and `accept_inline_completion_word`, kept in `EditorExtras::inline_hint`. `input/base/movement.rs`: Ctrl → (move to next word) takes the suggestion's next word while one shows.
- `input/base/element.rs`: the ghost text in the hint's colour, then each key in a small box followed by what it does ("Tab accept all  Ctrl → one word  Esc dismiss"), then the tail. `input/editor/indent.rs`: Tab takes the suggestion first and closes the completion menu beside it. `input/mod.rs` and `gpui-component/src/input/mod.rs` export the type.
- `input/base/state.rs` `InputBaseState::enter`: Enter inserts its line break silently, so `on_text_typed` (which schedules the inline suggestion) never ran and a fresh line under code got no suggestion. With a single caret it now calls `InputModeKind::on_line_break` (`input/base/kind.rs`, default nothing), which the editor (`input/editor/mod.rs`) implements as `schedule_inline_completion`.

dove's AI suggestion (`crates/dove/src/lsp/suggest.rs`) uses it. `EditorState::has_inline_completion`, `EditorState::accept_inline_completion`, and `EditorState::accept_inline_completion_word` are public so dove's own Tab (the next edit, `crates/dove/src/panes/file/typing.rs`) and named commands (`dove::AcceptInlineSuggestion`, `dove::AcceptInlineSuggestionWord`) can check and accept active suggestions directly. Marked `// dove patch (inline hint)`.

## gpui-component: Go's `nil`

- `gpui-component/src/highlighter/languages/go/highlights.scm`: `nil` is highlighted as a keyword, as dove's design colours it. Marked `; dove patch (go nil)`.

## gpui-pre: frame and entity counters

- `gpui-pre/src/window.rs`: `Window::frames_drawn()`, `Window::frames_presented()` and `Window::input_events()`, counted in `Window::draw`, `Window::present` and `Window::dispatch_event` since the window opened. `gpui-pre/src/app.rs`, `app/entity_map.rs`: `App::entity_count()`, the entities alive.

dove's automation `stats` query reports them, so a script can measure whether dove draws while idle (and tell an idle stretch from one where somebody moved the mouse over the window) and whether a loop of actions leaves entities behind. Marked `// dove patch (frame counters)` and `// dove patch (entity count)`.

## gpui-pre: frame times

- `gpui-pre/src/window.rs`: `Window::take_frame_times()` returns how long each `Window::draw` and each present since the last call took, in microseconds (the most recent `Window::FRAME_TIMES_KEPT` of each), recorded in `Window::draw` and `Window::present`.

dove's automation `stats` query reports their count, median, 95th percentile and longest as `draw_us` and `present_us`, so two queries around an interaction give its frame times in a release build. Marked `// dove patch (frame times)`.

## gpui-pre: frame sources

- `gpui-pre/src/frame_sources.rs`: `record_frame_sources(bool)` and `take_frame_sources(WindowId)`. While recording is on, every request that takes a clean window to dirty is counted under what asked and the source line that asked: `App::notify` (now `#[track_caller]`, through `App::notify_from`), `Context::notify` (named by the entity's type), `Window::refresh`, `App::refresh_windows` and `Window::request_animation_frame` (all `#[track_caller]`).
- `gpui-pre/src/elements/animation.rs`: `with_animation`, `with_animations` and `with_spring` are `#[track_caller]`, and the element asks for its frames (`Window::request_animation_frame_from`, also the `max_fps` timer) on behalf of that call, so an animation that never stops is named by the line that built it.

dove's automation turns recording on and its `stats` query reports `frame_sources` per window: a window at rest draws nothing, so what shows up there while nothing changes is a leak with its line. Off (any normal launch) it costs one thread-local read per notify. Marked `// dove patch (frame sources)`.

## gpui-pre: active status

- `gpui-pre/src/window.rs`: `Window::set_active_status(bool, cx)`, what the window does when the platform reports it became active or inactive (the platform callback now calls it).

dove's automation `active` command calls it, so a parked test window can be told it is active (its focused caret shows and blinks) without taking the foreground from the user. Marked `// dove patch (active status)`.

## gpui-pre: file drop modality

- `gpui-pre/src/window.rs`, `Window::dispatch_event`: a file drop's `Entered`, `Pending` and `Submit` set the input modality to the mouse's, as a mouse move or press does. They left it as it was, so after a key press (keyboard modality) every hitbox reported itself not hovered and no `on_drop` ran: a folder dragged in from File Explorer after typing was ignored. On Windows no mouse event comes during an OLE drag to set it back.

Marked `// dove patch (file drop modality)`.

## gpui-pre, gpui-base: tooltip block

- `gpui-pre/src/window.rs`: `Window::block_tooltips(bool)` and `Window::tooltips_blocked()` (a refresh when it changes).
- `gpui-pre/src/elements/div.rs` (shared by `div` and `InteractiveText` tooltips): while blocked, `handle_tooltip_mouse_move` schedules no show, `show_tooltip` drops a delayed show that comes due, and `handle_tooltip_check_visible_and_update` hides a shown tooltip on the next frame's prepaint.
- `gpui-component/gpui-base/src/tooltip.rs`: `TooltipOverlay::request_show` ignores requests while blocked, and its render drops what it shows or has pending.

dove's confirmation card (`crates/dove/src/chrome/confirm.rs`) blocks tooltips while it is open, so a tooltip of the button that asked (whichever API made it) neither stays over the card nor opens under it. Marked `// dove patch (tooltip block)`.

## gpui-component: an open menu holds tooltips

- `gpui-component/src/tooltip.rs` (`ManagedTooltipExt`, the tooltips of `Button` and every managed trigger): no hover shows a tooltip while a `PopupMenu` has the focus (it does while it is open: a dropdown's, a context menu's), and a right press dismisses the trigger's tooltip and keeps it away until the pointer leaves, as a left press did.
- `gpui-component/src/menu/popup_menu.rs`, `menu/mod.rs`: the menu's key context, crate-visible as `menu::POPUP_MENU_CONTEXT`.

Without it a button with a tooltip and a menu (the top strip's bell) showed its tooltip over its own open menu once the pointer came back to it, and a right-click menu opened under a tooltip already showing. Marked `// dove patch (menu holds tooltips)`.

## gpui-component, gpui-base: tooltip alignment

- `gpui-base/src/tooltip.rs`: `TooltipRequest::with_align(Align)` and `TooltipPositioner::align(Align)` hand the shared `Positioner`'s alignment along the chosen side (start, centre, end) to the tooltip; unset, it stays centred on its trigger.
- `gpui-component/src/tooltip.rs`: `ManagedTooltipExt::managed_tooltip_aligned(placement, align, build)` (and `managed_tooltip_full`, which `managed_tooltip_with` now calls with no alignment).

The design's Stop tooltip over the agents panel's send button sits right-aligned to the button; centred, the window edge pushed it in elsewhere. Marked `// dove patch (tooltip align)`.

## gpui-component: an input's placeholder colour

- `gpui-component/src/input/input.rs`: `Input::placeholder_color(color)` paints that input's placeholder in `color` instead of the theme's muted foreground (it sets the projected `muted_foreground`, which a single-line input uses for nothing else).
- `gpui-component/src/input/textarea.rs`: `Textarea::placeholder_color(color)` passes the same colour to the input it renders (a textarea's ghost text of an inline suggestion takes it too).

The design greys some placeholders more than others (the sidebar Search's "Replace" and file filters are `#636366`, its Outline's "Filter symbols" `#8e8e93`); the theme has one muted colour for every input. Marked `// dove patch (placeholder colour)`.

## gpui-component: a button's own hover style

- `gpui-component/src/button/button.rs`: `Button::hover(f)` (shadowing `InteractiveElement::hover`) keeps the caller's hover style, and `render` lays it over the variant's hover colors. Test: `test_hover_style_lays_over_the_variants`.

GPUI keeps one hover style per element and debug-asserts on a second ("hover style already set"); `Button::render` always sets the variant's, so any `Button` given `.hover(...)` panicked in a debug build as it drew, with no caller frame in the backtrace, and in a release build lost its hover style. dove's composer Flock-flow chip (shown once a flow of your own is saved) does it. Marked `// dove patch (button hover)`.

## gpui-component: rows in view

- `gpui-component/src/message_scroller.rs`: `MessageScrollerState::item_in_view(ix)`, whether a row shows in the viewport as the list was last laid out (`ListState::item_is_above_viewport`/`item_is_below_viewport`), `None` before the list knows.

The list draws 400px of rows above and below what shows. dove's chat (`crates/dove/src/panes/agent.rs`, `AgentPanel::arm_ticker`) redraws for a clock or a prompt's age only when one that shows reads differently, not for one drawn in that margin. Marked `// dove patch (rows in view)`.

## gpui-component: compiled highlight queries are shared

- `gpui-component/src/highlighter/highlighter.rs`: `CompiledQueries` (the combined highlight query, the injections query and the pattern indices read off them) is compiled once per language and shared by every `SyntaxHighlighter` of it (`SyntaxHighlighter::query` is an `Arc<Query>`); the highlights query injected layers are styled with is shared the same way, by language, instead of compiled once per document. Both caches are keyed by language name and checked against `LanguageRegistry::generation()` and the grammar, so a language registered again (or parsed by another grammar) compiles again. Test: `test_highlighters_of_a_language_share_its_compiled_queries`.

`Query::new` analyses every pattern of a query: 16 to 22 ms for C++ on the UI thread, paid before for every opened file, every hover card with a signature and the first code block of each markdown view. Marked `// dove patch (query cache)`.

## gpui-component: the injection pass keeps to the edit's time budget

- `gpui-component/src/highlighter/highlighter.rs`: `SyntaxHighlighter::injection_cost` is how long the last injection pass over the document took. `update`/`update_edits` with a `timeout` return `false` after the main parse, without running the pass, when that was longer than the timeout: the tree is the new one, the layers keep their edited ranges. `apply_background_tree` takes the cost of the background pass.
- `gpui-component/src/highlighter/input_adapter.rs`: the background parse times its injection pass and hands the cost over, so a document whose injections became cheap goes back to running them with the edit. Test: `test_slow_injection_pass_is_left_to_the_background`.

The pass runs the injection query over the whole tree and parses every layer again (in Rust every macro invocation is one): 11 ms per keystroke on the UI thread in a 3,800-line Rust file, where the main parse has a 2 ms budget. The editor already finishes a parse it could not complete in time on a background thread 150 ms after the last edit; the injected highlights now arrive that way too when they cost more than the budget. Marked `// dove patch (bounded injections)`.

## gpui-base: an editor lays out only the rows its content mask shows

- `gpui-component/gpui-base/src/input/base/state.rs`: `InputBaseState::viewport_clip`, the part of a multi-line input's own height that the window's content mask shows (its top within the input and its height), set by each prepaint and `None` when the mask shows all of it.
- `gpui-component/gpui-base/src/input/base/element.rs`: the prepaint measures it, and `calculate_visible_range` chooses the rows for that part (with one row to spare above) instead of for the input's whole height.
- `gpui-component/gpui-base/src/input/base/movement.rs`: Page Up and Page Down move by that part's height.

An editor always laid out every row inside its own bounds, which is right while its bounds are its viewport. dove's Changes pane puts the editor of a file being edited inside the diff at the file's full height, in the diff's own scroll (`crates/dove/src/panes/diff_surface/edit.rs`): without this a 20,000-line file would shape 20,000 rows every frame. An editor whose bounds are all on screen behaves as before. Marked `// dove patch (clipped rows)`.

## gpui-base / gpui-component: large file loading, O(1) unwrapped display map, and bounded shaping

- `gpui-component/gpui-base/src/input/editor/display_map/text_wrapper.rs`, `wrap_map.rs`, `display_map.rs`: `TextWrapper` defers rebuilds on `set_font`/`set_tab_size`/`set_wrapping_indent`/`set_wrap_width` until `prepare_if_need` (coalescing 3-4 first-frame full-file passes into 1), ignores non-positive `wrap_width <= 0`, adds `TextWrapper::replace_text` (used by `WrapMap::replace_rope`) to reset `lines`, `inline_metrics`, and cached measurements cleanly on full-buffer replacement so shorter replacements never leave stale trailing rows, and adds an O(1) zero-allocation direct mode (`UNWRAPPED_DIRECT_THRESHOLD = 4096`) when `wrap_width.is_none()` so multi-million-line files (e.g. 35M LOC) skip building a multi-GB `SumTree<LineItem>`.
- `gpui-component/gpui-base/src/input/editor/display_map/fold_map.rs`: `is_fold_candidate` and `is_folded_at` use binary search (`O(log C)`) instead of linear scan (`O(C)`) per visible line per frame.
- `gpui-component/gpui-base/src/input/base/element.rs`: moves `ensure_text_prepared` after `on_layout_changed`/`set_wrapping_indent`, caps `longest_row` shaping above 4 KiB, and caps unwrapped visible-line shaping to a generous window past the horizontal scroll viewport so 32 KB-1 MB single lines (wide TSVs/minified files) stay fast.
- `gpui-component/gpui-base/src/input/base/state.rs`, `input/mod.rs`, `gpui-component/src/input/mod.rs`: exposes `RopeBuilder` and `InputBaseState::set_rope` for zero-copy streaming load off the UI thread, uses `Rope::len_utf16` in `replace_text`, avoids duplicate full-file `Rope::from` on whole-buffer replacement, bounds `previous_start_of_word_at`/`next_end_of_word_at` to a local window, and caps `aria_value` at 64 KiB so Windows UIA does not clone multi-MB buffers every frame.

Marked `// dove patch (large file perf)`.

## gpui-pre-windows: demand-driven vsync

- `gpui-pre-windows/src/platform.rs`, `window.rs`, `events.rs`: `WindowsPlatform` keeps a shared `VsyncWake` (`Mutex<bool>` + `Condvar`) and each `TrackedWindow` carries a `frame_requested: Arc<AtomicBool>`. `WindowsWindow` implements `PlatformWindow::frame_waker` and `PlatformWindow::schedule_frame` (and wakes on DirectManipulation hit-test / inertia events), setting `frame_requested` and waking the `VSyncProvider` thread. When no window has requested a frame, `VSyncProvider` parks for up to 500 ms (keeping GPU device-lost checks alive) instead of calling `RedrawWindow(..., RDW_INVALIDATE)` on every window at 60–240 Hz while idle. Marked `// dove patch (demand-driven vsync)`.

## gpui-pre-windows: drawing without a graphics card

- `gpui-pre-windows/src/directx_devices.rs`: with `DOVE_GPU=software` in the environment, `get_adapter` passes over the real adapters and takes the software one (Microsoft Basic Render Driver), so a machine with a GPU draws the way a VDI or a remote desktop without one does. For measuring and testing; nothing changes when the variable is unset.

Marked `// dove patch (software GPU)`.

### Running dove without a graphics card

On a virtual desktop, or in a remote desktop session on a machine without a GPU, Windows gives dove the software adapter (Microsoft Basic Render Driver): every pixel is computed on the processor. Drawing the whole window for every frame, as GPUI does, then costs about half a second of processor time a frame at 1888x1200 and two seconds at 3533x2208, whatever the frame changed. (Zed, on the same GPUI, is unusable there: zed-industries/zed#42632.) Two things make dove usable:

- Partial repaint (the next section): only what a frame changed is drawn and presented.
- The lean look (`crates/dove/src/lean.rs`): when the adapter the first window's renderer reports (`Window::gpu_specs`) is a software one, dove turns motion off (`App::set_reduce_motion(true)`, and the caret, scroll and typing motion of inputs) and keeps the caret from blinking, so a window at rest draws nothing. It is decided as the first window opens, before its first frame, and holds for the session. The saved motion settings are not changed. Settings > Appearance > Graphics names the adapter dove draws on and, on a software one, says that the lean look is on and why, with a switch (`lean_look` in `settings.json`, read at launch). The window is opaque on every adapter.

Motion is off as well, with any adapter, when Windows has "Animation effects" switched off (`SPI_GETCLIENTAREAANIMATION`): `gpui_kit::init` reads that into `App::reduce_motion` at launch (`gpui-base/src/reduce_motion.rs`).

To see dove as such a machine shows it, on one with a graphics card: `DOVE_GPU=software dove <folder>`.

What the two do, measured with `target/vdi/vdi.mjs` (not tracked) on the software adapter (`DOVE_GPU=software`) with the window at 1888x1200 and the process pinned to four cores, medians of four runs (two for the diff view, the command sheet and rest). Before is GPUI's whole frames with the lean look switched off (`DOVE_REPAINT=full`), measured when dove still had a see-through Glass window; after is the default. Processor time is the whole process's.

| Scenario | Before: frames, CPU s, CPU s a frame | After: frames, CPU s, CPU s a frame | Share of the window painted |
| --- | --- | --- | --- |
| Diff view, 200 wheel steps (pane maximized) | 401, 193.8 s, 0.484 | 210, 28.7 s, 0.137 | 31 % |
| Typing a 58-character line | 65, 34.3 s, 0.523 | 54, 1.5 s, 0.028 | 0.03 % |
| 80 caret moves | 82, 42.8 s, 0.522 | 63, 3.7 s, 0.058 | 8.5 % |
| Editor, 200 wheel steps (pane maximized) | 562, 297.2 s, 0.528 | 200, 33.3 s, 0.166 | 39 % |
| Command sheet opened and closed 8 times | 79, 48.4 s, 0.612 | 16, 9.8 s, 0.613 | 100 % |
| 5 s at rest | 11, 5.2 s | 0, 0.5 s | – |

Scrolling stays at about 7 frames a second either way, now with about one core busy instead of four. Starting a rect's drawing at the opaque quad that hides everything under it (step 4 of "How it works" below) takes about a quarter off scrolling: without it, 0.183 CPU s a frame in the diff view, 0.222 in the editor and 0.066 moving the caret.

## gpui-pre, gpui-pre-windows: partial repaint

GPUI's DirectX renderer cleared the window and drew every primitive of the scene for every frame, then presented the whole frame, whatever the frame changed: a blinking caret cost as much as a scroll. On a graphics card that is cheap. Where Windows draws on the processor (see the section above) it is all there is to pay for. There the renderer now repaints only what a frame changed, and a frame that changed nothing is neither drawn nor presented.

`DOVE_REPAINT` in the environment chooses, for comparing: `partial` paints in part with any adapter, `full` keeps the old behaviour with any adapter (every frame handed over is drawn whole and presented), and `check` paints in part and then also draws every frame whole and compares the two pixel by pixel, a frame it took as unchanged with the one on screen; what differs goes to stderr as `dove repaint check: ...`, with a count every 50 frames. `DOVE_REPAINT_LOG=1` prints every 120 frames how many were unchanged, drawn whole (and why) and drawn in part, how much of the window those painted, and how long comparing took; `DOVE_REPAINT_LOG=frames` also prints, for every frame presented, its number, how much of the window was painted for it and the rects it changed.

Without `DOVE_REPAINT` it is on where a software adapter draws (`RepaintMode::of`, when the renderer is made and again after a lost device), where it is the difference between usable and not (the numbers are under "Running dove without a graphics card"). A graphics card keeps GPUI's whole frames: there comparing the frames (about 0.09 ms a frame scrolling at 3533x2208), copying what the back buffer lacks and drawing rect by rect cost more than drawing everything. On an RTX A3000 at 3533x2208 (`target/vdi/vdi.mjs`, medians of three or four runs each, whole against partial), the renderer's time for a frame (`present_us`) went from 0.36 to 0.54 ms at the median and from 0.62 to 0.96 ms at the 95th percentile scrolling a file, from 0.36 to 0.56 ms scrolling the diff view and from 0.35 to 0.47 ms typing, at the same frames per second and with the process's processor time within the spread of the runs; only moving the caret got cheaper (2.21 against 1.86 processor seconds for 80 moves). With a graphics card, `DOVE_REPAINT=partial` also leaves out the frames GPUI draws twice a second for an unfocused caret's blink timer, which change nothing, and tells the compositor (and a remote-desktop encoder behind it) which rects of a frame changed.

### What changed

`gpui-pre`:

- `src/scene.rs`: `Scene::generation()`, a number `Scene::finish` gives each finished scene, so the renderer knows a scene handed over again without comparing it.
- `src/platform.rs`: `PlatformWindow::presented_last_draw()` (default `true`): whether the last `draw` put a frame on screen.
- `src/window.rs`: `Window::present` counts a frame in `frames_presented`, and records its time, only when the platform says it was put on screen. dove's automation `stats` therefore reports the frames really presented.

`gpui-pre-windows`:

- `src/directx_renderer/damage.rs` (new): what a frame changed. `Marks` (one `Mark` per primitive: a hash of everything the renderer reads of it but its `order`, the pixels it can touch, its place in the drawing order), `Differ::diff` (the pixels that can differ between two frames), `Rects` (damage as at most six rects that do not overlap), `Damage` and `stale` (what a buffer some presents old lacks of the frame presented last), `covers`, `stretches` (the primitives of a batch that reach into a rect), `Cover` and `Marks::covered_from` (the opaque quad under which nothing of a rect shows). Unit tests in the file.
- `src/directx_renderer.rs`: `Repaint` (what the renderer knows of the frames in the swap chain's buffers), `RepaintMode` and `RepaintMode::of` (the mode for the adapter, or `DOVE_REPAINT`), `draw_changed`, `copy_last_frame`, `render_rects`, `present_dirty`, `check_against_whole`, `read_render_target`; `DirectXRenderer::draw` goes through `draw_changed` in the partial and check modes; `pre_draw` clears only when given a colour; `draw_paths_to_intermediate` takes the rect a frame painted in part is clipped to; `DirectXResources` keeps two rasterizer states, without and with the scissor test (`create_rasterizer_state`, was `set_rasterizer_state`); `DirectXRendererDevices::device_context1` (for `ClearView`); `resize`, a lost device and `render_to_image` make the next frame a whole one.
- `src/directx_atlas.rs`: `DirectXAtlas::rewrites()`, which goes up when texels an earlier frame's sprite may still name can have changed (a tile removed, a tile put into a kind of texture that has lost one, a lost device).
- `src/window.rs`: `presented_last_draw`.

Marked `// dove patch (partial repaint)`.

### How it works

1. What changed. The scene just painted is compared with the one on screen by their marks, kind by kind (shadows, quads, underlines, the three kinds of sprite, batches of paths). Marks are matched by hash whatever their position in the list, so a primitive inserted early costs only itself. A mark without a match is damage: where the primitive was, and where it is. A shadow reaches three blur radii past its bounds, a sprite with a transformation covers the box around its four transformed corners, and everything is cut to its content mask. A batch of paths is one mark (the paths are rasterised together and copied to the frame as one rect when their orders differ, so what shares a batch is part of what is drawn).
2. Order. A primitive's `order` is left out of its hash, because it is not stable: it is one more than the deepest primitive painted before it under the same bounds, and an element's border is painted after its children, so one glyph typed into a line can lift the order of the border of every container around it. What `order` decides is the drawing order of primitives that overlap, and that is compared directly: every mark carries its rank in the frame's drawing order, the matched marks are checked to come in the same order in both frames, and when some do not, the longest run that does is kept and every other one (a mover) is compared with all of them: two that swapped are damage where they overlap. A pixel outside all damage is then covered by the same primitives, drawn in the same order, in both frames.
3. Which buffer. The swap chain is flip-sequential with three buffers, so the back buffer holds the frame of three presents ago: it lacks what the two frames before the last one changed. Those rects are copied (`CopySubresourceRegion`) from the buffer of the frame presented last, which is the last of the chain's buffers (`GetBuffer(2)`, read-only). What this frame changed is then painted over that, and presented as dirty (`Present1` with `DXGI_PRESENT_PARAMETERS`). After a whole frame the copy is of the whole buffer, so the frame after it can be painted in part again.
4. Painting. For each rect: the scissor rect is set (a second rasterizer state has the scissor test on), the rect is cleared (`ID3D11DeviceContext1::ClearView`), and the frame's batches are drawn in order, of each only the stretches of primitives whose mark reaches into the rect. A batch of paths that reaches into the rect is drawn whole: its rect of the multisampled texture, a pixel wider, is cleared and drawn, and the texture resolved. When a quad of one fully opaque colour holds the whole rect clear of its border, corners and edge (a pane's background under a line of text), nothing drawn before it shows there: the rect is not cleared, and drawing starts with that quad.
5. Nothing changed: no draw, no present. The same scene handed over again (GPUI presents again for a second after input) is known by its generation and costs nothing; another scene with the same marks costs the comparison.

The whole frame is painted, as before the patch, when the marks can't tell the pixels or there is no last frame to start from:

- no frame presented yet;
- the window resized (which covers a change of scale), the device lost, a frame rendered for an image (`render_to_image`), a draw or present that failed;
- another background appearance (the clear colour);
- an atlas texture rewritten in place (`DirectXAtlas::rewrites`): an image dropped, or a tile added to a kind of texture that has dropped one;
- bounds that are not finite even inside their content mask;
- no `ID3D11DeviceContext1` (then nothing can clear a rect), or no access to the buffer of the last frame;
- damage of 85 % of the window or more (as cheap whole).

A present with dirty rects that Windows refuses is presented whole, and so are the frames after it (they are still painted in part).

### Tests

`cargo test -p gpui-pre-windows --lib damage` from the repository root: an inserted primitive damages only itself (also when it lifts the order of a border around it), a moved one both places, an identical scene nothing, a shadow its reach, a clipped primitive what its mask leaves, two swapped overlapping primitives their overlap; what a buffer lacks is the union over the frames since, and everything while one of them changed everything; rects joining and staying within six; an opaque quad hiding what is under its inside but not at its rounded corners or across its edge, and a translucent one hiding nothing; the stretches of a batch that reach into a rect, without what a cover hides.

`target/vdi/equal.mjs` (not tracked) drives a session through the automation pipe (typing, caret moves, a selection, hover, scrolling an editor and the diff view, the command sheet and a context menu opening and closing, switching tabs, a pane and a window resize) and takes a screenshot after every step; run once with `DOVE_REPAINT=partial` and once with `DOVE_REPAINT=full`, on a graphics card and with `DOVE_GPU=software`, and `node equal.mjs compare` checks each pair byte for byte.

## gpui-pre-windows: frame tap

- `gpui-pre-windows/src/directx_renderer.rs`: `FrameTap` and `set_frame_tap` (re-exported from the crate root). While a tap is set, every frame a window presents is copied from the back buffer just before `Present`/`Present1` into one of two staging textures (`tap_frame`, `tap_copy`), and read back at the next present, when the GPU has long finished it, so a present never waits for the GPU; the tap gets the window's `HWND`, when the frame was presented, its size and top-down BGRA pixels. The last frame before a pause reaches the tap with the next present (the recorder draws one more frame when it stops). Setting a tap bumps a generation, and a window's next `draw` forgets what its buffers hold (`repaint.known = false`) and drops frames copied for an earlier tap, so even a partial-repaint window gives the tap a whole first frame; a lost device drops the staging textures. With no tap set a present reads one atomic. dove's automation `record` (`crates/dove/src/automation/record.rs`) is the only user: `tools/reel` records the website's clips from it.

Marked `// dove patch (frame tap)`.

## gpui-pre-windows: click-through frames

- `gpui-pre-windows/src/platform.rs`: on each vsync, a window with `WS_EX_TRANSPARENT` (`is_click_through`) is sent `WM_GPUI_VSYNC_DRAW` (`post_vsync_draw`: visible and not minimised, at most one in its queue, `TrackedWindow::vsync_draw_posted`) instead of being invalidated with `RedrawWindow`.
- `src/events.rs`: `WM_GPUI_VSYNC_DRAW` (`WM_USER + 8`) clears the flag and draws the window as `WM_PAINT` does (`draw_window`, not forced).
- `src/window.rs`: `WindowsWindowState::vsync_draw_posted`.

Windows gives a `WS_EX_TRANSPARENT` window its `WM_PAINT` only after every window of the same thread under it has painted. The vsync thread invalidates every window on every vsync, so while the main window's frames took longer than a vsync, dove's computer-use outline (layered and transparent, the only way its clicks reach another process's window under it; `HTTRANSPARENT` reaches only windows of the same thread) was starved: it drew a few times a second, and Flock's cursor jumped late with no glide or ripple. A posted message comes before any `WM_PAINT`, so the outline now draws on every vsync the UI thread gets to. In the reel's `computer` scenario the outline presented 28 frames in 13 s before (gaps up to 3 s), and 175 frames in 7 s after, 20–25 ms apart while the cursor glides and ripples (the main window drew 42 frames a second on the same thread). Other windows are invalidated as before.

Marked `// dove patch (click-through frames)`.

## gpui-pre: ui zoom

- `gpui-pre/src/window.rs`: `Window::ui_zoom()` and `Window::set_ui_zoom(zoom, cx)` draw the whole window `zoom` times larger, as a browser's zoom does: the window's scale factor is the display's times the zoom, its viewport and mouse position are the platform's divided by it, and the platform's input positions, and the distance of a pixel scroll (a trackpad's), are divided by it before dispatch (`PlatformInput::unzoomed`), so a trackpad moves the content as far on screen at every zoom. `Window::show_window_menu` and `Window::set_client_inset` multiply back. `gpui-pre/src/platform.rs`: `PlatformInputHandler` gives the IME its bounds in the platform's pixels and reads its points from them; `selected_bounds` too, which `Window::invalidate_character_coordinates` hands to the platform (Linux and Windows place the candidate window with it).
- `gpui-component/gpui-component/src/input/popovers/completion_menu.rs`, `code_action_menu.rs`, `hover_popover.rs`, `menu/context_menu.rs`, `menu/popup_menu.rs`: menus and popovers are sized and flipped against `Window::viewport_size()`, the room the window has in its own pixels, not the platform's `bounds()`.
- `gpui-component/gpui-component/src/window_border.rs`: the resize edges are hit-tested and drawn against `Window::viewport_size()`, the zoomed size the mouse position is in, not the platform's `window_bounds()`.

dove's Text size (the gear popover's stepper, Settings › Appearance, Ctrl + / Ctrl − / Ctrl 0) sets it: every px in dove's UI is written at the design's size, so a whole-window zoom is the one way the size applies to everything at once. Marked `// dove patch (ui zoom)`.

## gpui-base: editor settings (relative line numbers, whitespace in selections)

- `gpui-component/gpui-base/src/input/base/state.rs`: `InputBaseState::relative_line_numbers` and `whitespace_in_selections`, set with `set_relative_line_numbers(bool, cx)` and `set_whitespace_in_selections(bool, cx)` (Settings › Editor: Line numbers Relative; Show spaces and tabs In selections).
- `input/base/element.rs`: `counted_line_number` numbers each line by its distance from the cursor's line (which keeps its own number) while relative numbers are on; `layout_lines` passes the selected ranges to `LineLayout::with_whitespaces_where`, so with whitespace showing only in selections a space or tab gets its mark only inside a non-empty selection. Test: `relative_line_numbers_count_from_the_cursor_line`.
- `input/editor/display_map/text_wrapper.rs`: `LineLayout::with_whitespaces_where(indicators, keep)` marks only the whitespace whose byte offset in the line `keep` accepts; `with_whitespaces` keeps every mark. Marked `// dove patch (editor settings)`.
- `input/base/state.rs`: `padding_right` and `set_padding_right(Option<Pixels>, cx)` add room right of the code (the minimap's) to the editor's paddings in `set_editor_paddings`; `scroll_geometry()` returns the content size and the viewport bounds as last laid out (the minimap scrolls with them). Marked `// dove patch (editor settings)`.

## gpui-component: a theme loaded again replaces its namesake

- `gpui-component/src/theme/registry.rs`: `ThemeRegistry::load_themes_from_str` replaces a theme of the same name instead of keeping the first. dove registers its themes again whenever Settings › Appearance changes the code font, its size or the accent (`theme::apply_look`); the registry's observer then re-applies the active theme from the registry, which put the launch-time fonts back over the new ones (an open editor kept its old code font and size). Marked `// dove patch`.

## gpui-pre: a11y disabled and live regions

- `gpui-pre/src/elements/div.rs`: `StatefulInteractiveElement::aria_disabled(bool)` reports a control that can't be used now as disabled (`Node::set_disabled`), and `aria_live(accesskit::Live)` makes an element a live region whose label a screen reader reads out when it changes (`Node::set_live`); both are fields of `AriaProperties`, written in `Interactivity::write_a11y_info`. dove's disabled buttons say so, and agents' progress is read out to Narrator or NVDA through a polite live region (Settings › Appearance › Read agents' progress). Marked `// dove patch (a11y disabled and live regions)`.

## gpui-pre: a11y of cached views

- `gpui-pre/src/view.rs`, `gpui-pre/src/window/a11y.rs`: a cached view whose prepaint is reused pushed no a11y nodes, so every cached view (each dock panel: the sidebar, the agents panel, the bottom panel's content) dropped out of the tree a screen reader or UI Automation sees until it next notified. While a11y is active, a cached view's prepaint now records what it added to the tree (`A11y::mark`, `A11y::record_since`: its nodes, their bounds, its focusable nodes, its focused node and active descendant), kept in `ViewElementState`. A reused prepaint replays it (`A11y::replay`), working out the focused node again, and hands on the previous frame's action listeners of those nodes, since their paint doesn't run again. Caching stays on: on Windows a11y never turns off once any UI Automation client has asked (gpui-pre-windows wires no deactivation), and many background apps ask. A view recorded while a11y was off prepaints again once. Marked `// dove patch (a11y of cached views)`.
- `gpui-pre/src/window.rs`: the same for what a cached view draws deferred (`DeferredDraw::a11y`, recorded in `prepaint_deferred_draws` and replayed when the deferred draw is reused): a Settings dropdown's options, drawn with `defer_draw` from the Settings page's dock panel, dropped out of the tree on the next frame. Test `a11y_keeps_a_cached_views_deferred_draws`.

## gpui-pre, gpui-base and gpui-component: a11y press

UI Automation (Narrator, NVDA, Windows' own automation) presses a control with the one pattern its state allows: Invoke for a plain button, Expand/Collapse for anything with an expanded state, Select for a tab or list item, Toggle for a checkbox. GPUI answered only Click, so every menu button and tree row was impossible to press, and a button, menu item or link marked selected lost its Invoke without gaining a Select.

- `gpui-pre/src/window.rs`: `Window::handle_a11y_action` clicks the node's centre for `Action::Expand` and `Action::Collapse` too (UI Automation asks only for the state the node isn't in, which a click toggles). Test `a11y_expand_and_collapse_press_a_menu_button`, in a cached view, with test-only `A11y::activate_for_test` and `A11y::last_tree_update` (`window/a11y.rs`, `window/a11y/debug.rs`).
- `gpui-pre/src/elements/div.rs`: `Interactivity::write_a11y_info` advertises `Expand` or `Collapse` next to `Click` on a clickable node with an expanded state, and writes `aria_selected` only for list box options, list items, menu list options, tabs, tree items and grid cells.
- `gpui-component/gpui-base/src/button.rs` and `gpui-component/gpui-component/src/button/button.rs`: `Selectable::open` (called by the popover, menu or dropdown a button triggers) also reports the button expanded or collapsed, so a dropdown's trigger button has Expand/Collapse (`gpui_component::Button` keeps a `popup_trigger` flag; gpui-base's is tested in `accessibility_role_label_and_disabled_action_surface`).

Marked `// dove patch (a11y press)`.

## gpui-pre: a11y transact

- `gpui-pre/src/window.rs`, `gpui-pre/src/window/a11y.rs`: `Window::transact` threw away a failed prepaint's hitboxes, dispatch nodes and layouts but kept the a11y nodes it had pushed, so a list laying its items out again (an autoscroll to keep a focused field in view, as a new file's name field in Files does) pushed the same node ids twice and debug builds panicked ("Duplicate a11y node id"). `transact` now takes an `A11y::mark` and, on failure, `A11y::rollback` drops the nodes, child links, focusable entries and focus it added. Marked `// dove patch (a11y transact)`.

## gpui-pre: a11y duplicates logged

- `gpui-pre/src/window/a11y.rs`, `gpui-pre/src/element.rs`: upstream panics in debug builds when two elements push the same a11y node id in one frame (`debug_assert!` in `A11yNodeBuilder::can_push`), which closed dove (run from debug builds) over an a11y bookkeeping mistake. The second node is now dropped, as a release build does, and `A11yNodeBuilder::report_duplicate` logs one error per id naming both elements (element id, view, source place). Marked `// dove patch (a11y duplicates logged)`.

## gpui-component: completion keys stop at the menu

- `gpui-component/src/input/popovers/completion_menu.rs`, `code_action_menu.rs`: `handle_action` called `cx.propagate()` before handling Enter, Tab, Escape and the arrows, so `Window::dispatch_keystroke` also typed the key's character: accepting a completion with Enter added a newline (two undo steps). A key the open menu takes now stops there. Test: `input/editor.rs` `enter_on_a_completion_inserts_no_newline`. Marked `// dove patch (completion)`.

## gpui-base: add next occurrence

- `gpui-base/src/input/base/state.rs`: `InputBaseState::selection_ranges()`, every cursor's selection (the active one first), for dove's Ctrl D. Marked `// dove patch (add next occurrence)`.

## gpui-base: fold chevrons under a host gutter

- `gpui-base/src/input/base/element.rs` (`layout_fold_icons`), `editor/gutter_geometry.rs`: under a `GutterGeometry` the fold chevrons are drawn (they were skipped): in the room right of the numbers (`number_right`), in the line-number colour, shown while the pointer is on the gutter and always on a folded line; clicking one folds or unfolds. Marked `// dove patch (editor gutter)`.

## gpui-base: typing over a selection

- `gpui-base/src/input/base/state.rs` (`types_over_selection`, `typing_intent`), `base/undo_manager.rs` (`is_adjacent`): a keystroke that replaces the selection (one cursor or several) is typing, and a typing run may start with such a replacement, so the keys typed after it join its undo step and one undo brings the selection back (it took two, the first leaving the first letter). Tests: `test_undo_manager_typing_over_a_selection_is_one_step` (replaces `..._selected_replacement_is_atomic`), `typing_after_typing_over_a_selection_coalesces`. Marked `// dove patch (typing over a selection)`.

## gpui-base: edits from another view of the text

- `gpui-base/src/input/base/state.rs`: `InputBaseState::apply_edits_in_place(edits, window, cx)` applies disjoint byte-range edits as one undo step and keeps every selection where it was in the text around them (`offset_through_edits`: after an edit it moves with the text, inside a replaced range it keeps its distance from the start); it neither focuses nor scrolls the input. `set_cursor_position` and `set_selected_range` focus or scroll it.

dove uses it for a file shown twice (a split): what you type in one view goes into the other without taking the focus there, so the keys keep going where you type (`crates/dove/src/panes/file/disk.rs`, `take_text`). Tests: `edits_in_place_keep_the_caret_and_the_focus`, `offsets_follow_the_edits_around_them`. Marked `// dove patch (synced views)`.

## gpui-base: clickable links in selectable TextViews

- `gpui-base/src/text/inline.rs`: register the `MouseUpEvent` link listener whenever `self.links` is non-empty rather than gating registration on `!is_selection`, so clicking a link right after a prior selection isn't dropped if `MouseUp` arrives before a repaint.
- `gpui-base/src/text/state.rs` (`TextViewState::suppresses_link_click`), `inline.rs`, `inline_object.rs`: suppress link activation on select-all, multi-click selections, and drags beyond 4 px, while allowing normal clicks with 1–4 px of pointer jitter (clearing the micro-selection with `TextSelection::clear`). Test: `crates/dove/src/markdown_links.rs` `selectable_text_view_link_clicks_survive_jitter_and_prior_selection`. Marked `// dove patch (selectable link clicks)`.

## gpui-base: paint-order text selection

- `gpui-component/gpui-base/src/text_selection.rs`: `TextSelectionRegistration::in_paint_order` is public (`pub fn` instead of `pub(crate) fn`).

dove's syntax-highlighted selectable code blocks and chat outputs (`crates/dove/src/kit/selectable.rs`) use it so cross-element drag selection interleaves seamlessly in document order with neighboring `TextView` prose segments. Marked `// dove patch (paint-order text selection)`.

## gpui-base: end text selection on mouse-up capture

- `gpui-component/gpui-base/src/text_selection.rs` (`paint_text_selection`): reset `mouse_down_prepared` and end non-touch-edge selections in the `MouseUpEvent` capture phase instead of bubble. Otherwise clicking any control whose `on_click` calls `cx.stop_propagation()` (such as the composer's "Replying to" dismiss button) swallowed the `MouseUpEvent`, leaving `is_selecting` and `mouse_down_prepared` stuck true so the next drag extended from that button across unrelated text. Test: `kit::selectable::tests::stop_propagating_click_does_not_stick_selection`. Marked `// dove patch (selection mouse-up capture)`.

## gpui-component: direct theme config

- `gpui-component/src/theme/schema.rs` (`ThemeConfigColors`): expose the six base ANSI color fields (`blue`, `cyan`, `green`, `magenta`, `red`, `yellow`, plus `*_light`) as `pub`.
- `gpui-component/src/highlighter/registry.rs` (`ThemeStyle`, `StatusColors`): expose fields as `pub` (and derive `Default` on `ThemeStyle`).

Dove constructs `Rc<ThemeConfig>` directly in Rust from `dove-theme`'s `ThemePalette` (`crates/dove/src/theme.rs`) instead of serializing a JSON theme file and re-parsing it through `ThemeRegistry::load_themes_from_str` on every theme or look change. Marked `// dove patch (direct theme config)`.

## gpui-component: syntax theme scopes and longest dot-prefix fallback

- `gpui-component/src/highlighter/registry.rs` and `wasm_stub.rs` (`SyntaxColors`, `ThemeStyle`, `FontStyle`):
  - Add `SyntaxColors::extra: BTreeMap<String, ThemeStyle>` for arbitrary dotted capture scopes (`function.method`, `function.method.call`, `variable.parameter`, `variable.builtin`, `keyword.control`, `type.builtin`, etc.).
  - Extend `ThemeStyle` with `background_color`, `underline`, `underline_wavy`, and `strikethrough` (and `FontStyle::Oblique`), converting them into `gpui::HighlightStyle`.
  - Change `SyntaxColors::style` to perform longest dot-prefix fallback (`"function.method.call"` -> `"function.method"` -> `"function"`) instead of jumping directly to the first dot segment.

Dove populates `SyntaxColors` directly from `dove_theme::SyntaxTheme` (`crates/dove/src/theme.rs`) so the code editor, hover cards, diffs, markdown code blocks, and minimap all resolve full theme-driven scopes with font style, weight, and decorations. Marked `// dove patch (syntax theme)`.

## gpui-base, gpui-component: vim hooks

Five minimal adapter hooks exposing caret shapes, atomic undo transactions, IME/dead-key input gating, zero-width multi-cursor preservation & curswant helpers, and parser-agnostic syntax text objects for dove's GPUI-free `dove-vim` modal editing engine (#494):

- **Cursor shapes (`#16`)**: `gpui-base/src/input/base/state.rs` adds `CursorShape { Bar, Block, Underline, HollowBlock }` (default `Bar`) with `cursor_shape()` and `set_cursor_shape(shape, cx)` on `InputBaseState` (re-exported in `gpui-base/src/input/mod.rs` and `gpui-component/src/input/mod.rs`). `input/base/element.rs` (`layout_cursors` and cursor painting) measures the grapheme advance under the caret (falling back to `space_width` at EOL/empty lines) to render thin bars, translucent blocks, 2px underlines, and 1px hollow blocks.
- **Public atomic undo groups (`#17`)**: `gpui-base/src/input/base/state.rs` exposes `begin_undo_group`, `commit_undo_group`, `break_undo_coalescing`, `undo_once -> bool`, `redo_once -> bool`, `edit_atomic`, and `apply_edits_atomic` on `InputBaseState`.
- **IME composition safety (`#18`, `#24`)**: `gpui-base/src/input/base/state.rs` exposes `is_composing()`, `set_block_text_input(bool)`, and `block_text_input()`. While `block_text_input` is `true`, `EntityInputHandler::replace_text_in_range` and `replace_and_mark_text_in_range` drop OS text/dead-key input while programmatic edits (`with_edits_allowed`, `silent_replace_text`, `apply_edits_atomic`) still run; when `false` (Insert/Replace), IME composes untouched.
- **Selections, curswant, and inline tokens (`#23`, `#33`)**: `gpui-base/src/input/base/cursor.rs` adds `Selections::merge_overlapping_preserving_empty` so distinct zero-width carets (Visual Block `<C-v>` across consecutive empty lines) do not collapse. `input/base/state.rs` exposes `set_selections(ranges, preserve_zero_width, window, cx)`, `preferred_column()`, `set_preferred_column(Option<usize>)`, `clamp_cursor_for_normal_mode(cx)`, and `inline_token_spans()`.
- **Parser-agnostic syntax text objects (`#34`)**: `gpui-base/src/input/editor/highlighting.rs` adds `SyntaxObjectKind { Function, Class, Argument, Scope }` and `InputHighlighter::syntax_node_range(text, offset, kind, inner)` (default `None`), forwarded by `EditorState::syntax_node_range` (`input/editor/mod.rs`) and implemented over tree-sitter in `gpui-component/src/highlighter/input_adapter.rs` for Rust, C/C++, Go, TypeScript/JavaScript, and Python.

Tested in `crates/dove/src/vim/adapter.rs` (`gpui_editor_adapter_hooks_syntax_objects_ime_and_atomic_chips`). Marked `// dove patch (vim hooks)`.
