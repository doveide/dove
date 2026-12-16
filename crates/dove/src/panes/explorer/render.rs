//! Drawing the tree: the project's row, the index's progress, the rows
//! (an entry, the name field, a name's error, a folder that can't be
//! read), the empty folder, and the overlays (the name field's hint, the
//! menu, the agent card).

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    input::{Input, InputState},
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    CONTEXT, CancelTree, CollapseOrParent, CopyEntries, CopyPath, CutEntries, DeleteEntry, DraggedEntries, EditTarget, ExpandOrChild,
    ExtendNext, ExtendPrevious, FileTree, INDENT, NewFile, NewFolder, OpenSelected, OpenToSide, PasteEntries, ROW_GAP, ROW_PAD,
    RenameEntry, RowKind, SearchInFolder, SelectNext, SelectPrevious, TreeEvent, card::DragGhost, git_letter,
};
use crate::{
    kit::{Role, role_icon, spinner},
    panes::{
        agents_panel::{self, CodeRef},
        file_icon, git_color, home_relative,
        sidebar::parts::{centred_state, hint, progress_bar, state_button, thousands},
    },
    theme::{Tokens, tokens, with_alpha},
};

impl FileTree {
    /// The folder a drop on row `ix` lands in: the folder itself, or the
    /// folder of a file.
    fn drop_folder(&self, ix: usize) -> Option<PathBuf> {
        let row = self.rows.get(ix)?;
        if row.is_dir && row.kind == RowKind::Entry { Some(row.path.clone()) } else { row.path.parent().map(Path::to_path_buf) }
    }

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        if let RowKind::NameError(reason) = &row.kind {
            return self.render_name_error(row.depth, reason.clone(), &t);
        }
        let unreadable = (row.is_dir && row.expanded)
            .then(|| self.children.get(&row.path).and_then(|listing| listing.as_ref().err().cloned()))
            .flatten();
        if let Some(error) = unreadable {
            return self.render_unreadable(ix, &row.path, &row.name, row.depth, error, &t, cx);
        }
        // The name field, in place of the name.
        let field = self
            .edit
            .as_ref()
            .filter(|edit| match &edit.target {
                EditTarget::New { .. } => row.kind == RowKind::NewName,
                EditTarget::Rename { path, .. } => &row.path == path,
            })
            .map(|edit| edit.input.clone());
        let pad = ROW_PAD + INDENT * row.depth as f32;
        let wrapper = div().id(("tree-row", ix)).w_full().h(px(t.tree_row() + ROW_GAP)).pb(px(ROW_GAP)).px(px(6.));
        if let Some(input) = field {
            return wrapper.child(self.render_field(&row, input, pad, &t)).into_any_element();
        }

        let selected = self.selection.contains(&row.path);
        // The row the keys are on, while the keys are in Files: ringed like
        // every control with keyboard focus ("Keyboard only, and screen
        // readers").
        let keyed = selected && self.focus_handle.is_focused(window);
        let hovered = self.hovered == Some(ix);
        // Rows being dragged, and items cut until they are pasted.
        let cut = self.clipped.as_ref().is_some_and(|clipped| clipped.cut && clipped.paths.iter().any(|path| row.path.starts_with(path)));
        let dimmed = cut || self.dragging.iter().any(|path| row.path.starts_with(path));
        let target = row.is_dir && self.drop_target.as_ref() == Some(&row.path);
        let project = self.deps.project.read(cx);
        let ignored = is_ignored(project, &row.path, row.is_dir);
        let muted = row.name.starts_with('.') || ignored;
        // A program or library: its format and size at the right ("PE ·
        // 360 KB"); a build's own output (ignored) and debug info, the size.
        let binary =
            (!row.is_dir && row.kind == RowKind::Entry).then(|| crate::panes::binary_meta::row_label(&row.path, ignored, cx)).flatten();
        let status = (!row.is_dir).then(|| self.statuses.get(&row.path).copied()).flatten();
        let changed = (row.is_dir && !row.expanded).then(|| self.changed_in.get(&row.path).copied()).flatten();
        // Settings › Appearance › Show which agent touched a file.
        let mark = if !t.agent_labels {
            None
        } else if row.is_dir {
            (!row.expanded).then(|| self.folder_marks.get(&row.path).copied()).flatten()
        } else {
            self.file_marks.get(&row.path).copied()
        };

        let lead: AnyElement = if row.is_dir {
            let (icon, size) = if row.expanded { (IconName::ChevronDown, 14.) } else { (IconName::ChevronRight, 12.) };
            Icon::new(icon).size(px(size)).text_color(t.text_muted).flex_none().into_any_element()
        } else {
            h_flex().flex_none().gap(px(6.)).child(div().w(px(12.))).child(file_type(&row.path, &t)).into_any_element()
        };
        let body = h_flex()
            .id(("tree-row-body", ix))
            .h(px(t.tree_row()))
            .w_full()
            .pl(px(pad))
            .pr(px(8.))
            .gap(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(if target { t.blue } else { transparent_black() })
            .when(target, |this| this.bg(with_alpha(t.blue, 0x2e)))
            .when(!target && selected, |this| this.bg(with_alpha(t.blue, 0x24)))
            .when(!target && !selected && hovered, |this| this.bg(t.veil(0x0a)))
            .when(dimmed, |this| this.opacity(0.4))
            .when(keyed, |this| this.shadow(crate::kit::focus_ring(&t)))
            .role(accesskit::Role::TreeItem)
            .aria_label(row.name.clone())
            .aria_selected(selected)
            .when(row.is_dir, |this| this.aria_expanded(row.expanded))
            // The tree keeps the keys; a screen reader follows the row they
            // are on (the last one picked).
            .when(self.selection.last() == Some(&row.path), |this| this.aria_active_descendant())
            .cursor_pointer()
            .child(lead)
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .line_height(px(16.))
                    .text_color(if muted { t.text_muted } else { t.text })
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .child(row.name.clone()),
            )
            .when_some(changed, |this, changed| {
                this.child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("{changed} changed")))
            })
            .child(div().flex_1())
            .when_some(binary, |this, label| {
                this.child(div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_faint).child(label))
            })
            .when_some(mark, |this, mark| this.child(self.render_mark(ix, mark.role, mark.mark, &t, cx)))
            .when_some(status, |this, kind| {
                this.child(
                    div()
                        .flex_none()
                        .w(px(11.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(git_color(kind, &t))
                        .text_center()
                        .child(git_letter(kind)),
                )
            });
        if row.kind != RowKind::Entry {
            return wrapper.child(body).into_any_element();
        }

        let path = row.path.clone();
        let is_dir = row.is_dir;
        let dragged: std::rc::Rc<[PathBuf]> = if selected && self.selection.len() > 1 {
            self.selected_entries().into_iter().map(|(path, _)| path).collect()
        } else {
            std::rc::Rc::from(vec![path.clone()])
        };
        let tree = cx.weak_entity();
        let blue = t.blue;
        let tint = with_alpha(t.blue, 0x2e);
        let folder = self.drop_folder(ix);
        let body = body
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(ix)
                } else if this.hovered == Some(ix) {
                    None
                } else {
                    this.hovered
                };
                if next != this.hovered {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                this.click_row(ix, event.modifiers(), event.click_count(), window, cx);
            }))
            .on_drag(DraggedEntries { paths: dragged, tree }, |drag, offset, _, cx| {
                let paths = drag.paths.clone();
                let _ = drag.tree.update(cx, |tree, cx| {
                    tree.dragging = paths.to_vec();
                    tree.card = None;
                    cx.notify();
                });
                cx.new(|_| DragGhost::new(drag.clone(), offset))
            })
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(tint).border_color(blue))
            .on_drag_move::<DraggedEntries>(cx.listener(move |this, event: &DragMoveEvent<DraggedEntries>, _, cx| {
                if !event.bounds.contains(&event.event.position) {
                    if this.drag_row == Some(ix) {
                        this.drag_row = None;
                    }
                    return;
                }
                this.drag_row = Some(ix);
                let target = this.drop_folder(ix);
                if this.drop_target != target {
                    this.drop_target = target;
                    this.ask_drop_imports(cx);
                    cx.notify();
                }
            }))
            .on_drop(cx.listener({
                let folder = folder.clone();
                move |this, drag: &DraggedEntries, window, cx| {
                    this.dragging.clear();
                    this.drop_target = None;
                    if let Some(folder) = folder.clone() {
                        let paths = drag.paths.to_vec();
                        this.move_into(&paths, folder, window, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                if let Some(folder) = folder.clone() {
                    this.copy_in(paths.paths().to_vec(), folder, window, cx);
                }
                cx.stop_propagation();
            }));
        wrapper
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if !this.selection.contains(&path) {
                        this.select_only(path.clone());
                    }
                    this.focus_handle.focus(window, cx);
                    let items = this.menu_items(Some((path.clone(), is_dir)), cx);
                    this.open_menu(items, event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(body)
            .into_any_element()
    }

    /// The agent's mark and name at a row's right ("✎ Parser"); hovering it
    /// opens the agent card, which hangs from the label's bottom left.
    fn render_mark(&self, ix: usize, role: Role, mark: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::<Pixels>::default()));
        let drawn = bounds.clone();
        let name = self.marks.get(mark).map_or_else(|| SharedString::new_static(role.label()), |mark| mark.name.clone());
        h_flex()
            .id(("tree-mark", ix))
            .relative()
            .flex_none()
            .gap(px(6.))
            .child(role_icon(role, if role == Role::Worker { 13. } else { 15. }, t))
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(name))
            .child(canvas(move |at, _, _| drawn.set(at), |_, _, _, _| {}).absolute().size_full())
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.hover_label(mark, *hovered, bounds.get().bottom_left(), cx);
            }))
            .into_any_element()
    }

    /// The row of a new item's or a rename's name field: the whole row is
    /// the field, the type's icon before the name.
    fn render_field(&self, row: &super::Row, input: Entity<InputState>, pad: f32, t: &Tokens) -> AnyElement {
        let error = self.edit.as_ref().is_some_and(|edit| edit.error.is_some());
        // A new file's type isn't settled while it's typed: a plain page.
        let icon: AnyElement = if row.is_dir {
            Icon::new(IconName::Folder).size(px(14.)).text_color(t.text_muted).into_any_element()
        } else if row.kind == RowKind::NewName {
            Icon::new(IconName::FileText).size(px(13.)).text_color(t.text_muted).into_any_element()
        } else {
            file_type(&row.path, t).into_any_element()
        };
        let bounds = self.field_bounds.clone();
        // As drawn, the field's icon sits where a row's chevron would.
        h_flex()
            .relative()
            .h(px(t.tree_row()))
            .w_full()
            .pl(px(pad))
            .pr(px(8.))
            .gap(px(6.))
            .rounded(px(6.))
            .bg(t.input_bg)
            .border_1()
            .border_color(if error { t.red } else { t.blue })
            .child(icon)
            .child(div().flex_1().min_w_0().child(Input::new(&input).small().appearance(false).px_0().text_size(px(13.))))
            .child(
                // Pinned to the row's edge: an absolute child without an
                // inset starts after the row's indent padding.
                canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {}).absolute().top_0().left_0().size_full(),
            )
            .into_any_element()
    }

    /// The row under a name field that says why the name can't be used.
    fn render_name_error(&self, depth: usize, reason: SharedString, t: &Tokens) -> AnyElement {
        div()
            .w_full()
            .h(px(t.tree_row() + ROW_GAP))
            .pb(px(ROW_GAP))
            .px(px(6.))
            .child(
                h_flex()
                    .h(px(t.tree_row()))
                    .pl(px(ROW_PAD + INDENT * depth as f32 + 18.))
                    .pr(px(8.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(with_alpha(t.red, 0x14))
                    .text_size(px(11.5))
                    .text_color(t.red)
                    .child(Icon::new(IconName::CircleAlert).size(px(12.)).flex_none())
                    .child(div().flex_1().min_w_0().truncate().child(reason)),
            )
            .into_any_element()
    }

    /// A folder that can't be read: its row says so, why, and offers Retry,
    /// Details (the system's own words) and How to fix.
    #[allow(clippy::too_many_arguments, reason = "one row's parts, passed once")]
    fn render_unreadable(
        &self,
        ix: usize,
        path: &Path,
        name: &SharedString,
        depth: usize,
        error: super::ReadError,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pad = ROW_PAD + INDENT * depth as f32;
        let details = self.details.contains(path);
        let (toggle, retry, details_path, fix) = (path.to_path_buf(), path.to_path_buf(), path.to_path_buf(), path.to_path_buf());
        let sentence = error.sentence();
        let prompt = format!("dove can't read the folder {} in my project: \"{}\". How do I fix that?", path.display(), error.text);
        div()
            .id(("tree-row", ix))
            .w_full()
            .pb(px(ROW_GAP))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(4.))
                    .pt(px(3.))
                    .pb(px(6.))
                    .pl(px(6. + pad))
                    .pr(px(10.))
                    .bg(with_alpha(t.red, 0x12))
                    .child(
                        h_flex()
                            .id(("tree-unreadable", ix))
                            .h(px(20.))
                            .gap(px(7.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(&toggle, cx)))
                            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                            .child(div().flex_shrink(1.).min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(name.clone()))
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.5)).text_color(t.red).child("can't read")),
                    )
                    .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_secondary).child(sentence))
                    .when(details, |this| {
                        this.child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(10.5))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(format!("{}\n{}", path.display(), error.text)),
                        )
                    })
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .pl(px(19.))
                            .child(
                                link(("tree-retry", ix), "Retry", t.blue)
                                    .on_click(cx.listener(move |this, _, _, cx| this.retry(&retry, cx))),
                            )
                            .child(link(("tree-details", ix), if details { "Hide details" } else { "Details" }, t.text_secondary).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if !this.details.remove(&details_path) {
                                        this.details.insert(details_path.clone());
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(
                                h_flex()
                                    .id(("tree-fix", ix))
                                    .gap(px(4.))
                                    .cursor_pointer()
                                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                                    .child(div().text_size(px(12.)).text_color(t.purple).child("How to fix"))
                                    .on_click(move |_, window, cx| {
                                        let code = CodeRef { path: fix.clone(), lines: None, text: None };
                                        agents_panel::ask(prompt.clone(), Some(code), window, cx);
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The project's row: its name in caps and where it is. Open (a
    /// chevron, brighter) while the tree is empty or still being read.
    fn render_root(&self, open: bool, t: &Tokens, cx: &App) -> impl IntoElement + use<> {
        let project = self.deps.project.read(cx);
        h_flex()
            .flex_none()
            .h(px(26.))
            .px(px(12.))
            .gap(px(6.))
            .when(open, |this| this.child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted)))
            .child(
                // The design spaces the caps 0.6px apart; GPUI has no letter
                // spacing, so each letter is its own box.
                h_flex()
                    .flex_none()
                    .gap(px(0.6))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if open { t.text_secondary } else { t.text_muted })
                    .children(project.name().to_uppercase().chars().map(|letter| div().child(SharedString::from(letter.to_string())))),
            )
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_faint).child(home_relative(&written(project.root()))))
    }

    /// While the index is read: how many files so far, and how far along.
    fn render_reading(&self, t: &Tokens, cx: &App) -> impl IntoElement + use<> {
        let (read, last) = self.deps.project.read(cx).index_progress();
        let done = last.map(|last| (read as f32 / last.max(1) as f32).min(0.99));
        v_flex()
            .flex_none()
            .gap(px(6.))
            .pt(px(6.))
            .px(px(12.))
            .pb(px(10.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(spinner(13., t.text_secondary))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!("Reading {} files", thousands(read))))
                    .child(div().flex_1())
                    .when_some(done, |this, done| {
                        this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{}%", (done * 100.).round() as u32)))
                    }),
            )
            .child(progress_bar(done.unwrap_or(0.), 3., true, t))
            .map(|this| {
                let skipped = self.skipped(cx);
                if skipped.is_empty() {
                    return this;
                }
                this.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(t.text_muted)
                        .child(format!("Skipping {} (from .gitignore)", super::and_list(&skipped))),
                )
            })
    }

    /// While a big project is read and nothing is opened yet: its
    /// top-level folders at once, skeleton rows for the rest.
    fn render_reading_rows(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let root = self.root(cx);
        let skipped = self.skipped(cx);
        let folders: Vec<(usize, PathBuf, SharedString, bool)> = self
            .children
            .get(&root)
            .and_then(|listing| listing.as_ref().ok())
            .map(|entries| {
                let mut folders: Vec<(usize, PathBuf, SharedString, bool)> = entries
                    .iter()
                    .filter(|entry| entry.is_dir)
                    .enumerate()
                    .map(|(ix, entry)| (ix, entry.path.clone(), entry.name.clone(), skipped.contains(&entry.name)))
                    .collect();
                // The folders reading skips go last, greyed.
                folders.sort_by_key(|(_, _, _, skipped)| *skipped);
                folders
            })
            .unwrap_or_default();
        // (chevron, indent, bar width): what the design's unread rows look like.
        let skeleton = [
            (true, 26., 90.),
            (true, 26., 120.),
            (false, 26., 70.),
            (false, 26., 110.),
            (false, 12., 80.),
            (false, 12., 100.),
            (false, 12., 60.),
        ];
        v_flex()
            .children(folders.into_iter().map(|(ix, path, name, skipped)| {
                h_flex()
                    .id(("tree-reading-folder", ix))
                    .h(px(24.))
                    .pl(px(12.))
                    .pr(px(10.))
                    .gap(px(7.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x0a)))
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(if skipped { t.text_faint } else { t.text_muted }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(if skipped { t.text_faint } else { t.text })
                            .child(name),
                    )
                    .when(skipped, |this| this.child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child("skipped")))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(&path, cx)))
            }))
            .children(skeleton.into_iter().enumerate().map(|(ix, (chevron, indent, width))| {
                h_flex()
                    .h(px(24.))
                    .pl(px(indent))
                    .pr(px(10.))
                    .gap(px(7.))
                    .child(if chevron {
                        Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_faint).into_any_element()
                    } else {
                        div().flex_none().w(px(14.)).into_any_element()
                    })
                    .child(crate::kit::skeleton_veiled(("tree-skeleton", ix * 2), px(14.).into(), 12., 0x12, t, cx))
                    .child(crate::kit::skeleton(("tree-skeleton", ix * 2 + 1), px(width).into(), 9., t, cx))
            }))
    }

    /// An empty project: a new file or folder.
    fn render_empty(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let read_only = self.read_only(cx);
        let mut actions = h_flex().gap(px(8.)).pt(px(4.));
        if !read_only {
            for (id, icon, label, folder) in [
                ("tree-empty-new-file", IconName::Plus, "New file", false),
                ("tree-empty-new-folder", IconName::FolderPlus, "New folder", true),
            ] {
                actions = actions.child(state_button(
                    id,
                    Some(icon),
                    label,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        let root = this.root(cx);
                        this.start_new(root, folder, window, cx);
                    }),
                ));
            }
        }
        centred_state(
            Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.text_secondary).into_any_element(),
            "This folder is empty",
            if read_only { "Nothing here yet." } else { "Add a file or a folder." },
            vec![actions.into_any_element()],
            t,
        )
    }

    /// The name field's hint, floating under it.
    fn render_hint(&self, t: &Tokens, cx: &App) -> Option<AnyElement> {
        let edit = self.edit.as_ref()?;
        if edit.error.is_some() {
            return None;
        }
        let bounds = self.field_bounds.get()?;
        let project = self.deps.project.read(cx);
        let chip = match &edit.target {
            EditTarget::New { parent, .. } => {
                // The folder's last two parts, as the Search and Outline
                // show a file's folder ("dove-git/src").
                let place = project
                    .relative(parent)
                    .filter(|place| !place.is_empty())
                    .map(|place| crate::panes::sidebar::outline::short_dir(&format!("{place}/")))
                    .unwrap_or_else(|| project.name().to_string());
                hint(Some("Enter"), format!("create in {place}"), Some("· Esc cancel".into()), t)
            }
            EditTarget::Rename { .. } => {
                let typed = edit.input.read(cx).value();
                let updates = edit
                    .imports
                    .as_ref()
                    .filter(|(name, _)| *name == typed)
                    .and_then(|(_, edits)| crate::lsp::file_renames::imports_label(edits.places()));
                match updates {
                    Some(updates) => hint(Some("Enter"), format!("renames and {updates}"), None, t),
                    None => hint(Some("Enter"), "renames", Some("· Esc cancel".into()), t),
                }
            }
        };
        Some(
            deferred(anchored().position(point(bounds.left() + px(34.), bounds.bottom() + px(4.))).child(chip))
                .with_priority(1)
                .into_any_element(),
        )
    }
}

/// A file's type icon in its 16px box.
fn file_type(path: &Path, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded(px(4.))
        .child(file_icon(path, t.text_muted, t).size(px(14.)))
}

/// Whether `path` is left out of the project's index (git ignores it):
/// a file the index doesn't have, a folder none of its files is in.
fn is_ignored(project: &crate::project::Project, path: &Path, is_dir: bool) -> bool {
    if project.is_indexing() {
        return false;
    }
    let Some(relative) = project.relative(path) else {
        return false;
    };
    let files = project.files();
    if is_dir {
        let prefix = format!("{relative}/");
        let at = files.partition_point(|file| file.as_str() < prefix.as_str());
        !files.get(at).is_some_and(|file| file.starts_with(&prefix))
    } else {
        files.binary_search(&relative).is_err()
    }
}

/// A clickable word.
fn link(id: (&'static str, usize), label: &'static str, color: Hsla) -> Stateful<Div> {
    div().id(id).cursor_pointer().text_size(px(12.)).text_color(color).child(label)
}

impl Render for FileTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // A drag let go outside the tree leaves nothing dimmed.
        if !self.dragging.is_empty() && !cx.has_active_drag() {
            self.dragging.clear();
            self.drop_target = None;
        }
        let root = self.root(cx);
        let empty = self.rows.is_empty() && matches!(self.children.get(&root), Some(Ok(entries)) if entries.is_empty());
        let indexing = self.deps.project.read(cx).is_indexing();
        let empty_view = empty.then(|| self.render_empty(&t, cx).into_any_element());
        // No folder opened by hand yet while a big project is read: the
        // design's reading rows (revealing the file in front doesn't count).
        let reading = indexing && !empty && !self.opened_by_hand && self.edit.is_none();
        let reading_view = reading.then(|| self.render_reading_rows(&t, cx).into_any_element());
        let hint = self.render_hint(&t, cx);
        let card = self.render_card(cx);
        let menu = self.menu.as_ref().map(|(menu, _)| crate::kit::menu_overlay(menu, cx));
        let area_root = root.clone();
        let drop_root = root.clone();
        let tint = with_alpha(t.blue, 0x14);

        let tree = v_flex()
            .id("dove-file-tree")
            .role(accesskit::Role::Tree)
            .aria_label("Files")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &NewFile, window, cx| this.new_at_selection(false, window, cx)))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| this.new_at_selection(true, window, cx)))
            .on_action(cx.listener(|this, _: &RenameEntry, window, cx| {
                if this.edit.is_none()
                    && let Some((path, is_dir)) = this.current()
                {
                    this.start_rename(path, is_dir, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteEntry, window, cx| {
                if this.edit.is_none() {
                    let picked = this.selected_entries();
                    this.delete(picked, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenToSide, window, cx| {
                // Ctrl+Enter in the name field is the field's.
                if this.edit.is_none()
                    && let Some((path, false)) = this.current()
                {
                    this.open_to_side(path, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| {
                let paths: Vec<PathBuf> = this.selected_entries().into_iter().map(|(path, _)| path).collect();
                this.copy_paths(&paths, false, cx);
            }))
            .on_action(cx.listener(|this, _: &CutEntries, _, cx| {
                if this.edit.is_none() {
                    let paths = this.selected_entries().into_iter().map(|(path, _)| path).collect();
                    this.clip(paths, true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyEntries, _, cx| {
                if this.edit.is_none() {
                    let paths = this.selected_entries().into_iter().map(|(path, _)| path).collect();
                    this.clip(paths, false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PasteEntries, window, cx| {
                if this.edit.is_none() {
                    let folder = this.target_folder(cx);
                    this.paste_into(folder, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SearchInFolder, _, cx| {
                let folder = this.target_folder(cx);
                cx.emit(TreeEvent::SearchIn(folder));
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(-1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| this.step(-1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.step(1, true, cx)))
            .on_action(cx.listener(|this, _: &CollapseOrParent, _, cx| this.collapse_or_parent(cx)))
            .on_action(cx.listener(|this, _: &ExpandOrChild, _, cx| this.expand_or_child(cx)))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                // The name field's Enter reaches the tree too (a one-line
                // field passes it on): it is the field's, which makes the
                // item or says why it can't, and must not open the selection.
                if this.edit.is_some() {
                    return;
                }
                if let Some(ix) = this.selection.last().and_then(|path| this.row_of(path)) {
                    this.activate(ix, false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelTree, window, cx| this.cancel(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let modifiers = &event.keystroke.modifiers;
                if this.edit.is_some() || modifiers.control || modifiers.alt || modifiers.platform {
                    return;
                }
                if let Some(typed) = event.keystroke.key_char.as_deref()
                    && this.type_ahead(typed, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .child(self.render_root(empty || reading, &t, cx))
            .when(indexing, |this| this.child(self.render_reading(&t, cx)))
            .child(
                // The area under the rows is the folder itself: its
                // right-click menu makes things at the top level, and a drop
                // there moves into it.
                div()
                    .id("tree-area")
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            let items = this.menu_items(None, cx);
                            this.open_menu(items, event.position, window, cx);
                        }),
                    )
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(tint))
                    .on_drag_move::<DraggedEntries>(cx.listener(move |this, event: &DragMoveEvent<DraggedEntries>, _, cx| {
                        // Off every row (below the last): the project folder.
                        let target = Some(area_root.clone());
                        if event.bounds.contains(&event.event.position) && this.drag_row.is_none() && this.drop_target != target {
                            this.drop_target = target;
                            this.ask_drop_imports(cx);
                            cx.notify();
                        }
                    }))
                    .on_drop(cx.listener({
                        let root = drop_root.clone();
                        move |this, drag: &DraggedEntries, window, cx| {
                            this.dragging.clear();
                            this.drop_target = None;
                            let paths = drag.paths.to_vec();
                            this.move_into(&paths, root.clone(), window, cx);
                        }
                    }))
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        this.copy_in(paths.paths().to_vec(), drop_root.clone(), window, cx);
                    }))
                    .children(empty_view)
                    .children(reading_view)
                    .when(!empty && !reading, |this| {
                        this.child(
                            list(self.list.clone(), cx.processor(|this, ix: usize, window, cx| this.render_row(ix, window, cx)))
                                .size_full()
                                // Room for the first and last rows' focus ring
                                // (drawn outside the row), which the list clips.
                                .pt(px(4.))
                                .pb(px(4.)),
                        )
                    }),
            )
            .children(hint)
            .children(card);
        // The menu sits outside the tree's key context: the tree binds Esc,
        // Enter and the arrows, which are the menu's keys while it is open.
        div().size_full().child(tree).children(menu)
    }
}

/// A path as people write it, without Windows' verbatim prefix: a folder
/// opened over the network is `\\?\UNC\server\share\…` once resolved.
fn written(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn network_and_verbatim_roots_read_as_written() {
        assert_eq!(written(Path::new(r"\\?\UNC\localhost\C$\code\dove")), Path::new(r"\\localhost\C$\code\dove"));
        assert_eq!(written(Path::new(r"\\?\D:\code\dove")), Path::new(r"D:\code\dove"));
        assert_eq!(written(Path::new(r"C:\code\dove")), Path::new(r"C:\code\dove"));
    }
}
