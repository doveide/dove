//! The files panel: the change's files as a folder tree, left of the diff.
//!
//! The rows come from [`tree_rows`] and are built again whenever the
//! change's list of files, the filter or a folder's state changes. The
//! panel follows the diff: the file at the top of the scroll is marked and
//! kept in view, files with rows on screen carry a fainter mark, and a
//! click scrolls the diff to a file's header. Only the rows in view are
//! built, so a change of a thousand files costs what a screen of them does.

use std::{collections::HashSet, ops::Range, path::Path, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ChangesView;
use crate::{
    changes::ChangeSetEvent,
    panes::{
        diff_surface::{Shown, TreeFile, TreeRow, count_label, counts, icon_button, row_of, shown, status_tile, tree_rows},
        file_icon,
    },
    settings::Settings,
    theme::{Tokens, tokens},
};

/// The panel's header, its filter field and one row.
const HEADER_HEIGHT: f32 = 40.;
const FILTER_HEIGHT: f32 = 28.;
const ROW_HEIGHT: f32 = 26.;
/// How far each level of folders is indented.
const INDENT: f32 = 12.;
/// The panel's width until it is dragged, and how far it can be.
const DEFAULT_WIDTH: f32 = 280.;
const MIN_WIDTH: f32 = 180.;
const MAX_WIDTH: f32 = 560.;
/// The strip at the panel's right edge that drags its width.
const GRIP: f32 = 6.;

/// The panel's width being dragged.
#[derive(Clone)]
pub(super) struct ResizeTree;

impl Render for ResizeTree {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// What the files panel holds between frames.
pub(super) struct FilesTree {
    rows: Rc<Vec<TreeRow>>,
    /// The list of files, the filter or a folder changed since `rows`.
    stale: bool,
    /// Folders shown without their contents, by path.
    collapsed: HashSet<String>,
    filter: Entity<InputState>,
    scroll: UniformListScrollHandle,
    pub width: f32,
    pub hidden: bool,
    /// The file at the top of the diff when the list last followed it.
    followed: Option<usize>,
    /// What the settings hold, to save only what changed.
    saved: (f32, bool),
}

impl FilesTree {
    pub fn new(window: &mut Window, cx: &mut Context<ChangesView>) -> (Self, Subscription) {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        let subscription = cx.subscribe_in(&filter, window, |this: &mut ChangesView, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.tree.stale = true;
                this.tree.followed = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.open_first_match(window, cx),
            _ => {}
        });
        let settings = Settings::load();
        let width = settings.changes_tree_width.filter(|width| width.is_finite()).unwrap_or(DEFAULT_WIDTH).clamp(MIN_WIDTH, MAX_WIDTH);
        let hidden = settings.changes_tree_hidden;
        let tree = Self {
            rows: Rc::default(),
            stale: true,
            collapsed: HashSet::new(),
            filter,
            scroll: UniformListScrollHandle::new(),
            width,
            hidden,
            followed: None,
            saved: (width, hidden),
        };
        (tree, subscription)
    }

    /// The list of files is another one.
    pub fn files_changed(&mut self) {
        self.stale = true;
        self.followed = None;
    }
}

impl ChangesView {
    /// What the tree hears of the change set: its list of files.
    pub(super) fn on_set(&mut self, event: &ChangeSetEvent, cx: &mut Context<Self>) {
        if matches!(event, ChangeSetEvent::Files { .. }) {
            self.tree.files_changed();
            cx.notify();
        }
    }

    /// The rows of the tree, built again when something they come from
    /// changed.
    fn tree_rows(&mut self, cx: &App) -> Rc<Vec<TreeRow>> {
        if self.tree.stale {
            let set = self.set.read(cx);
            let files: Vec<TreeFile<'_>> =
                set.files().iter().map(|file| TreeFile { path: &file.display, from: file.old_display.as_deref() }).collect();
            let filter = self.tree.filter.read(cx).value();
            self.tree.rows = Rc::new(tree_rows(&files, &self.tree.collapsed, &filter));
            self.tree.stale = false;
        }
        self.tree.rows.clone()
    }

    /// Keep the row of the file at the top of the diff in view.
    fn follow_diff(&mut self, rows: &[TreeRow], top: Option<usize>) {
        if self.tree.followed == top {
            return;
        }
        self.tree.followed = top;
        if let Some(row) = top.and_then(|place| row_of(rows, place)) {
            self.tree.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn toggle_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.tree.collapsed.remove(path) {
            self.tree.collapsed.insert(path.to_owned());
        }
        self.tree.stale = true;
        self.tree.followed = None;
        cx.notify();
    }

    /// Collapse every folder, or show them all when none is open.
    fn collapse_folders(&mut self, cx: &mut Context<Self>) {
        let set = self.set.read(cx);
        let files: Vec<TreeFile<'_>> = set.files().iter().map(|file| TreeFile { path: &file.display, from: None }).collect();
        let every: HashSet<String> = tree_rows(&files, &HashSet::new(), "")
            .into_iter()
            .filter_map(|row| match row {
                TreeRow::Folder { path, .. } => Some(path),
                TreeRow::File { .. } => None,
            })
            .collect();
        self.tree.collapsed = if every.iter().all(|path| self.tree.collapsed.contains(path)) { HashSet::new() } else { every };
        self.tree.stale = true;
        self.tree.followed = None;
        cx.notify();
    }

    /// Put the caret in the filter field, showing the panel when it is
    /// hidden.
    pub(super) fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tree_hidden(false, cx);
        self.tree.filter.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Enter in the filter: go to the first file it leaves.
    fn open_first_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.tree_rows(cx);
        let first = rows.iter().find_map(|row| match row {
            TreeRow::File { place, .. } => Some(*place),
            TreeRow::Folder { .. } => None,
        });
        if let Some(place) = first {
            self.jump_to_place(place, cx);
        }
        self.focus_surface(window, cx);
    }

    /// Escape in the filter: empty it, else go back to the diff.
    fn leave_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.filter.read(cx).value().is_empty() {
            self.focus_surface(window, cx);
        } else {
            self.tree.filter.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn jump_to_place(&mut self, place: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.set.read(cx).files().get(place).map(|file| file.id) {
            self.surface.update(cx, |surface, cx| surface.jump_to_file(id, cx));
        }
    }

    pub(super) fn set_tree_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        if self.tree.hidden != hidden {
            self.tree.hidden = hidden;
            self.tree.followed = None;
            self.remember_tree();
            cx.notify();
        }
    }

    /// Save the panel's width and whether it shows, when they changed.
    pub(super) fn remember_tree(&mut self) {
        let now = (self.tree.width, self.tree.hidden);
        if now == self.tree.saved {
            return;
        }
        self.tree.saved = now;
        let mut stored = Settings::load();
        stored.changes_tree_width = Some(now.0);
        stored.changes_tree_hidden = now.1;
        if let Err(err) = stored.save() {
            log::warn!("could not save the files panel: {err:#}");
        }
    }

    /// The panel's right edge is dragged to `x` from the pane's left edge.
    pub(super) fn resize_tree(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let width = f32::from(x).round().clamp(MIN_WIDTH, MAX_WIDTH);
        if width != self.tree.width {
            self.tree.width = width;
            cx.notify();
        }
    }

    /// The rows `range` of the tree.
    fn tree_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let rows = self.tree.rows.clone();
        let set = self.set.read(cx);
        let surface = self.surface.read(cx);
        let review = self.review.read(cx);
        let (top, on_screen) = surface.in_view_places();
        let files = set.files();
        range
            .filter_map(|index| {
                let row = rows.get(index)?;
                let mark = shown(row, top, &on_screen);
                let indent = 6. + row.depth() as f32 * INDENT;
                let hover = t.text.opacity(0.05);
                let line = h_flex()
                    .relative()
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .pl(px(indent))
                    .pr(px(8.))
                    .gap(px(6.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .when(mark == Shown::Top, |this| this.bg(t.accent_tint))
                    .when(mark != Shown::Top, |this| this.hover(move |style| style.bg(hover)))
                    .when(mark != Shown::No, |this| {
                        let strength = if mark == Shown::Top { 1. } else { 0.55 };
                        this.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px((ROW_HEIGHT - 16.) / 2.))
                                .w(px(2.))
                                .h(px(16.))
                                .rounded(px(1.))
                                .bg(t.accent.opacity(strength)),
                        )
                    });
                let line = match row {
                    TreeRow::Folder { path, label, collapsed, files, .. } => {
                        let path = path.clone();
                        line.id(("changes-tree-folder", index))
                            .child(
                                Icon::new(if *collapsed { IconName::ChevronRight } else { IconName::ChevronDown })
                                    .size(px(12.))
                                    .text_color(t.text_muted)
                                    .flex_none(),
                            )
                            .child(
                                Icon::new(if *collapsed { IconName::Folder } else { IconName::FolderOpen })
                                    .size(px(14.))
                                    .text_color(t.text_muted)
                                    .flex_none(),
                            )
                            .child(div().min_w_0().truncate().text_color(t.text_secondary).child(label.clone()))
                            .child(div().flex_1())
                            .when(*collapsed, |this| {
                                this.child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(count_label(*files)))
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_folder(&path, cx)))
                            .into_any_element()
                    }
                    TreeRow::File { place, name, from, .. } => {
                        let place = *place;
                        let file = files.get(place)?;
                        let id = file.id;
                        let viewed = surface.is_viewed(id);
                        let view = self.surface.clone();
                        let (threads, to_check) = match &self.pr {
                            Some((pr, _)) => pr.read(cx).count_on(&file.display),
                            None => review.count_on(&file.display),
                        };
                        let badge = (threads > 0).then(|| {
                            let (threads_view, pr, path) =
                                (self.review.clone(), self.pr.as_ref().map(|(pr, _)| pr.clone()), file.display.to_string());
                            super::review::badge(("changes-tree-threads", index), threads, to_check, &t).on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                match &pr {
                                    Some(pr) => pr.update(cx, |pr, cx| pr.jump_first_in(&path, cx)),
                                    None => threads_view.update(cx, |review, cx| review.jump_first_in(&path, cx)),
                                }
                            })
                        });
                        line.id(("changes-tree-file", index))
                            // Level with the folder names: a file has no chevron.
                            .pl(px(indent + 18.))
                            .child(status_tile(file.status, &t).when(viewed, |this| this.opacity(0.6)))
                            .child(file_icon(Path::new(&*file.display), t.text_muted, &t).size(px(14.)).flex_none())
                            .child(
                                div()
                                    .flex_none()
                                    .max_w_full()
                                    .truncate()
                                    .text_color(if viewed { t.text_muted } else { t.text })
                                    .child(name.clone()),
                            )
                            .children(from.clone().map(|from| {
                                h_flex()
                                    .min_w_0()
                                    .gap(px(3.))
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .child(Icon::new(IconName::ArrowLeft).size(px(11.)).flex_none())
                                    .child(div().min_w_0().truncate().child(from))
                            }))
                            .child(div().flex_1().min_w(px(4.)))
                            .children(badge)
                            .children(file.counts.map(|file_counts| counts(file_counts.added, file_counts.removed, 11., &t)))
                            .child(
                                div()
                                    .id(("changes-tree-viewed", index))
                                    .flex_none()
                                    .size(px(18.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(5.))
                                    .hover(move |style| style.bg(hover))
                                    .child(if viewed {
                                        Icon::new(IconName::CircleCheck).size(px(13.)).text_color(t.status_done)
                                    } else {
                                        Icon::new(IconName::Circle).size(px(13.)).text_color(t.line_number)
                                    })
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(if viewed { "Look at this file again" } else { "Mark as viewed" }).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        view.update(cx, |surface, cx| surface.set_viewed(id, !viewed, cx));
                                    }),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.jump_to_place(place, cx)))
                            .into_any_element()
                    }
                };
                // The row's room across the panel, with a gap at each edge.
                Some(div().w_full().px(px(6.)).child(line).into_any_element())
            })
            .collect()
    }

    /// The panel: its header, the filter and the rows.
    pub(super) fn files_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let rows = self.tree_rows(cx);
        let top = self.surface.read(cx).in_view_places().0;
        self.follow_diff(&rows, top);
        let files = self.set.read(cx).files().len();
        let filter = self.tree.filter.read(cx).value();
        let filtering = !filter.is_empty();
        let typing = self.tree.filter.focus_handle(cx).is_focused(window);
        let any_open = rows.iter().any(|row| matches!(row, TreeRow::Folder { collapsed: false, .. }));
        let has_folders = filtering || !self.tree.collapsed.is_empty() || rows.iter().any(|row| matches!(row, TreeRow::Folder { .. }));

        // A click in the panel (its filter aside, which takes the caret)
        // gives the keys to the diff the panel steers: J, K, Enter and the
        // rest go on working after a file was picked or marked viewed.
        let header = h_flex()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus_surface(window, cx)))
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .pl(px(12.))
            .pr(px(8.))
            .gap(px(8.))
            .child(Icon::new(IconName::ListTree).size(px(14.)).text_color(t.text_secondary).flex_none())
            .child(div().font_weight(FontWeight::MEDIUM).text_size(px(13.)).child("Files"))
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(count_label(files)))
            .child(div().flex_1())
            .when(has_folders && !filtering, |this| {
                this.child(
                    icon_button(
                        "changes-tree-collapse",
                        if any_open { IconName::ListCollapse } else { IconName::ListTree },
                        if any_open { "Collapse every folder" } else { "Show every folder" },
                        &t,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.collapse_folders(cx))),
                )
            });

        let field = h_flex()
            .flex_none()
            .h(px(FILTER_HEIGHT))
            .mx(px(8.))
            .mb(px(6.))
            .pl(px(8.))
            .pr(px(5.))
            .gap(px(6.))
            .rounded(px(8.))
            .bg(t.shadow.opacity(0.4))
            .border_1()
            .border_color(if typing { t.accent_border } else { t.border })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.leave_filter(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.text_muted).flex_none())
            .child(div().flex_1().min_w_0().child(Input::new(&self.tree.filter).small().appearance(false).px_0().text_size(px(12.5))))
            .when(!filtering && !typing, |this| {
                this.child(
                    div()
                        .flex_none()
                        .h(px(18.))
                        .min_w(px(18.))
                        .px(px(5.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.))
                        .bg(t.text.opacity(0.06))
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.))
                        .text_color(t.text_muted)
                        .child("/"),
                )
            });

        let count = rows.len();
        let body = if count == 0 && filtering {
            div()
                .flex_1()
                .px(px(14.))
                .pt(px(8.))
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(format!("No file matches \u{201c}{filter}\u{201d}."))
                .into_any_element()
        } else {
            uniform_list("changes-tree-rows", count, cx.processor(|this, range: Range<usize>, _, cx| this.tree_range(range, cx)))
                .track_scroll(&self.tree.scroll)
                .flex_1()
                .min_h_0()
                .into_any_element()
        };

        v_flex()
            .id("changes-tree")
            .relative()
            .flex_none()
            .w(px(self.tree.width))
            .h_full()
            .border_r_1()
            .border_color(t.border)
            .child(header)
            .child(field)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus_surface(window, cx)))
                    .child(body),
            )
            .when(self.pr.is_none(), |this| {
                // The Threads list shares the column once there are threads
                // (a pull request's are on its lines and in its header).
                let any = !self.review.read(cx).review().threads().is_empty();
                let list = self.review.update(cx, |review, cx| review.list(window, cx));
                this.child(div().when(any, |this| this.flex_1()).when(!any, |this| this.flex_none().h(px(84.))).min_h_0().child(list))
            })
            .child(grip(&t))
            .into_any_element()
    }
}

/// The strip that drags the panel's width.
fn grip(t: &Tokens) -> impl IntoElement {
    let lit = t.accent.opacity(0.5);
    div()
        .id("changes-tree-grip")
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(-GRIP / 2.))
        .w(px(GRIP))
        .cursor_col_resize()
        .occlude()
        .child(div().absolute().top_0().bottom_0().left(px(GRIP / 2. - 1.)).w(px(1.)))
        .hover(move |style| style.bg(lit.opacity(0.25)))
        .on_drag(ResizeTree, |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        })
}
