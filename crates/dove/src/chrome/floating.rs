//! What floats over a window's panes, as one question: [`open`].
//!
//! A popover a pane opens over its own text (the references list, quick
//! fixes, rename, the breakpoint editor) and an editor's own list
//! (completion, code actions) each [`enter`] here when they open and hold
//! the [`Afloat`] they get until they go. A popover is drawn with
//! [`layer`], which asks for that [`Afloat`]: one that is drawn is entered.
//! Menus are found by the focus they take. What must keep out of their
//! way, the editor's hover card, asks here instead of knowing each of
//! them, and so sees the popovers of the pane beside its own as well: a
//! list hangs under its symbol wherever in the window that puts it.
//!
//! The answer is what is on screen. A list left open in a tab that is no
//! longer in front, or in a view that is not shown, is still entered and
//! covers nothing: it counts while the window draws its [`mark`] and not
//! otherwise.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::*;

/// A kind of thing that floats over the panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The quick-fix popover under a squiggle.
    QuickFix,
    /// The references list (also implementations and type definitions).
    References,
    /// The rename input under a symbol.
    Rename,
    /// The breakpoint editor: condition, hit count, log message.
    BreakpointEditor,
    /// An editor's completion or code-action list.
    EditorList,
}

impl Kind {
    /// Every kind, for the tests that go through them.
    #[cfg(test)]
    pub const ALL: [Kind; 5] = [
        Kind::QuickFix,
        Kind::References,
        Kind::Rename,
        Kind::BreakpointEditor,
        Kind::EditorList,
    ];

    /// A popover with its own focus and keys; an editor's list is not one.
    fn is_popover(self) -> bool {
        self != Kind::EditorList
    }
}

/// Two focus handles nobody focuses, one drawn inside the other: both
/// are in the frame the window last drew exactly while their [`mark`] is
/// on screen (GPUI keeps what a frame drew by its focus handles, for a
/// pane it draws again from its cache too).
#[derive(Clone)]
struct Marker {
    outer: FocusHandle,
    inner: FocusHandle,
}

struct Entry {
    id: u64,
    window: WindowId,
    kind: Kind,
    marker: Marker,
    /// The frames the window had drawn when this entered.
    entered: u64,
}

impl Entry {
    /// Whether the window shows it. Until the frame after its entering is
    /// drawn it is taken to be on its way to the screen: it opened a
    /// moment ago and nothing has been drawn since.
    fn on_screen(&self, window: &Window) -> bool {
        window.frames_drawn() <= self.entered + 1 || self.marker.outer.contains(&self.marker.inner, window)
    }
}

type Entries = Rc<RefCell<Vec<Entry>>>;

/// Everything afloat, in every window. Observe it to hear of one opening.
pub struct Floating {
    entries: Entries,
    next: u64,
}

struct FloatingGlobal(Entity<Floating>);

impl Global for FloatingGlobal {}

/// The app's [`Floating`], made on first use.
pub fn store(cx: &mut App) -> Entity<Floating> {
    if let Some(global) = cx.try_global::<FloatingGlobal>() {
        return global.0.clone();
    }
    let store = cx.new(|_| Floating { entries: Rc::default(), next: 0 });
    cx.set_global(FloatingGlobal(store.clone()));
    store
}

/// Held by what floats while it is open: dropping it is leaving.
pub struct Afloat {
    id: u64,
    entries: Entries,
    marker: Marker,
}

impl Drop for Afloat {
    fn drop(&mut self) {
        self.entries.borrow_mut().retain(|entry| entry.id != self.id);
    }
}

/// Something of `kind` opened in `window`. Observers of [`store`] hear of
/// it; its closing (the drop of what this returns) needs no telling.
pub fn enter(kind: Kind, window: &Window, cx: &mut App) -> Afloat {
    let marker = Marker { outer: cx.focus_handle(), inner: cx.focus_handle() };
    store(cx).update(cx, |floating, cx| {
        floating.next += 1;
        let id = floating.next;
        floating.entries.borrow_mut().push(Entry {
            id,
            window: window.window_handle().window_id(),
            kind,
            marker: marker.clone(),
            entered: window.frames_drawn(),
        });
        cx.notify();
        Afloat { id, entries: floating.entries.clone(), marker }
    })
}

/// What is open over the panes of a window, on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Open {
    /// A menu: the right-click menu, a dropdown.
    pub menu: bool,
    /// A popover of any pane: the references list, quick fixes, rename,
    /// the breakpoint editor.
    pub popover: bool,
    /// The completion or code-action list of any editor.
    pub list: bool,
}

/// What is open over the panes of `window` and on screen.
pub fn open(window: &Window, cx: &App) -> Open {
    let mut open = Open { menu: menu_open(window), popover: false, list: false };
    let Some(global) = cx.try_global::<FloatingGlobal>() else {
        return open;
    };
    let id = window.window_handle().window_id();
    for entry in global.0.read(cx).entries.borrow().iter().filter(|entry| entry.window == id && entry.on_screen(window)) {
        if entry.kind.is_popover() {
            open.popover = true;
        } else {
            open.list = true;
        }
    }
    open
}

/// The kinds entered in `window`, on screen or not, in the order they
/// opened.
#[cfg(test)]
pub fn entered(window: &Window, cx: &App) -> Vec<Kind> {
    let Some(global) = cx.try_global::<FloatingGlobal>() else {
        return Vec::new();
    };
    let id = window.window_handle().window_id();
    let floating = global.0.read(cx);
    floating.entries.borrow().iter().filter(|entry| entry.window == id).map(|entry| entry.kind).collect()
}

/// Whether a menu is open in `window`: gpui-component's `PopupMenu` (the
/// right-click menu, a dropdown) has the focus while it is, under this key
/// context.
pub fn menu_open(window: &Window) -> bool {
    window.context_stack().iter().any(|context| context.contains("PopupMenu"))
}

/// What says that `afloat` is on screen: drawn with it (by [`layer`] for
/// a popover, by an editor's card for the editor's list), it takes no
/// room and no pointer.
pub fn mark(afloat: &Afloat) -> impl IntoElement + use<> {
    div()
        .absolute()
        .size_0()
        .track_focus(&afloat.marker.outer)
        .child(div().size_0().track_focus(&afloat.marker.inner))
}

/// A popover hung at `anchor` (window coordinates), kept inside the
/// window, above its pane's content. It takes the pointer: the code under
/// it is not under the pointer. Drawing one takes the [`Afloat`] it
/// entered with, and is what puts it on screen for [`open`].
pub fn layer<P: IntoElement>(entered: &Afloat, anchor: Point<Pixels>, popover: P) -> impl IntoElement + use<P> {
    deferred(
        anchored()
            .position(anchor)
            .snap_to_window_with_margin(px(8.))
            .child(div().occlude().child(mark(entered)).child(popover)),
    )
    .with_priority(1)
}

#[cfg(test)]
mod tests {
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use core::prelude::v1::test;
    use std::path::PathBuf;

    use gpui_kit::base::input::CodeActionItem;
    use gpui_kit::component::{
        input::{Editor, EditorState},
        menu::PopupMenu,
    };

    use super::*;
    use crate::{
        chrome::{
            hover_card::{HoverCard, HoverCardRequest},
            quick_fix::{self, QuickFix, QuickFixRequest},
            references::{self, ReferencesPopover, ReferencesRequest},
            rename::{self, RenamePopover, RenameRequest},
        },
        lsp::{LspDocument, RenameTarget},
        panes::debug::{
            condition::{self, ConditionEditor},
            model::BreakpointField,
        },
    };

    const TEXT: &str = "static BOOL device_write(HANDLE device);\n";

    /// Draws what is afloat, as its pane does.
    type Drawn = Box<dyn Fn(&App) -> AnyElement>;

    /// A file pane: its editor, the editor's card, and the popover it has
    /// open. `in_front` is whether its tab is the one shown.
    struct Pane {
        editor: Entity<EditorState>,
        card: Entity<HoverCard>,
        popover: Option<Drawn>,
        in_front: bool,
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if !self.in_front {
                return div().size_full();
            }
            div()
                .size_full()
                .child(Editor::new(&self.editor).h_full())
                .child(self.card.clone())
                .children(self.popover.as_ref().map(|draw| draw(cx)))
        }
    }

    /// A window on one [`Pane`] showing [`TEXT`].
    fn window_on_a_pane(cx: &mut App) -> WindowHandle<Pane> {
        gpui_kit::init(cx);
        crate::theme::init(crate::theme::ThemeId::ALL[0], Default::default(), cx);
        cx.open_window(WindowOptions::default(), |window, cx| {
            let editor = cx.new(|cx| EditorState::new(window, cx).default_value(TEXT));
            let request = HoverCardRequest {
                editor: editor.clone(),
                place: "src/device.c".into(),
                language: "c",
                doc: None,
                workspace: WeakEntity::new_invalid(),
            };
            let card = cx.new(|cx| HoverCard::new(request, window, cx));
            cx.new(|_| Pane { editor, card, popover: None, in_front: true })
        })
        .expect("the test platform opens windows")
    }

    fn entered_in(window: WindowHandle<Pane>, cx: &mut App) -> Vec<Kind> {
        window.update(cx, |_, window, cx| entered(window, cx)).expect("the window is open")
    }

    /// Draw `frames` frames and say what is open on screen after them.
    fn open_after(frames: usize, window: WindowHandle<Pane>, cx: &mut App) -> Open {
        AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                for _ in 0..frames {
                    window.refresh();
                    window.draw(cx).clear(cx);
                }
                open(window, cx)
            })
            .expect("the window is open")
    }

    /// Open what `kind` is in the app, the way its pane opens it, and hand
    /// the pane how it draws it. The match has no catch-all: a new kind
    /// needs its line here.
    fn open_as_the_app_does(kind: Kind, handle: WindowHandle<Pane>, cx: &mut App) {
        handle
            .update(cx, |pane, window, cx| {
                let editor = pane.editor.clone();
                pane.popover = match kind {
                    Kind::QuickFix => {
                        let request = QuickFixRequest {
                            editor,
                            path: PathBuf::from("src/device.c"),
                            place: "src/device.c".into(),
                            language: "c",
                            doc: None,
                            workspace: WeakEntity::new_invalid(),
                        };
                        let popover = cx.new(|cx| QuickFix::new(request, window, cx));
                        Some(Box::new(move |cx: &App| quick_fix::overlay(&popover, cx).into_any_element()) as Drawn)
                    }
                    Kind::References => {
                        let request = ReferencesRequest {
                            editor,
                            title: "References",
                            empty: "No references found",
                            places: Task::ready(Ok(Vec::new())),
                            offset: 12,
                            root: PathBuf::from("."),
                            workspace: WeakEntity::new_invalid(),
                        };
                        let popover = cx.new(|cx| ReferencesPopover::new(request, window, cx));
                        Some(Box::new(move |cx: &App| references::overlay(&popover, cx).into_any_element()) as Drawn)
                    }
                    Kind::Rename => {
                        let rope = editor.read(cx).text().clone();
                        let request = RenameRequest {
                            editor,
                            doc: Rc::new(LspDocument::detached("src/device.c", cx)),
                            rope,
                            target: RenameTarget { range: 12..24, name: "device_write".into() },
                        };
                        let popover = cx.new(|cx| RenamePopover::new(request, window, cx));
                        Some(Box::new(move |cx: &App| rename::overlay(&popover, cx).into_any_element()) as Drawn)
                    }
                    Kind::BreakpointEditor => {
                        let anchor = point(px(40.), px(60.));
                        let path = PathBuf::from("src/device.c");
                        let popover = cx.new(|cx| ConditionEditor::new(path, 1, BreakpointField::Condition, anchor, window, cx));
                        Some(Box::new(move |cx: &App| condition::overlay(&popover, cx).into_any_element()) as Drawn)
                    }
                    Kind::EditorList => {
                        // The editor draws its list itself; its card, which
                        // watches the editor, says when one is open.
                        let fix = CodeActionItem {
                            provider_id: "test".into(),
                            action: dove_lsp::lsp_types::CodeAction { title: "Include <windows.h>".into(), ..Default::default() },
                        };
                        editor.update(cx, |editor, cx| editor.present_code_actions(vec![fix], cx));
                        None
                    }
                };
                cx.notify();
            })
            .expect("the window is open");
    }

    fn close(handle: WindowHandle<Pane>, cx: &mut App) {
        handle
            .update(cx, |pane, _, cx| {
                pane.popover = None;
                pane.editor.update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
                cx.notify();
            })
            .expect("the window is open");
    }

    fn bring_in_front(in_front: bool, handle: WindowHandle<Pane>, cx: &mut App) {
        handle
            .update(cx, |pane, _, cx| {
                pane.in_front = in_front;
                cx.notify();
            })
            .expect("the window is open");
    }

    #[test]
    fn every_kind_is_afloat_while_it_is_open_and_on_screen() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(window_on_a_pane);
        cx.update(|cx| open_after(2, window, cx));
        for kind in Kind::ALL {
            assert_eq!(cx.update(|cx| entered_in(window, cx)), [], "before {kind:?}");
            cx.update(|cx| open_as_the_app_does(kind, window, cx));
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| entered_in(window, cx)), [kind]);
            let held = |open: Open| if kind == Kind::EditorList { open.list } else { open.popover };
            // At once, before anything is drawn, and for as long as it is
            // drawn.
            assert!(held(cx.update(|cx| open_after(0, window, cx))), "{kind:?}, just opened");
            assert!(held(cx.update(|cx| open_after(1, window, cx))), "{kind:?}, first frame");
            assert!(held(cx.update(|cx| open_after(3, window, cx))), "{kind:?}, drawn");

            // Its tab is no longer the one in front (another file opened
            // over it, the Git view is shown): still open, and covering
            // nothing.
            cx.update(|cx| bring_in_front(false, window, cx));
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| open_after(2, window, cx)), Open::default(), "{kind:?}, not on screen");
            assert_eq!(cx.update(|cx| entered_in(window, cx)), [kind]);

            // Back in front, it is in the way again.
            cx.update(|cx| bring_in_front(true, window, cx));
            cx.run_until_parked();
            assert!(held(cx.update(|cx| open_after(2, window, cx))), "{kind:?}, in front again");

            cx.update(|cx| close(window, cx));
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| open_after(1, window, cx)), Open::default(), "{kind:?}, closed");
        }
        assert_eq!(cx.update(|cx| entered_in(window, cx)), []);
    }

    #[test]
    fn what_opened_out_of_sight_is_not_in_the_way_for_long() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(window_on_a_pane);
        cx.update(|cx| bring_in_front(false, window, cx));
        cx.update(|cx| open_after(2, window, cx));
        // The server's answer came after the tab was left: the list opens
        // where nobody sees it.
        cx.update(|cx| open_as_the_app_does(Kind::References, window, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| open_after(0, window, cx)).popover, "it may be on its way to the screen");
        assert_eq!(cx.update(|cx| open_after(2, window, cx)), Open::default());
        assert_eq!(cx.update(|cx| entered_in(window, cx)), [Kind::References]);
    }

    #[test]
    fn what_floats_in_one_window_is_not_afloat_in_another() {
        let cx = gpui_test::TestAppContext::single();
        let (here, there) = cx.update(|cx| (window_on_a_pane(cx), window_on_a_pane(cx)));
        let list = cx.update(|cx| here.update(cx, |_, window, cx| enter(Kind::References, window, cx)).expect("the window is open"));
        assert_eq!(cx.update(|cx| entered_in(here, cx)), [Kind::References]);
        assert!(cx.update(|cx| open_after(0, here, cx)).popover);
        assert_eq!(cx.update(|cx| entered_in(there, cx)), []);
        assert_eq!(cx.update(|cx| open_after(0, there, cx)), Open::default());
        drop(list);
        assert_eq!(cx.update(|cx| entered_in(here, cx)), []);
    }

    #[test]
    fn entering_tells_those_who_watch_and_leaving_does_not_need_to() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(window_on_a_pane);
        let heard = Rc::new(std::cell::Cell::new(0));
        let _watch = cx.update(|cx| {
            let heard = heard.clone();
            let store = store(cx);
            cx.observe(&store, move |_, _| heard.set(heard.get() + 1))
        });
        let rename = cx.update(|cx| window.update(cx, |_, window, cx| enter(Kind::Rename, window, cx)).expect("the window is open"));
        cx.run_until_parked();
        assert_eq!(heard.get(), 1);
        drop(rename);
        cx.run_until_parked();
        assert_eq!(heard.get(), 1);
    }

    /// A view that shows a menu, as a pane's right-click does.
    struct WithMenu {
        menu: Entity<PopupMenu>,
    }

    impl Render for WithMenu {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.menu.clone())
        }
    }

    #[test]
    fn a_menu_is_found_by_the_focus_it_takes() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let menu = PopupMenu::build(window, cx, |menu, _, _| menu.label("Go to definition"));
                cx.new(|_| WithMenu { menu })
            })
            .expect("the test platform opens windows")
        });
        let drawn = |cx: &mut App| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    menu_open(window)
                })
                .expect("the window is open")
        };
        assert!(!cx.update(drawn), "no menu has the focus yet");
        cx.update(|cx| {
            window
                .update(cx, |view, window, cx| view.menu.focus_handle(cx).focus(window, cx))
                .expect("the window is open")
        });
        assert!(cx.update(drawn));
    }
}
