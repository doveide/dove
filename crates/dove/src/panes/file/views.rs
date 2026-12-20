//! Several views of one file: a split of a one-tab group shows the file it
//! holds a second time ("Editor tabs · interactions", Split right/down).
//! Each view is its own [`FilePanel`] with its own cursor, scroll and folds;
//! they share one text. An edit in either goes to the others, a save in
//! either saves them all, and so they agree on the unsaved dot. The agents'
//! changes come from their change set, so every view shows them anyway.
//!
//! Every file pane is listed here by its path, so two panes of one file are
//! linked however they came about: [`FilePanel::new_view_of`], or a layout
//! restored with the file open twice.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use gpui_kit::component::input::Rope;
use gpui_kit::*;

use super::FilePanel;

/// The open file panes by path.
#[derive(Default)]
struct FileViews(HashMap<PathBuf, Vec<WeakEntity<FilePanel>>>);

impl Global for FileViews {}

/// List `panel` as a view of `path` (and no longer of `old`, when it was
/// renamed from there).
pub(super) fn register(panel: WeakEntity<FilePanel>, old: Option<&Path>, path: &Path, cx: &mut App) {
    let views = &mut cx.default_global::<FileViews>().0;
    if let Some(old) = old
        && let Some(list) = views.get_mut(old)
    {
        list.retain(|view| view.entity_id() != panel.entity_id());
    }
    let list = views.entry(path.to_path_buf()).or_default();
    list.retain(|view| view.upgrade().is_some());
    list.push(panel);
}

/// The other open views of `path` than `me`.
pub(super) fn others(path: &Path, me: EntityId, cx: &App) -> Vec<Entity<FilePanel>> {
    cx.try_global::<FileViews>()
        .and_then(|views| views.0.get(path))
        .map(|list| list.iter().filter(|view| view.entity_id() != me).filter_map(WeakEntity::upgrade).collect())
        .unwrap_or_default()
}

impl FilePanel {
    /// A second view of `source`'s file: the same text with its unsaved
    /// edits, kept in step with it from now on (edits, saves, the unsaved
    /// dot), with a cursor and scroll of its own starting where `source`'s
    /// are. For splitting a group whose only tab is this file.
    pub fn new_view_of(source: &Entity<FilePanel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if source.read(cx).is_dormant() {
            source.update(cx, |source, cx| source.ensure_hydrated(window, cx));
        }
        let (deps, path, rendered, text, saved, cursor) = {
            let source = source.read(cx);
            let editor = source.editor.read(cx);
            (source.deps.clone(), source.path.clone(), source.rendered, editor.text().clone(), source.saved.clone(), editor.cursor())
        };
        let mut this = Self::new(deps, path, rendered, window, cx);
        if this.syncs() {
            this.take_view_text(&text, &saved, window, cx);
            // Placed without focusing: the split focuses the pane it adds,
            // and a view that took focus here would take it from its source.
            this.editor.update(cx, |editor, cx| editor.set_selected_range(cursor..cursor, cx));
        }
        this
    }

    /// Whether this view shares its text with the file's other views: not a
    /// hex dump, a very large file shown read-only, or one still loading.
    fn syncs(&self) -> bool {
        !self.dormant && self.load_error.is_none() && !self.view_only && !self.is_loading()
    }

    /// The buffer changed: the file's other views take the new text,
    /// unless it is what one of them just gave this one.
    pub(super) fn sync_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.syncs() {
            return;
        }
        let text = self.editor.read(cx).text().clone();
        if self.synced.as_ref() == Some(&text) {
            return;
        }
        self.synced = None;
        for view in others(&self.path, cx.entity_id(), cx) {
            let saved = &self.saved;
            view.update(cx, |view, cx| {
                if view.syncs() && *view.editor.read(cx).text() != text {
                    view.take_view_text(&text, saved, window, cx);
                }
            });
        }
    }

    /// Take `text` from another view of the file, changing only the blocks
    /// that differ so the cursor and folds outside them stay put.
    fn take_view_text(&mut self, text: &Rope, saved: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.saved = saved.to_string();
        self.synced = Some(text.clone());
        self.take_text(&text.to_string(), window, cx);
    }

    /// The file was saved from another view as `saved`.
    pub(super) fn saved_in_other_views(&mut self, cx: &mut Context<Self>) {
        let saved = self.saved.clone();
        for view in others(&self.path, cx.entity_id(), cx) {
            view.update(cx, |view, cx| {
                if !view.syncs() {
                    return;
                }
                view.saved = saved.clone();
                view.disk.remember(&view.path);
                view.clear_disk_conflict(cx);
                view.on_edit(cx);
                view.schedule_diff(std::time::Duration::ZERO, cx);
            });
        }
    }
}
