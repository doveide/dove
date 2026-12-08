//! The agent card ("Hover an agent label": who is in the file, what they
//! are doing and what's waiting, with Keep, Review and Open chat) and the
//! ghost a drag carries ("Dragging a file": the file, and where it would
//! land).

use std::{path::PathBuf, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};

use super::{DraggedEntries, FileTree};
use crate::{
    kit::{Role, role_icon},
    panes::{agents_panel, file_icon, sidebar::parts::hint},
    project::NoticeLevel,
    tasks::{self, FileMark},
    theme::{Tokens, tokens},
    workspace::notify,
};

/// How long the pointer rests on a label before its card opens, and how
/// long the card waits after the pointer leaves (to reach it).
const OPEN_AFTER: Duration = Duration::from_millis(250);
const CLOSE_AFTER: Duration = Duration::from_millis(200);

/// The card's first line: "Parser is editing gutter.rs" (`who`: the agent's
/// name; `role`: what it does).
pub(super) fn card_title(who: &str, role: Role, changed: bool, working: bool, name: &str) -> String {
    let verb = match (role, changed, working) {
        (_, true, true) => "is editing",
        (_, true, false) => "changed",
        (Role::Tester, false, _) => "is testing",
        (_, false, _) => "is reading",
    };
    format!("{who} {verb} {name}")
}

/// The card's second line: "Step 2 of 4 · 4 lines waiting for you".
pub(super) fn card_detail(progress: (usize, usize), waiting: usize) -> Option<String> {
    let mut parts = Vec::new();
    let (done, total) = progress;
    if total > 0 {
        parts.push(format!("Step {} of {total}", (done + 1).min(total)));
    }
    match waiting {
        0 => {}
        1 => parts.push("1 line waiting for you".into()),
        lines => parts.push(format!("{lines} lines waiting for you")),
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl FileTree {
    /// The pointer came onto (or left) the label of mark `mark`, whose
    /// bottom left is `at`.
    pub(super) fn hover_label(&mut self, mark: usize, hovered: bool, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.label_hovered = hovered;
        if !hovered {
            self.close_card_later(cx);
            return;
        }
        if self.card.is_some_and(|(open, _)| open == mark) {
            self.card_task = None;
            return;
        }
        self.card_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OPEN_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.card_task = None;
                if this.label_hovered && this.menu.is_none() && this.dragging.is_empty() {
                    this.card = Some((mark, at));
                    cx.notify();
                }
            });
        }));
    }

    fn close_card_later(&mut self, cx: &mut Context<Self>) {
        self.card_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLOSE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.card_task = None;
                if !this.label_hovered && !this.card_hovered && this.card.take().is_some() {
                    cx.notify();
                }
            });
        }));
    }

    /// Keep the agent's change to the file: it stops waiting for review.
    fn keep(&mut self, mark: &FileMark, window: &mut Window, cx: &mut Context<Self>) {
        let set = tasks::change_set(&mark.session, cx);
        let file = set.read(cx).files().iter().find(|file| file.new_path.as_ref() == Some(&mark.path)).map(|file| file.id);
        let Some(file) = file else {
            return;
        };
        let kept = set.update(cx, |set, cx| set.keep(Some(file), cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = kept.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(err) = result {
                    notify(window, cx, NoticeLevel::Error, err);
                }
                this.card = None;
                this.refresh_marks(cx);
            });
        })
        .detach();
    }

    pub(super) fn render_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (ix, at) = self.card?;
        let mark = self.marks.get(ix)?.clone();
        let t = tokens(cx);
        let name = mark.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let progress = tasks::summarize(&mark.session, cx).progress();
        let waiting = mark.counts.map_or(0, |counts| counts.added + counts.removed);
        let title = card_title(&mark.name, mark.role, mark.changed, mark.working, &name);
        let detail = card_detail(progress, waiting);
        let (keep, review, chat) = (mark.clone(), mark.path.clone(), mark.session.clone());
        let card = v_flex()
            .id("tree-agent-card")
            .w(px(300.))
            .occlude()
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(&t, 12., 32., 0xb0)])
            .overflow_hidden()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.card_hovered = *hovered;
                if !*hovered {
                    this.close_card_later(cx);
                }
            }))
            .child(
                v_flex()
                    .gap(px(5.))
                    .pt(px(10.))
                    .px(px(12.))
                    .pb(px(10.))
                    .child(
                        h_flex()
                            .gap(px(7.))
                            .child(role_icon(mark.role, 13., &t))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            ),
                    )
                    .when_some(detail, |this, detail| {
                        this.child(div().text_size(px(12.)).text_color(t.text_secondary).child(detail))
                    }),
            )
            .child(
                h_flex()
                    .gap(px(14.))
                    .pt(px(7.))
                    .px(px(12.))
                    .pb(px(8.))
                    .bg(Tokens::drop_shadow(&t, 0., 0., 0x26).color)
                    .when(mark.changed, |this| {
                        this.child(
                            h_flex()
                                .id("tree-card-keep")
                                .gap(px(5.))
                                .cursor_pointer()
                                .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.text))
                                .child(div().text_size(px(12.)).text_color(t.text).child("Keep"))
                                .on_click(cx.listener(move |this, _, window, cx| this.keep(&keep, window, cx))),
                        )
                        .child(
                            h_flex()
                                .id("tree-card-review")
                                .gap(px(5.))
                                .cursor_pointer()
                                .child(Icon::new(IconName::Columns2).size(px(15.)).text_color(t.text_secondary))
                                .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Review"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.card = None;
                                    this.open_changes(review.clone(), window, cx);
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("tree-card-chat")
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(t.blue)
                            .child("Open chat")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.card = None;
                                agents_panel::open_task(chat.clone(), window, cx);
                            })),
                    ),
            );
        Some(
            deferred(
                anchored()
                    // The design hangs it 53px left of the label and 2px
                    // under the row (6.5 under the label).
                    .position(point(at.x - px(53.), at.y + px(6.5)))
                    .snap_to_window_with_margin(px(8.))
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// What the drop hint says: "Move into tests" and, when a language
    /// server updates imports for it, "· updates 2 imports"; nothing where
    /// the rows would stay where they are.
    pub(super) fn drop_hint(&self) -> Option<(String, Option<String>)> {
        let target = self.drop_target.as_ref()?;
        if self.dragging.iter().all(|path| path.parent() == Some(target.as_path()) || target.starts_with(path)) {
            return None;
        }
        let name = target.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let updates = self
            .drop_imports
            .as_ref()
            .filter(|(folder, _)| folder == target)
            .and_then(|(_, edits)| crate::lsp::file_renames::imports_label(edits.places()))
            .map(|updates| format!("· {updates}"));
        Some((format!("Move into {name}"), updates))
    }
}

/// What a drag of tree rows draws under the pointer: the first row's icon
/// and name (and how many more), with the drop hint under it.
pub(crate) struct DragGhost {
    drag: DraggedEntries,
    /// Where in the row the drag started, so the ghost sits just right of
    /// and below the pointer.
    offset: Point<Pixels>,
}

impl DragGhost {
    pub(super) fn new(drag: DraggedEntries, offset: Point<Pixels>) -> Self {
        Self { drag, offset }
    }
}

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let first: PathBuf = self.drag.paths.first().cloned().unwrap_or_default();
        let name = first.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let more = self.drag.paths.len().saturating_sub(1);
        let hint_text = self.drag.tree.upgrade().and_then(|tree| tree.read(cx).drop_hint());
        let icon = if first.is_dir() {
            Icon::new(IconName::Folder).size(px(14.)).text_color(t.text_muted)
        } else {
            file_icon(&first, t.text_muted, &t).size(px(14.))
        };
        div()
            .pl(self.offset.x + px(14.))
            .pt(self.offset.y + px(12.))
            .child(ghost_chip(icon, name, more, &t))
            .when_some(hint_text, |this, (text, tail)| {
                this.child(div().mt(px(8.)).ml(px(-30.)).child(hint(None, text, tail.map(Into::into), &t)))
            })
    }
}

fn ghost_chip(icon: Icon, name: String, more: usize, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .pt(px(5.))
        .pb(px(5.))
        .pl(px(8.))
        .pr(px(10.))
        .rounded(px(7.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(crate::theme::with_alpha(t.blue, 0x99))
        .shadow(vec![Tokens::drop_shadow(t, 10., 24., 0xa0)])
        .child(icon)
        .child(div().text_size(px(13.)).text_color(t.text).child(name))
        .when(more > 0, |this| {
            this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("+{more}")))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn the_card_says_what_the_agent_does_in_the_file() {
        assert_eq!(card_title("Parser", Role::Worker, true, true, "gutter.rs"), "Parser is editing gutter.rs");
        assert_eq!(card_title("AI", Role::Worker, true, false, "gutter.rs"), "AI changed gutter.rs");
        assert_eq!(card_title("Reviewer1", Role::Reviewer, false, true, "watcher.rs"), "Reviewer1 is reading watcher.rs");
        assert_eq!(card_title("Tests", Role::Tester, false, true, "gutter.rs"), "Tests is testing gutter.rs");
    }

    #[test]
    fn the_card_counts_the_step_and_the_lines_waiting() {
        assert_eq!(card_detail((1, 4), 4).as_deref(), Some("Step 2 of 4 · 4 lines waiting for you"));
        assert_eq!(card_detail((4, 4), 1).as_deref(), Some("Step 4 of 4 · 1 line waiting for you"));
        assert_eq!(card_detail((0, 0), 0), None);
    }
}
