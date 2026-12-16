//! A task's changes to what Dove knows about a binary (frame "Changes ·
//! review what an agent learned about a binary", E1): among the task's
//! files, a row "notepad.exe  analysis  8 changes"; picked, the middle
//! shows who changed the analysis for which step, with Undo all and Keep
//! all, the changes by section (names, types, comments and bookmarks), each
//! old → new with what it touches and its own Undo and Keep, and a note
//! that the file itself never changes.
//!
//! The changes are [`crate::binary::learn`]'s: Keep puts them in the
//! project's notes, Undo puts back what each held before, through Zword.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ChangesPage, files::link};
use crate::{
    agents::AgentSession,
    binary::learn::{self, ChangeKey, Learn, Review, Row, Section, TaskBinary, model::Icon as RowIcon},
    kit::{Btn, Control as _, role_icon},
    panes::file_icon,
    theme::{Tokens, tokens, with_alpha},
};

impl ChangesPage {
    /// The project's [`Learn`], observed so the page redraws as it learns.
    pub(super) fn learn(&mut self, cx: &mut Context<Self>) -> Option<Entity<Learn>> {
        let workspace = self.deps.workspace.upgrade()?;
        let learn = learn::of_workspace(&workspace, cx);
        self.observed.entry(learn.entity_id()).or_insert_with(|| cx.observe(&learn, |_, _, cx| cx.notify()));
        Some(learn)
    }

    /// The binaries `session`'s task changed, with changes waiting.
    pub(super) fn task_binaries(&mut self, session: &Entity<AgentSession>, cx: &mut Context<Self>) -> Vec<TaskBinary> {
        self.learn(cx).map(|learn| learn.read(cx).task_binaries(session.entity_id())).unwrap_or_default()
    }

    /// A binary's row among a task's files while reviewing it.
    pub(super) fn render_binary_row(&self, binary: &TaskBinary, selected: bool, seen: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = binary.binary_id.clone();
        let mark = div().flex().flex_none().size(px(14.)).items_center().justify_center().child(if seen {
            Icon::new(IconName::Check).size(px(13.)).text_color(t.green).into_any_element()
        } else {
            div().size(px(5.)).rounded(px(3.)).bg(t.text_faint).into_any_element()
        });
        binary_row(binary, selected, &t)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let super::Mode::Review(review) = &mut this.mode {
                    review.binary = Some(id.clone());
                }
                cx.notify();
            }))
            .child(mark)
            .children(binary_row_cells(binary, selected, seen, &t))
            .into_any_element()
    }

    /// A binary's row among a task's files in "From agents": picking it
    /// reviews the task at that binary.
    pub(super) fn render_agent_binary_row(
        &self,
        session: &Entity<AgentSession>,
        binary: &TaskBinary,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (session, id) = (session.clone(), binary.binary_id.clone());
        binary_row(binary, false, t)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.review_task(session.clone(), None, cx);
                if let super::Mode::Review(review) = &mut this.mode {
                    review.binary = Some(id.clone());
                }
            }))
            .children(binary_row_cells(binary, false, false, t))
            .into_any_element()
    }
}

/// A binary's row: its frame, before the cells.
fn binary_row(binary: &TaskBinary, selected: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("binary-row:{}", binary.binary_id)))
        .control(accesskit::Role::ListItem, format!("{} analysis", binary.name), t)
        .aria_selected(selected)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .h(px(26.))
        .px(px(10.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
        .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0f))))
}

/// "notepad.exe  analysis  8 changes".
fn binary_row_cells(binary: &TaskBinary, selected: bool, seen: bool, t: &Tokens) -> Vec<AnyElement> {
    let path = binary.path.clone().unwrap_or_else(|| binary.name.to_string().into());
    vec![
        file_icon(&path, t.text_secondary, t).size(px(14.)).into_any_element(),
        div()
            .flex_none()
            .text_size(px(12.5))
            .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
            .text_color(if seen && !selected { t.text_secondary } else { t.text })
            .child(binary.name.clone())
            .into_any_element(),
        div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("analysis").into_any_element(),
        div().flex_1().into_any_element(),
        div()
            .flex_none()
            .text_size(px(11.5))
            .text_color(t.text_secondary)
            .child(learn::model::count_changes(binary.pending))
            .into_any_element(),
    ]
}

impl ChangesPage {
    /// The middle column for `binary_id`'s changes by `session`'s task.
    pub(super) fn render_binary_review(
        &mut self,
        session: &Entity<AgentSession>,
        binary_id: &str,
        viewed: bool,
        selected_row: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(learn) = self.learn(cx) else { return div().into_any_element() };
        let Some(review) = learn.read(cx).review(binary_id, session.entity_id()) else {
            return div().size_full().bg(t.panel_bg).into_any_element();
        };
        let mut body =
            div().id("changes-binary-review").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().gap(px(2.)).py(px(10.)).px(px(16.));
        let mut ix = 0;
        for section in [Section::Names, Section::Types, Section::Comments] {
            let rows: Vec<&Row> = review.rows.iter().filter(|row| row.section == section).collect();
            if rows.is_empty() {
                continue;
            }
            let count: usize = rows.len();
            body = body.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(30.))
                    .pt(px(8.))
                    .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(section.title()))
                    .child(div().text_size(px(10.5)).text_color(t.text_faint).child(count.to_string())),
            );
            for row in rows {
                body = body.child(self.render_change_row(&learn, binary_id, row, ix, ix == selected_row, &t, cx));
                ix += 1;
            }
        }
        body = body.child(div().flex_none().h(px(10.))).child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .py(px(10.))
                .px(px(12.))
                .rounded(px(8.))
                .bg(t.veil(0x08))
                .border_1()
                .border_color(t.veil(0x12))
                .child(Icon::new(IconName::Info).size(px(13.)).text_color(t.text_muted))
                .child(div().flex_1().text_size(px(11.5)).line_height(px(17.)).text_color(t.text_muted).child(format!(
                    "These change only Dove's notes about {}. The file itself never changes. Undo puts back the names it had before.",
                    review.binary.name
                ))),
        );
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.panel_bg)
            .child(self.render_binary_header(&review, viewed, &t, cx))
            .child(self.render_binary_attribution(&learn, &review, &t, cx))
            .child(body)
            .into_any_element()
    }

    fn render_binary_header(&self, review: &Review, viewed: bool, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let binary = &review.binary;
        let path = binary.path.clone().unwrap_or_else(|| binary.name.to_string().into());
        let about = if binary.folder.is_empty() {
            "what Dove knows about it".to_string()
        } else {
            format!("{} · what Dove knows about it", binary.folder)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .pl(px(14.))
            .pr(px(12.))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(file_icon(&path, t.text_secondary, t).size(px(14.)))
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(binary.name.clone()))
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(about))
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_secondary).child(learn::model::count_changes(binary.pending)))
            .child(div().flex_1())
            .child(
                div()
                    .id("changes-viewed")
                    .control(accesskit::Role::CheckBox, "Viewed", t)
                    .aria_toggled(if viewed { accesskit::Toggled::True } else { accesskit::Toggled::False })
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_viewed(cx)))
                    .child(super::files::checkbox(if viewed { super::model::Staged::All } else { super::model::Staged::No }, t))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Viewed")),
            )
            .child(
                link("changes-next-file", "Next file", t.blue, t, cx.listener(|this, _, _, cx| this.next_review_file(cx)))
                    .text_size(px(12.)),
            )
    }

    fn render_binary_attribution(&self, learn: &Entity<Learn>, review: &Review, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let note = review.step.as_ref().map_or_else(|| "not kept yet".to_string(), |step| format!("for {step}"));
        let (undo_learn, keep_learn) = (learn.clone(), learn.clone());
        let (undo_id, keep_id) = (review.binary.binary_id.clone(), review.binary.binary_id.clone());
        let (undo_changes, keep_changes) = (review.changes.clone(), review.changes.clone());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .py(px(8.))
            .px(px(14.))
            .bg(with_alpha(review.role.color(t), 0x12))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(role_icon(review.role, 13., t))
            .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(format!("{} changed the analysis", review.agent)))
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(note))
            .child(div().flex_1())
            .child(Btn::new("changes-binary-undo-all", "Undo all").on_click(
                cx.listener(move |this, _, window, cx| this.undo_binary(&undo_learn, &undo_id, undo_changes.clone(), window, cx)),
            ))
            .child(Btn::new("changes-binary-keep-all", "Keep all").primary().on_click(
                cx.listener(move |this, _, window, cx| this.keep_binary(&keep_learn, &keep_id, keep_changes.clone(), window, cx)),
            ))
    }

    #[allow(clippy::too_many_arguments)] // one call per row; a struct would only rename them
    fn render_change_row(
        &self,
        learn: &Entity<Learn>,
        binary_id: &str,
        row: &Row,
        ix: usize,
        selected: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon = match row.icon {
            RowIcon::Function => IconName::SquareFunction,
            RowIcon::Variable => IconName::Variable,
            RowIcon::Global => IconName::Hash,
            RowIcon::Definition => IconName::ListFilter,
            RowIcon::Usage => IconName::Type,
            RowIcon::Comment => IconName::MessageSquare,
            RowIcon::Bookmark => IconName::Bookmark,
        };
        let ink = match row.section {
            Section::Names => t.syntax.function,
            Section::Types => t.syntax.type_,
            Section::Comments => t.text_muted,
        };
        let mono =
            |text: String, color: Hsla| div().flex_none().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(color).child(text);
        let (undo_learn, keep_learn) = (learn.clone(), learn.clone());
        let (undo_id, keep_id) = (binary_id.to_owned(), binary_id.to_owned());
        let (undo_changes, keep_changes): (Vec<ChangeKey>, Vec<ChangeKey>) = (row.changes.clone(), row.changes.clone());
        let label = format!("{} {}", row.old.clone().unwrap_or_default(), row.new);
        div()
            .id(("changes-binary-row", ix))
            .control(accesskit::Role::ListItem, label, t)
            .aria_selected(selected)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            .h(px(32.))
            .pl(px(10.))
            .pr(px(8.))
            .rounded(px(7.))
            .bg(if selected { with_alpha(t.blue, 0x1a) } else { t.veil(0x06) })
            .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0f))))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let super::Mode::Review(review) = &mut this.mode {
                    review.binary_row = ix;
                }
                cx.notify();
            }))
            .child(Icon::new(icon).size(px(14.)).text_color(t.text_muted))
            .when_some(row.address.clone(), |this, address| this.child(mono(address, t.blue)))
            .when_some(row.old.clone(), |this, old| {
                this.child(mono(old, t.text_muted)).child(Icon::new(IconName::MoveRight).size(px(12.)).text_color(t.text_faint))
            })
            .map(|this| match row.section {
                Section::Comments => {
                    this.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(row.new.clone()))
                }
                _ => this.child(mono(row.new.clone(), ink)),
            })
            .when(!row.detail.is_empty(), |this| {
                this.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(row.detail.clone()))
            })
            .child(div().flex_1())
            .child(
                div()
                    .id(("changes-binary-undo", ix))
                    .control(accesskit::Role::Button, "Undo", t)
                    .flex_none()
                    .py(px(2.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(t.veil(0x1f))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x0f)))
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.undo_binary(&undo_learn, &undo_id, undo_changes.clone(), window, cx)
                    }))
                    .child("Undo"),
            )
            .child(
                div()
                    .id(("changes-binary-keep", ix))
                    .control(accesskit::Role::Button, "Keep", t)
                    .flex_none()
                    .py(px(2.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .bg(t.text)
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.chrome_bg)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.keep_binary(&keep_learn, &keep_id, keep_changes.clone(), window, cx)
                    }))
                    .child("Keep"),
            )
            .into_any_element()
    }

    fn keep_binary(
        &mut self,
        learn: &Entity<Learn>,
        binary_id: &str,
        changes: Vec<ChangeKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep = learn.update(cx, |learn, cx| learn.keep(binary_id, changes, cx));
        self.after_binary(keep, window, cx);
    }

    fn undo_binary(
        &mut self,
        learn: &Entity<Learn>,
        binary_id: &str,
        changes: Vec<ChangeKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let undo = learn.update(cx, |learn, cx| learn.undo(binary_id, changes, cx));
        self.after_binary(undo, window, cx);
    }

    /// After a binary's Keep or Undo: say what went wrong, if anything; a
    /// task with nothing left is reviewed.
    fn after_binary(&mut self, done: Task<Result<(), SharedString>>, window: &mut Window, cx: &mut Context<Self>) {
        let session = match &self.mode {
            super::Mode::Review(review) => Some(review.session.clone()),
            _ => None,
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = done.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(error) = result {
                    Self::fail(window, cx, error);
                }
                if let Some(session) = session {
                    this.after_settle(session, cx);
                }
            });
        })
        .detach();
    }

    /// Keep or undo every binary change of the task, with its files.
    pub(super) fn settle_task_binaries(&mut self, session: &Entity<AgentSession>, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(learn) = self.learn(cx) else { return };
        let task = session.entity_id();
        if keep {
            learn.update(cx, |learn, cx| learn.keep_task(task, cx));
        } else {
            let undo = learn.update(cx, |learn, cx| learn.undo_task(task, cx));
            self.after_binary(undo, window, cx);
        }
    }
}
