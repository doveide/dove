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

struct Entry {
    id: u64,
    window: WindowId,
    kind: Kind,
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
}

impl Drop for Afloat {
    fn drop(&mut self) {
        self.entries.borrow_mut().retain(|entry| entry.id != self.id);
    }
}

/// Something of `kind` opened in `window`. Observers of [`store`] hear of
/// it; its closing (the drop of what this returns) needs no telling.
pub fn enter(kind: Kind, window: &Window, cx: &mut App) -> Afloat {
    store(cx).update(cx, |floating, cx| {
        floating.next += 1;
        let id = floating.next;
        floating.entries.borrow_mut().push(Entry { id, window: window.window_handle().window_id(), kind });
        cx.notify();
        Afloat { id, entries: floating.entries.clone() }
    })
}

/// What is open over the panes of a window.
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

/// What is open over the panes of `window`.
pub fn open(window: &Window, cx: &App) -> Open {
    let kinds = kinds(window, cx);
    Open {
        menu: menu_open(window),
        popover: kinds.iter().any(|kind| kind.is_popover()),
        list: kinds.contains(&Kind::EditorList),
    }
}

/// The kinds entered in `window`, in the order they opened.
pub fn kinds(window: &Window, cx: &App) -> Vec<Kind> {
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

/// A popover hung at `anchor` (window coordinates), kept inside the
/// window, above its pane's content. It takes the pointer: the code under
/// it is not under the pointer. Drawing one takes the [`Afloat`] it
/// entered with.
pub fn layer<P: IntoElement>(_entered: &Afloat, anchor: Point<Pixels>, popover: P) -> impl IntoElement + use<P> {
    deferred(
        anchored()
            .position(anchor)
            .snap_to_window_with_margin(px(8.))
            .child(div().occlude().child(popover)),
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
    use gpui_kit::component::{input::EditorState, menu::PopupMenu};

    use super::*;
    use crate::{
        chrome::{
            hover_card::{HoverCard, HoverCardRequest},
            quick_fix::{QuickFix, QuickFixRequest},
            references::{ReferencesPopover, ReferencesRequest},
            rename::{RenamePopover, RenameRequest},
        },
        lsp::{LspDocument, RenameTarget},
        panes::debug::{condition::ConditionEditor, model::BreakpointField},
    };

    const TEXT: &str = "static BOOL device_write(HANDLE device);\n";

    /// A window on an editor showing [`TEXT`].
    fn window_on_editor(cx: &mut App) -> WindowHandle<EditorState> {
        gpui_kit::init(cx);
        cx.open_window(WindowOptions::default(), |window, cx| {
            cx.new(|cx| EditorState::new(window, cx).default_value(TEXT))
        })
        .expect("the test platform opens windows")
    }

    fn kinds_in(window: WindowHandle<EditorState>, cx: &mut App) -> Vec<Kind> {
        window.update(cx, |_, window, cx| kinds(window, cx)).expect("the window is open")
    }

    /// What `kind` is in the app, opened the way its pane opens it. The
    /// match has no catch-all: a new kind needs its line here.
    fn open_as_the_app_does(kind: Kind, handle: WindowHandle<EditorState>, cx: &mut App) -> AnyEntity {
        let editor = handle.entity(cx).expect("the window is open");
        AnyWindowHandle::from(handle)
            .update(cx, |_, window, cx| match kind {
                Kind::QuickFix => {
                    let request = QuickFixRequest {
                        editor,
                        path: PathBuf::from("src/device.c"),
                        place: "src/device.c".into(),
                        language: "c",
                        doc: None,
                        workspace: WeakEntity::new_invalid(),
                    };
                    cx.new(|cx| QuickFix::new(request, window, cx)).into_any()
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
                    cx.new(|cx| ReferencesPopover::new(request, window, cx)).into_any()
                }
                Kind::Rename => {
                    let rope = editor.read(cx).text().clone();
                    let request = RenameRequest {
                        editor,
                        doc: Rc::new(LspDocument::detached("src/device.c", cx)),
                        rope,
                        target: RenameTarget { range: 12..24, name: "device_write".into() },
                    };
                    cx.new(|cx| RenamePopover::new(request, window, cx)).into_any()
                }
                Kind::BreakpointEditor => {
                    let anchor = point(px(40.), px(60.));
                    let path = PathBuf::from("src/device.c");
                    cx.new(|cx| ConditionEditor::new(path, 1, BreakpointField::Condition, anchor, window, cx)).into_any()
                }
                Kind::EditorList => {
                    // The editor's hover card says when its editor's list
                    // is open: it is what watches that editor.
                    let request = HoverCardRequest {
                        editor: editor.clone(),
                        place: "src/device.c".into(),
                        language: "c",
                        doc: None,
                        workspace: WeakEntity::new_invalid(),
                    };
                    let card = cx.new(|cx| HoverCard::new(request, window, cx));
                    let fix = CodeActionItem {
                        provider_id: "test".into(),
                        action: dove_lsp::lsp_types::CodeAction { title: "Include <windows.h>".into(), ..Default::default() },
                    };
                    editor.update(cx, |editor, cx| editor.present_code_actions(vec![fix], cx));
                    card.into_any()
                }
            })
            .expect("the window is open")
    }

    #[test]
    fn every_kind_is_afloat_while_it_is_open_in_the_app() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(window_on_editor);
        for kind in Kind::ALL {
            assert_eq!(cx.update(|cx| kinds_in(window, cx)), [], "before {kind:?}");
            let opened = cx.update(|cx| open_as_the_app_does(kind, window, cx));
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| kinds_in(window, cx)), [kind]);
            let open = cx.update(|cx| window.update(cx, |_, window, cx| open(window, cx)).expect("the window is open"));
            assert!(open.popover || open.list, "{kind:?}");

            // Closed: its pane lets go of it (and the list closes).
            cx.update(|cx| {
                window
                    .update(cx, |editor, _, cx| editor.dismiss_lsp_overlays(cx))
                    .expect("the window is open")
            });
            cx.update(|_| drop(opened));
            cx.run_until_parked();
        }
        assert_eq!(cx.update(|cx| kinds_in(window, cx)), []);
    }

    #[test]
    fn what_floats_in_one_window_is_not_afloat_in_another() {
        let cx = gpui_test::TestAppContext::single();
        let (here, there) = cx.update(|cx| (window_on_editor(cx), window_on_editor(cx)));
        let list = cx.update(|cx| here.update(cx, |_, window, cx| enter(Kind::References, window, cx)).expect("the window is open"));
        assert_eq!(cx.update(|cx| kinds_in(here, cx)), [Kind::References]);
        assert_eq!(cx.update(|cx| kinds_in(there, cx)), []);
        drop(list);
        assert_eq!(cx.update(|cx| kinds_in(here, cx)), []);
    }

    #[test]
    fn entering_tells_those_who_watch_and_leaving_does_not_need_to() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(window_on_editor);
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
