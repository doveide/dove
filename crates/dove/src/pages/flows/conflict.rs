//! "You and Sam both changed Reverse a function" (the sheet's "Both of you
//! changed it"): a git conflict in a project flow is solved change by
//! change, not line by line. Changes only one side made are already in;
//! each change both made differently is a row to pick Yours or Theirs;
//! Save the merge writes the flow and marks the file solved.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use dove_flow::merge::{self, Merge, Side};
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Look, button, data::Models, dialog, git, thumb};
use crate::{project::NoticeLevel, theme::tokens, workspace::notify};

/// Whether a flow file has git's conflict markers in it. Read again only
/// when the file's time changes (the editor's banner asks every frame).
pub fn conflicted(path: &Path) -> bool {
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashMap<PathBuf, (std::time::SystemTime, bool)>> = Default::default();
    }
    let Some(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()).ok() else { return false };
    if let Some(known) = SEEN.with_borrow(|seen| seen.get(path).filter(|(at, _)| *at == modified).map(|(_, conflicted)| *conflicted)) {
        return known;
    }
    let conflicted = std::fs::read_to_string(path).is_ok_and(|text| merge::has_conflict_markers(&text));
    SEEN.with_borrow_mut(|seen| seen.insert(path.to_path_buf(), (modified, conflicted)));
    conflicted
}

struct Read {
    root: PathBuf,
    rel: String,
    merge: Merge,
    theirs: String,
    yours_flow: dove_flow::Flow,
    theirs_flow: dove_flow::Flow,
}

/// Reads the three sides of the conflict in `path` (blocking).
fn read(path: &Path, models: &Models) -> Result<Read, String> {
    let root = git::toplevel(path).ok_or("The flow isn't in a git repository.")?;
    let rel = git::relative(&root, path);
    let side = |stage: &str| git::show(&root, stage, &rel).ok_or_else(|| format!("git has no {stage} side of {rel}"));
    // A rebase replays your commit onto the upstream: git's "ours" is the
    // upstream there, and the other person is whoever wrote it.
    let state = dove_git::sync::merge_state(&root).ok().flatten();
    let (yours_stage, theirs_stage) = state.as_ref().map_or((":2", ":3"), dove_git::sync::MergeState::stages);
    // Both sides added the file: git has no base (`:1`) side.
    let base = git::show(&root, ":1", &rel);
    let (yours, theirs) = (side(yours_stage)?, side(theirs_stage)?);
    let (base, yours, theirs) = merge::parse_stages(base.as_deref(), &yours, &theirs).ok_or("One side doesn't read as a flow.")?;
    let merge = match &base {
        Some(base) => merge::merge(base, &yours, &theirs, &|selector| models.name(selector)),
        None => merge::merge_added(&yours, &theirs, &|selector| models.name(selector)),
    };
    let author = match state {
        Some(state) => Some(state.author),
        None => git::their_author(&root),
    };
    let name = author.map(|name| name.split_whitespace().next().unwrap_or_default().to_owned()).filter(|name| !name.is_empty());
    Ok(Read { root, rel, merge, theirs: name.unwrap_or_else(|| "Theirs".into()), yours_flow: yours, theirs_flow: theirs })
}

/// Open the merge of the conflicted flow file `path`.
pub fn open(path: PathBuf, window: &mut Window, cx: &mut App) {
    let models = Models::read(cx);
    let work = cx.background_executor().spawn(async move {
        let read = read(&path, &models);
        (path, models, read)
    });
    window
        .spawn(cx, async move |cx| {
            let (path, models, read) = work.await;
            let _ = cx.update(|window, cx| match read {
                Ok(read) => {
                    let view =
                        cx.new(|_| MergeView { path, picks: vec![Side::Yours; read.merge.conflicts.len()], read, models, graphs: false });
                    dialog::show(view.into(), 560., 160., window, cx);
                }
                Err(error) => notify(window, cx, NoticeLevel::Error, format!("The merge can't open: {error}")),
            });
        })
        .detach();
}

struct MergeView {
    path: PathBuf,
    read: Read,
    picks: Vec<Side>,
    models: Models,
    /// Both sides drawn.
    graphs: bool,
}

impl MergeView {
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let merged = match self.read.merge.resolve(&self.picks) {
            Ok(flow) => flow,
            Err(error) => {
                notify(window, cx, NoticeLevel::Error, format!("The merge isn't a flow: {error}"));
                return;
            }
        };
        let saved = dove_flow::project::save_noted(&self.path, &merged, Some("Merged by you")).map_err(|error| error.to_string());
        match saved {
            Ok(()) => {
                git::add(&self.read.root, &self.read.rel);
                dialog::close(cx);
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
                notify(window, cx, NoticeLevel::Info, format!("Merged {}. Commit it to finish the merge.", merged.name));
            }
            Err(error) => notify(window, cx, NoticeLevel::Error, format!("The merge couldn't be saved: {error}")),
        }
    }
}

impl Render for MergeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let theirs = self.read.theirs.clone();
        let name = self.read.yours_flow.name.clone();
        let rows = self.read.merge.conflicts.iter().enumerate().map(|(ix, conflict)| {
            let option = |id: &'static str, label: String, side: Side, this: &Self| {
                let on = this.picks[ix] == side;
                div()
                    .id((id, ix))
                    .flex()
                    .items_center()
                    .h(px(21.))
                    .px(px(10.))
                    .rounded(px(5.))
                    .text_size(px(12.))
                    .when(on, |el| el.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!on, |el| el.text_color(t.text_secondary).cursor_pointer())
                    .child(label)
            };
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(8.))
                .px(px(10.))
                .when(ix > 0, |this| this.border_t_1().border_color(t.border_subtle))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(conflict.title.clone()))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(format!("yours: {}   ·   {theirs}'s: {}", conflict.yours, conflict.theirs)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .p(px(2.))
                        .rounded(px(7.))
                        .bg(t.surface_subtle)
                        .child(option("merge-yours", "Yours".into(), Side::Yours, self).on_click(cx.listener(move |this, _, _, cx| {
                            this.picks[ix] = Side::Yours;
                            cx.notify();
                        })))
                        .child(option("merge-theirs", format!("{theirs}'s"), Side::Theirs, self).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.picks[ix] = Side::Theirs;
                                cx.notify();
                            },
                        ))),
                )
        });
        let graphs = self.graphs.then(|| {
            let marks = BTreeMap::new();
            div()
                .flex()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child("Yours"))
                        .child(thumb::thumbnail(&self.read.yours_flow, 254., 110., &self.models, &marks, true, cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(format!("{theirs}'s")))
                        .child(thumb::thumbnail(&self.read.theirs_flow, 254., 110., &self.models, &marks, true, cx)),
                )
        });
        div()
            .flex()
            .flex_col()
            .child(dialog::head_with(IconName::GitCompare, 12., Some(t.yellow), format!("You and {theirs} both changed {name}"), 14.5, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .p(px(16.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child("Pick a side for each change. Changes only one of you made are already in."),
                    )
                    .when(self.read.merge.conflicts.is_empty(), |this| {
                        this.child(div().text_size(px(12.)).text_color(t.text_muted).child("Nothing left to pick: save the merge."))
                    })
                    .child(div().flex().flex_col().rounded(px(8.)).border_1().border_color(t.border_subtle).children(rows))
                    .children(graphs),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(12.))
                    .px(px(16.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(
                        button("merge-graphs", if self.graphs { "Hide the graphs" } else { "See both as graphs" }, Look::Outline, &t)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.graphs = !this.graphs;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(button("merge-cancel", "Cancel", Look::Outline, &t).on_click(|_, _, cx| dialog::close(cx)))
                    .child(
                        button("merge-save", "Save the merge", Look::Light, &t)
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}
