use std::{rc::Rc, time::Duration};

use gpui::{
    Action, App, AppContext, Context, DismissEvent, Empty, Entity, EventEmitter, FontWeight,
    HighlightStyle, Hsla, InteractiveElement as _, IntoElement, ParentElement, Render, RenderOnce,
    ScrollStrategy, SharedString, Styled, StyledText,
    Subscription, Task, WeakEntity, Window, deferred, div, prelude::FluentBuilder, px,
};
use gpui_base::TestSupportExt as _;
use gpui_base::input::CompletionMatch;
use lsp_types::CompletionItem;

use super::completion_rows::{
    KindGroup, documentation_parts, is_deprecated, kind_word, retained_highlight_ranges,
    row_description, row_kind_style, row_text_len, stepped_index,
};

// dove patch (completion look): the menu of "Typing: completions and AI
// suggestion": 12 rows of 24px with a 1px gap, in a 5px inset.
const VISIBLE_ROWS: usize = 12;
const ROW_HEIGHT: gpui::Pixels = px(24.);
const ROW_GAP: gpui::Pixels = px(1.);
const MAX_MENU_HEIGHT: gpui::Pixels = px(VISIBLE_ROWS as f32 * 25.);
/// How long the highlight rests on an item before it is resolved, so moving
/// through the list does not send a request per row.
const RESOLVE_DELAY: Duration = Duration::from_millis(100);

/// dove patch (completion look): how the menu is drawn, set by the app as a
/// global; without one it follows the theme.
#[derive(Clone)]
pub struct CompletionLook {
    pub background: Hsla,
    pub border: Hsla,
    pub shadow: Vec<gpui::BoxShadow>,
    pub radius: gpui::Pixels,
    pub width: gpui::Pixels,
    /// The highlighted row's fill.
    pub selected: Hsla,
    pub label: Hsla,
    /// The right-hand signature or type.
    pub detail: Hsla,
    /// The kind word's colour for methods and functions, types, values
    /// and fields, and the rest.
    pub callable: Hsla,
    pub type_: Hsla,
    pub value: Hsla,
    pub other: Hsla,
    /// The highlighted item's documentation, under the rows.
    pub doc_background: Hsla,
    pub doc_text: Hsla,
    pub ui_font: SharedString,
    /// Where the menu sits from the caret's point (just under the caret,
    /// 4px left of it), as margins: 14378 puts it 62.5px further left and
    /// 4.5px higher.
    pub nudge: gpui::Point<gpui::Pixels>,
}

impl gpui::Global for CompletionLook {}

impl CompletionLook {
    fn of(cx: &App) -> Self {
        if let Some(look) = cx.try_global::<Self>() {
            return look.clone();
        }
        let theme = cx.theme();
        Self {
            background: theme.popover,
            border: theme.border,
            shadow: Vec::new(),
            radius: theme.radius,
            width: px(400.),
            selected: theme.tokens.accent.color,
            label: theme.popover_foreground,
            detail: theme.muted_foreground,
            callable: theme.magenta,
            type_: theme.yellow,
            value: theme.blue,
            other: theme.muted_foreground,
            doc_background: theme.muted,
            doc_text: theme.muted_foreground,
            ui_font: theme.font_family.clone(),
            nudge: gpui::Point::default(),
        }
    }

    fn kind_color(&self, group: KindGroup) -> Hsla {
        match group {
            KindGroup::Callable => self.callable,
            KindGroup::Value => self.value,
            KindGroup::Type => self.type_,
            KindGroup::Other => self.other,
        }
    }
}

use crate::{
    ActiveTheme, IndexPath, Selectable, h_flex,
    input::{
        self, EditorState,
        popovers::{CaretAnchoredPopup, editor_popover, render_markdown},
    },
    list::{List, ListDelegate, ListEvent, ListState},
    menu::MenuItemElement,
};

struct ContextMenuDelegate {
    menu: Entity<CompletionMenu>,
    editor: WeakEntity<EditorState>,
    items: Vec<CompletionMatch>,
    selected_ix: usize,
    /// Reports the highlighted row to the editor, then resolves it after
    /// [`RESOLVE_DELAY`]. Replaced, and so cancelled, by the next move.
    selection_task: Task<()>,
}

impl ContextMenuDelegate {
    fn selected_item(&self) -> Option<&Rc<CompletionItem>> {
        self.items.get(self.selected_ix).map(|m| &m.item)
    }
}

#[derive(IntoElement)]
struct CompletionMenuItem {
    ix: usize,
    entry: CompletionMatch,
    selected: bool,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
}

impl Selectable for CompletionMenuItem {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for CompletionMenuItem {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let look = CompletionLook::of(cx);
        let item = self.entry.item;
        let deprecated = is_deprecated(&item);
        let highlights = retained_highlight_ranges(&item.label, self.entry.highlights)
            .into_iter()
            .map(|range| {
                (
                    range,
                    HighlightStyle {
                        font_weight: Some(FontWeight::BOLD),
                        ..Default::default()
                    },
                )
            })
            .collect::<Vec<_>>();
        let (_, group) = row_kind_style(item.kind);
        let label_detail = item
            .label_details
            .as_ref()
            .and_then(|details| details.detail.clone());
        let description = row_description(&item).cloned();

        MenuItemElement::new(self.ix)
            .bare()
            .aria_label(item.label.clone())
            .selected(self.selected)
            .when_some(self.on_hover, |this, on_hover| this.on_hover(on_hover))
            .h(ROW_HEIGHT)
            .mb(ROW_GAP)
            .py_0()
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(5.))
            .when(self.selected, |this| this.bg(look.selected))
            .text_size(px(12.))
            .text_color(look.label)
            .child(
                div()
                    .flex_none()
                    .w(px(40.))
                    .text_size(px(10.5))
                    .text_color(look.kind_color(group))
                    .child(kind_word(item.kind)),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .when(deprecated, |this| this.line_through())
                            .child(StyledText::new(item.label.clone()).with_highlights(highlights)),
                    )
                    .when_some(label_detail, |this, detail| {
                        this.child(div().text_color(look.detail).child(detail))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_right()
                    .text_color(look.detail)
                    .truncate()
                    .children(description),
            )
    }
}

impl EventEmitter<DismissEvent> for ContextMenuDelegate {}

impl ListDelegate for ContextMenuDelegate {
    type Item = CompletionMenuItem;

    fn items_count(&self, _: usize, _: &gpui::App) -> usize {
        self.items.len()
    }

    fn render_item(
        &mut self,
        ix: crate::IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let entry = self.items.get(ix.row)?.clone();
        // The pointer moves the highlight, without scrolling.
        let on_hover = cx.listener(move |list, hovered: &bool, window, cx| {
            if *hovered && list.selected_index() != Some(ix) {
                list.set_selected_index(Some(ix), window, cx);
            }
        });
        Some(CompletionMenuItem {
            ix: ix.row,
            entry,
            selected: false,
            on_hover: Some(Box::new(on_hover)),
        })
    }

    fn set_selected_index(
        &mut self,
        ix: Option<crate::IndexPath>,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected_ix = ix.map(|i| i.row).unwrap_or(0);
        let ix = self.selected_ix;
        let editor = self.editor.clone();
        // Never touch the editor synchronously: key handling reaches the menu
        // from inside the editor's own update.
        self.selection_task = cx.spawn_in(window, async move |_, cx| {
            if editor
                .update(cx, |editor, cx| editor.set_completion_selection(ix, cx))
                .is_err()
            {
                return;
            }
            cx.background_executor().timer(RESOLVE_DELAY).await;
            let _ = editor.update_in(cx, |editor, window, cx| {
                editor.resolve_completion_at(ix, window, cx)
            });
        });
        cx.notify();
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let Some(item) = self.selected_item().cloned() else {
            return;
        };

        self.menu.update(cx, |this, cx| {
            this.select_item(&item, window, cx);
        });
    }
}

/// A context menu for code completions and code actions.
pub struct CompletionMenu {
    offset: usize,
    editor: WeakEntity<EditorState>,
    list: Entity<ListState<ContextMenuDelegate>>,
    open: bool,

    /// The offset of the first character that triggered the completion.
    pub(crate) trigger_start_offset: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl CompletionMenu {
    /// Creates a new `CompletionMenu` with the given offset and completion items.
    ///
    /// NOTE: This element should not call from EditorState::new, unless that will stack overflow.
    pub(crate) fn new(
        editor: Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let view = cx.entity();
            let menu = ContextMenuDelegate {
                menu: view,
                editor: editor.downgrade(),
                items: vec![],
                selected_ix: 0,
                selection_task: Task::ready(()),
            };

            let list = cx.new(|cx| ListState::new(menu, window, cx));

            let _subscriptions =
                vec![
                    cx.subscribe(&list, |this: &mut Self, _, ev: &ListEvent, cx| {
                        match ev {
                            ListEvent::Confirm(_) => {
                                this.dismiss(cx);
                            }
                            _ => {}
                        }
                        cx.notify();
                    }),
                ];

            Self {
                offset: 0,
                editor: editor.downgrade(),
                list,
                open: false,
                trigger_start_offset: None,
                _subscriptions,
            }
        })
    }

    fn select_item(&mut self, item: &CompletionItem, window: &mut Window, cx: &mut Context<Self>) {
        let item = item.clone();
        let range = self.trigger_start_offset.unwrap_or(self.offset)..self.offset;

        let editor = self.editor.clone();

        cx.spawn_in(window, async move |_, cx| {
            editor.update_in(cx, |editor, window, cx| {
                editor.insert_completion(&item, range, window, cx);
            })
        })
        .detach();

        self.dismiss(cx);
    }

    pub(crate) fn handle_action(
        &mut self,
        action: Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open {
            return false;
        }

        // dove patch (completion): a key the open menu takes stops here. It
        // used to propagate, so `Window::dispatch_keystroke` also typed the
        // key's character: accepting with Enter added a newline.
        // dove patch (completion): Tab (`IndentInline`) accepts like Enter.
        if input::Enter::is_primary(&*action) || action.partial_eq(&input::IndentInline) {
            self.on_action_enter(window, cx);
        } else if action.partial_eq(&input::Escape) {
            self.on_action_escape(window, cx);
        } else if action.partial_eq(&input::MoveUp) {
            self.move_selection(-1, true, window, cx);
        } else if action.partial_eq(&input::MoveDown) {
            self.move_selection(1, true, window, cx);
        } else if action.partial_eq(&input::MovePageUp) {
            self.move_selection(-(VISIBLE_ROWS as isize), false, window, cx);
        } else if action.partial_eq(&input::MovePageDown) {
            self.move_selection(VISIBLE_ROWS as isize, false, window, cx);
        } else {
            return false;
        }

        true
    }

    fn on_action_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.list.read(cx).delegate().selected_item().cloned() else {
            return;
        };
        self.select_item(&item, window, cx);
    }

    fn on_action_escape(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(cx);
    }

    /// Move the highlight by `step` rows: wrapping for single steps, clamped
    /// for pages, as VS Code does.
    fn move_selection(
        &mut self,
        step: isize,
        wrap: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list.update(cx, |list, cx| {
            let delegate = list.delegate();
            let target = stepped_index(delegate.selected_ix, delegate.items.len(), step, wrap);
            if let Some(target) = target {
                select_and_reveal(list, target, window, cx);
            }
        });
    }

    /// Synchronize a hidden editor menu without dismissing a newer response.
    pub(crate) fn hide(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.trigger_start_offset = None;
        self.list.update(cx, |list, _| {
            list.delegate_mut().selection_task = Task::ready(());
        });
        cx.notify();
    }

    /// Dismiss the menu in response to a user action.
    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.hide(cx);
        let editor = self.editor.clone();
        cx.spawn(async move |_, cx| {
            let _ = editor.update(cx, |editor, cx| editor.dismiss_completion_overlay(cx));
        })
        .detach();
    }

    /// Sets the trigger start offset if it is not already set.
    pub(crate) fn update_trigger_start(&mut self, start_offset: usize) {
        if self.trigger_start_offset.is_none() {
            self.trigger_start_offset = Some(start_offset);
        }
    }

    /// Mirror the editor's filtered, ranked items, highlighting `selected`.
    pub(crate) fn show(
        &mut self,
        offset: usize,
        items: Vec<CompletionMatch>,
        selected: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.offset = offset;
        self.open = true;
        self.list.update(cx, |this, cx| {
            let longest_ix = items
                .iter()
                .enumerate()
                .max_by_key(|(_, entry)| row_text_len(&entry.item))
                .map(|(ix, _)| ix)
                .unwrap_or(0);
            let selected = selected.min(items.len().saturating_sub(1));

            this.delegate_mut().items = items;
            this.set_item_to_measure_index(IndexPath::new(longest_ix), window, cx);
            select_and_reveal(this, selected, window, cx);
        });

        cx.notify();
    }
}

fn select_and_reveal(
    list: &mut ListState<ContextMenuDelegate>,
    ix: usize,
    window: &mut Window,
    cx: &mut Context<ListState<ContextMenuDelegate>>,
) {
    let ix = IndexPath::new(ix);
    list.set_selected_index(Some(ix), window, cx);
    list.scroll_to_item(ix, ScrollStrategy::Nearest, window, cx);
}

impl Render for CompletionMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return Empty.into_any_element();
        }

        if self.list.read(cx).delegate().items.is_empty() {
            self.open = false;
            return Empty.into_any_element();
        }

        let Some(editor) = self.editor.upgrade() else {
            return Empty.into_any_element();
        };
        // The anchor is resolved in the popup's deferred prepaint from the
        // input's current-frame geometry; the content below is built there.
        let configured_max = editor.read(cx).lsp().completion_menu.max_width;
        let list = self.list.clone();
        let menu = cx.weak_entity();

        deferred(CaretAnchoredPopup::new(
            self.editor.clone(),
            move |anchor, window, cx| {
                // `anchor` is in window coordinates, from the current frame.
                let look = CompletionLook::of(cx);
                // dove patch (ui zoom): the window's room in its own pixels.
                let max_width = configured_max.min(look.width).min(window.viewport_size().width - anchor.x);
                // dove patch (completion look): the highlighted item's
                // documentation, its first paragraph, under the rows.
                let selected = list.read(cx).delegate().selected_item().cloned();
                let doc = selected.as_deref().and_then(|item| {
                    let (_, documentation) = documentation_parts(item);
                    let (text, markdown) = documentation?;
                    let first = text.split("\n\n").next().unwrap_or_default().trim();
                    if first.is_empty() {
                        return None;
                    }
                    Some(if markdown {
                        render_markdown("doc", first.to_string(), window, cx).into_any_element()
                    } else {
                        div()
                            .whitespace_normal()
                            .child(SharedString::from(first.to_string()))
                            .into_any_element()
                    })
                });

                editor_popover("completion-menu", cx)
                    .p_0()
                    .ml(look.nudge.x)
                    .mt(look.nudge.y)
                    .flex()
                    .flex_col()
                    .w(max_width)
                    .min_w(px(120.))
                    .bg(look.background)
                    .border_1()
                    .border_color(look.border)
                    .rounded(look.radius)
                    .shadow(look.shadow.clone())
                    .font_family(cx.theme().mono_font_family.clone())
                    .test_support()
                    .child(
                        div()
                            .w_full()
                            .pt(px(5.))
                            .px(px(5.))
                            // Each row carries the 1px gap below it.
                            .pb(px(4.))
                            .child(List::new(&list).max_h(MAX_MENU_HEIGHT)),
                    )
                    .when_some(doc, |this, doc| {
                        this.child(
                            div()
                                .w_full()
                                .py(px(8.))
                                .px(px(12.))
                                .bg(look.doc_background)
                                .rounded_b(look.radius - px(1.))
                                .font_family(look.ui_font.clone())
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(look.doc_text)
                                .child(doc),
                        )
                    })
                    .on_mouse_down_out({
                        let menu = menu.clone();
                        move |_, _, cx: &mut App| {
                            if let Some(menu) = menu.upgrade() {
                                menu.update(cx, |menu, cx| menu.dismiss(cx));
                            }
                        }
                    })
                    .into_any_element()
            },
        ))
        .with_priority(gpui_base::POPUP_PRIORITY)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn hiding_an_old_menu_does_not_dismiss_a_new_completion_response(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(crate::init);
        let window = cx.add_empty_window();
        let (editor, menu) = window.update(|window, cx| {
            let editor = cx.new(|cx| EditorState::new(window, cx).default_value("co"));
            let menu = CompletionMenu::new(editor.clone(), window, cx);
            let old_items = vec![CompletionItem {
                label: "const".into(),
                ..Default::default()
            }];
            editor.update(cx, |editor, cx| {
                editor.present_completion_items(0, "c", old_items, cx);
            });
            let mirrored = editor.read(cx).completion_menu_state().items.clone();
            menu.update(cx, |menu, cx| {
                menu.update_trigger_start(0);
                menu.show(1, mirrored, 0, window, cx);
                // The overlay observes the old request being hidden while a
                // replacement request is pending. Its deferred dismissal must
                // not act on the replacement response that arrives next.
                menu.hide(cx);
            });
            editor.update(cx, |editor, cx| {
                editor.present_completion_items(
                    0,
                    "co",
                    vec![CompletionItem {
                        label: "const".into(),
                        ..Default::default()
                    }],
                    cx,
                );
            });
            (editor, menu)
        });

        cx.run_until_parked();

        cx.read(|cx| {
            let completion = editor.read(cx).completion_menu_state();
            assert!(completion.open, "an old menu dismissed the new response");
            assert_eq!(completion.query, "co");
            assert_eq!(completion.items.len(), 1);
            assert_eq!(completion.items[0].item.label, "const");
        });
        drop(menu);
    }
}
