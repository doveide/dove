//! The Changes card: the files a turn changed (the lead's edits in the turn
//! and its workers' edits while it ran), with their line counts. Review all
//! opens the Changes view on the session's change (its review, where
//! comments go back to the agent); Undo puts each file back as it
//! was before the turn, taken from the first edit's `old_text` per file, and
//! asks first when a file was edited since; Keep (Ctrl+Y) dismisses the card.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentPanel, cards};
// A turn's changes are derived by the change-set module, which the diff
// surface shares.
pub(super) use crate::changes::edits::{FileChanges, fingerprint, turn_changes};
use crate::{
    changes::edits::{UndoPlan, apply_undo, undo_plan},
    chrome::confirm::Confirm,
    panes::file_icon,
    project::NoticeLevel,
    theme::Tokens,
    workspace::notify,
};

/// What the user did with a turn's Changes card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Kept,
    Undone,
}

impl AgentPanel {
    /// The Changes card of turn `turn`.
    pub(super) fn render_changes(&self, turn: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(view) = self.turns.get(turn) else {
            return div().into_any_element();
        };
        let files = view.changes.clone();
        let (added, removed) = files
            .iter()
            .fold((0, 0), |(added, removed), file| (added + file.added, removed + file.removed));
        let status = self.session.as_ref().and_then(|session| {
            let session = session.read(cx);
            let worker = session
                .subagents()
                .iter()
                .find(|agent| matches!(agent.status, dove_agents::Status::Working | dove_agents::Status::NeedsYou));
            match worker {
                Some(worker) => Some(format!("{} is still working", worker.name)),
                None if session.is_working() && turn + 1 == self.turns.len() => {
                    Some(format!("{} is still working", self.name))
                }
                None => None,
            }
        });
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(12.))
            .py(px(9.))
            .child(Icon::new(IconName::GitCompare).size(px(13.)).text_color(t.text_secondary))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child("Changes"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(if files.len() == 1 {
                        "1 file".to_string()
                    } else {
                        format!("{} files", files.len())
                    })),
            )
            .child(cards::counts(added, removed, t))
            .child(div().flex_1())
            .when_some(status, |this, status| {
                this.child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(status)))
            });
        let rows = files.iter().enumerate().map(|(ix, file)| {
            let name = file
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let dir = file
                .path
                .parent()
                .map(|dir| {
                    dir.strip_prefix(&self.cwd)
                        .unwrap_or(dir)
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .unwrap_or_default();
            let path = file.path.clone();
            let hover = t.hover_bg;
            h_flex()
                .id(ElementId::NamedInteger("agent-change".into(), ((turn as u64) << 16) | ix as u64))
                .w_full()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_path(&path, window, cx)))
                .child(file_icon(&file.path, t.text_muted, t).size(px(13.)))
                .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(SharedString::from(name)))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(SharedString::from(dir)),
                )
                .child(div().flex_1())
                .child(cards::counts(file.added, file.removed, t))
        });
        let footer = h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(12.))
            .pt(px(8.))
            .pb(px(10.))
            .child(
                cards::outline_button(("agent-review-all", turn), "Review all", t)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.review_changes(window, cx))),
            )
            .child(div().flex_1())
            .child(
                cards::outline_button(("agent-undo", turn), "Undo", t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.undo_turn(turn, window, cx))),
            )
            .child(
                h_flex()
                    .id(("agent-keep", turn))
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .bg(t.primary)
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.on_primary)
                            .child("Keep"),
                    )
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(10.5))
                            .text_color(t.on_primary.opacity(0.75))
                            .child(concat!(crate::actions::secondary_name!(), " Y")),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.settle_changes(turn, Outcome::Kept, cx))),
            );
        cards::card(t)
            .child(header)
            .child(v_flex().w_full().children(rows))
            .child(footer)
            .into_any_element()
    }

    /// Undo turn `turn`'s changes, asking first when a file was edited since.
    fn undo_turn(&mut self, turn: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.turns.get(turn) else { return };
        let plan = undo_plan(&view.changes, |path| std::fs::read_to_string(path).ok());
        let mut warnings = Vec::new();
        if !plan.edited_since.is_empty() {
            warnings.push(format!(
                "{} changed since the agent's edit; undoing drops those changes too.",
                names(&plan.edited_since)
            ));
        }
        if !plan.unrestorable.is_empty() {
            warnings.push(format!("{} can't be restored (its earlier text is unknown).", names(&plan.unrestorable)));
        }
        if warnings.is_empty() {
            self.finish_undo(turn, &plan, window, cx);
            return;
        }
        let answer = Confirm::new("Undo these changes?").detail(warnings.join("\n")).danger("Undo").cancel("Cancel").ask(window, cx);
        let this = cx.entity();
        window
            .spawn(cx, async move |cx| {
                if let Some(0) = answer.await {
                    let _ = this.update_in(cx, |this, window, cx| this.finish_undo(turn, &plan, window, cx));
                }
            })
            .detach();
    }

    fn finish_undo(&mut self, turn: usize, plan: &UndoPlan, window: &mut Window, cx: &mut Context<Self>) {
        let errors = apply_undo(plan);
        if errors.is_empty() {
            let count = plan.steps.len();
            notify(
                window,
                cx,
                NoticeLevel::Success,
                if count == 1 { "Restored 1 file".to_string() } else { format!("Restored {count} files") },
            );
        } else {
            notify(window, cx, NoticeLevel::Error, format!("Couldn't restore {}", errors.join("; ")));
        }
        self.settle_changes(turn, Outcome::Undone, cx);
    }
}

/// "settings.rs and gutter.rs".
fn names(paths: &[PathBuf]) -> String {
    let names: Vec<String> = paths
        .iter()
        .map(|path| path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned()))
        .collect();
    match names.as_slice() {
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn names_read_as_a_sentence() {
        assert_eq!(names(&[PathBuf::from("a/x.rs")]), "x.rs");
        assert_eq!(names(&[PathBuf::from("a/x.rs"), PathBuf::from("y.rs")]), "x.rs and y.rs");
        assert_eq!(names(&[PathBuf::from("x.rs"), PathBuf::from("y.rs"), PathBuf::from("z.rs")]), "x.rs, y.rs and z.rs");
    }
}
