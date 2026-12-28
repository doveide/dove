//! Text size (the gear popover's stepper, Settings › Appearance › Interface
//! text size, Ctrl + / Ctrl − / Ctrl 0 anywhere): the whole window drawn
//! larger or smaller at once. dove's UI is written at the design's sizes
//! (13pt text), so the size applies as a zoom of every dove window
//! (`Window::set_ui_zoom`, a vendor patch): 14pt draws everything 14/13
//! as large.

use gpui_kit::*;
use serde_json::json;

use crate::{
    actions::{DecreaseTextSize, IncreaseTextSize, ResetTextSize},
    panes::skin::file_window::FileWindow,
    projects::ProjectShell,
    settings::store::{self, Changed, Scope},
    shell::window_chrome,
};

/// The setting (declared on the Appearance page).
pub const SETTING: &str = "appearance.ui_text_size";
/// The design's size: no zoom.
pub const DEFAULT: f32 = 13.;
pub const MIN: f32 = 10.;
pub const MAX: f32 = 20.;

/// The dove windows the size applies to: those showing projects or a file
/// of its own (not the desktop dock or floating cards).
#[derive(Default)]
struct Windows(Vec<AnyWindowHandle>);

impl Global for Windows {}

/// `size` kept within what the stepper offers, in whole points.
fn clamp(size: f32) -> f32 {
    size.round().clamp(MIN, MAX)
}

/// The zoom a text size draws the window at.
pub fn zoom(size: f32) -> f32 {
    clamp(size) / DEFAULT
}

/// The text size in use.
pub fn current(_cx: &App) -> f32 {
    let size: f32 = store::get(SETTING, None);
    if size > 0. { clamp(size) } else { DEFAULT }
}

/// Set the text size (clamped), save it and apply it to every window now.
pub fn set(size: f32, cx: &mut App) {
    let size = clamp(size);
    let value = (size != DEFAULT).then(|| json!(size as i64));
    store::set(SETTING, &Scope::User, value, cx);
    apply_all(cx);
}

/// One point larger (`delta` 1) or smaller (-1).
pub fn step(delta: f32, cx: &mut App) {
    set(current(cx) + delta, cx);
}

/// Every dove window at the size in use. Deferred: a key or a click that
/// changes the size runs while its own window is being updated.
pub fn apply_all(cx: &mut App) {
    cx.defer(|cx| {
        let zoom = zoom(current(cx));
        let open = cx.windows();
        let windows = &mut cx.default_global::<Windows>().0;
        windows.retain(|handle| open.contains(handle));
        for handle in windows.clone() {
            let _ = handle.update(cx, |_, window, cx| apply(window, zoom, cx));
        }
    });
}

/// `window` drawn at `zoom`, macOS's window buttons centred in its top
/// strip at that size.
fn apply(window: &mut Window, zoom: f32, cx: &mut App) {
    window.set_ui_zoom(zoom, cx);
    window_chrome::place_window_buttons(window);
}

/// Each new window whose root is a `V` opens at the size and follows it.
fn follow<V: 'static>(cx: &mut App) {
    cx.observe_new::<V>(|_, window, cx| {
        if let Some(window) = window {
            cx.default_global::<Windows>().0.push(window.window_handle());
            apply(window, zoom(current(cx)), cx);
        }
    })
    .detach();
}

/// Ctrl + / Ctrl − / Ctrl 0 anywhere; each new project or file window opens
/// at the size; a change written anywhere (the settings page, settings.json)
/// applies at once.
pub fn init(cx: &mut App) {
    cx.on_action(|_: &IncreaseTextSize, cx| step(1., cx));
    cx.on_action(|_: &DecreaseTextSize, cx| step(-1., cx));
    cx.on_action(|_: &ResetTextSize, cx| set(DEFAULT, cx));
    follow::<ProjectShell>(cx);
    follow::<FileWindow>(cx);
    cx.observe_global::<Changed>(apply_all).detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;
    use std::{cell::RefCell, ops::Range, rc::Rc};

    use gpui_test::VisualTestContext;

    #[test]
    fn the_size_stays_in_whole_points_between_the_ends() {
        assert_eq!(clamp(13.4), 13.);
        assert_eq!(clamp(25.), MAX);
        assert_eq!(clamp(2.), MIN);
        assert_eq!(zoom(13.), 1.);
        assert_eq!(zoom(26.), MAX / DEFAULT);
        assert!((zoom(14.) - 14. / 13.).abs() < 1e-6);
    }

    /// What [`Probe`] saw: the last press on its square and the last scroll.
    #[derive(Default)]
    struct Seen {
        press: Option<Point<Pixels>>,
        scroll: Option<ScrollDelta>,
    }

    /// A window's content: a 50px square 100px from the top left that
    /// notes presses, in a view that notes scrolls.
    struct Probe(Rc<RefCell<Seen>>);

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (press, scroll) = (self.0.clone(), self.0.clone());
            div().id("probe").size_full().on_scroll(move |event, _, _| scroll.borrow_mut().scroll = Some(event.delta)).child(
                div()
                    .absolute()
                    .left(px(100.))
                    .top(px(100.))
                    .size(px(50.))
                    .on_mouse_down(MouseButton::Left, move |event, _, _| press.borrow_mut().press = Some(event.position)),
            )
        }
    }

    /// A window drawn at text size 19.5 (zoom 1.5) showing a [`Probe`].
    fn zoomed_probe() -> (VisualTestContext, Rc<RefCell<Seen>>) {
        let cx = gpui_test::TestAppContext::single();
        let seen = Rc::new(RefCell::new(Seen::default()));
        let window = cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                window.set_ui_zoom(1.5, cx);
                cx.new(|_| Probe(seen.clone()))
            })
            .expect("the test platform opens windows")
        });
        let mut cx = VisualTestContext::from_window(window.into(), &cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        (cx, seen)
    }

    #[test]
    fn a_click_lands_on_what_is_drawn_under_it_at_a_larger_size() {
        let (mut cx, seen) = zoomed_probe();
        // 180 platform pixels is 120 of the window's: inside the square,
        // drawn from 150 to 225 on screen.
        cx.simulate_click(point(px(180.), px(180.)), Modifiers::default());
        assert_eq!(seen.borrow().press, Some(point(px(120.), px(120.))));
    }

    #[test]
    fn a_trackpad_scroll_moves_the_content_as_far_as_the_fingers_at_a_larger_size() {
        let (mut cx, seen) = zoomed_probe();
        cx.simulate_event(ScrollEvent {
            position: point(px(30.), px(30.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-30.))),
            ..Default::default()
        });
        // 20 of the window's pixels, drawn 30 tall.
        assert!(matches!(seen.borrow().scroll, Some(ScrollDelta::Pixels(delta)) if delta == point(px(0.), px(-20.))));
        // A wheel's lines stay lines: a line is drawn larger too.
        cx.simulate_event(ScrollEvent {
            position: point(px(30.), px(30.)),
            delta: ScrollDelta::Lines(point(0., -3.)),
            ..Default::default()
        });
        assert!(matches!(seen.borrow().scroll, Some(ScrollDelta::Lines(delta)) if delta == point(0., -3.)));
    }

    /// An input whose caret, at offset 4, is drawn at (100, 40) in the
    /// window's pixels.
    struct Caret;

    impl InputHandler for Caret {
        fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
            Some(UTF16Selection { range: 4..4, reversed: false })
        }
        fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
            None
        }
        fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App) -> Option<String> {
            None
        }
        fn replace_text_in_range(&mut self, _: Option<Range<usize>>, _: &str, _: &mut Window, _: &mut App) {}
        fn replace_and_mark_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            _: &str,
            _: Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) {
        }
        fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
        fn bounds_for_range(&mut self, range: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
            (range == (4..4)).then(|| Bounds::new(point(px(100.), px(40.)), size(px(2.), px(20.))))
        }
        fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
            None
        }
    }

    #[test]
    fn the_input_method_window_opens_at_the_caret_at_a_larger_size() {
        let (mut cx, _) = zoomed_probe();
        // What `Window::invalidate_character_coordinates` hands the
        // platform (Linux and Windows place the candidate window with it):
        // the platform's pixels, where the caret is drawn.
        let bounds = cx.update(|window, cx| {
            let mut handler = PlatformInputHandler::new(window.to_async(cx), Box::new(Caret));
            handler.selected_bounds(window, cx)
        });
        assert_eq!(bounds, Some(Bounds::new(point(px(150.), px(60.)), size(px(3.), px(30.)))));
    }
}
