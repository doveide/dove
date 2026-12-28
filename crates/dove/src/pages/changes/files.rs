//! The left column: the branch and Push, Your changes (staged file by file,
//! with Open, Undo and Stage on the hovered row and everything for a file on
//! its right-click), the agents' changes not kept yet by task, the tasks
//! ready to review, what the last action did, and the commit box.

use std::path::PathBuf;

use dove_git::ChangeKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Banner, ChangesPage, Group, Pick,
    menu::{Item, Row},
    model::{self, Mine, Staged},
    sight::Sight,
};
use crate::{
    changes::ChangeFile,
    kit::{Control as _, role_icon, section_label, skeleton_veiled},
    panes::file_icon,
    tasks::Column,
    theme::{Tokens, tokens, with_alpha},
};

/// Height of one file row (26px) plus its 1px bottom gap.
const FILE_ROW_STRIDE: f32 = 27.;
/// Approximate height of a section header above windowed rows.
const SECTION_HEADER: f32 = 30.;
/// Overscan above and below the viewport so wheel easing stays smooth.
const FILES_OVERSCAN: f32 = 400.;

impl ChangesPage {
    pub(super) fn render_files(&mut self, groups: &[Group], mine: &[Mine], window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let ready: Vec<&Group> = groups.iter().filter(|group| group.task.column == Column::ReadyToReview).collect();
        let waiting: Vec<&Group> = groups.iter().filter(|group| group.task.column != Column::ReadyToReview).collect();
        let checking = self.deps.project.read(cx).git().is_none();
        let scrolled = -f32::from(self.files_scroll.offset().y);
        let viewport_h = f32::from(window.viewport_size().height);
        let mut list = div().id("changes-files").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.files_scroll);
        if checking {
            list = list.child(self.render_checking(&t, cx));
        }
        if let Some(lock) = self.snapshot.as_ref().and_then(|snapshot| snapshot.lock) {
            list = list.child(self.render_locked(lock, &t, cx));
        }
        if self.push_rejected {
            list = list.child(self.render_rejected(&t, cx));
        }
        let dim = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.lock.is_some());
        list = list.child(self.render_mine(mine, checking, dim, scrolled, viewport_h, &t, window, cx));
        if !checking && (!waiting.is_empty() || mine.is_empty()) {
            let agents_offset = SECTION_HEADER + mine.len() as f32 * FILE_ROW_STRIDE;
            list = list.child(self.render_agents(&waiting, scrolled - agents_offset, viewport_h, &t, cx));
        }
        let held = self.held_merges(cx);
        if !held.is_empty() {
            let any_conflict = held.iter().any(|(_, item)| !item.clean);
            let tone = if any_conflict { t.red } else { t.yellow };
            list = list
                .child(section(section_label("Held worker changes", tone), None))
                .children(held.into_iter().map(|(session, item)| self.render_held_merge(&session, &item, &t, cx)));
        }
        if !ready.is_empty() {
            list = list
                .child(section(section_label("Ready to review", t.green), None))
                .children(ready.iter().map(|group| self.render_ready(group, &t, cx)));
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.chrome_bg)
            .child(self.render_branch_header(true, &t, cx))
            .child(list)
            .children(self.render_banner(&t, cx))
            .child(self.render_commit_box(mine, window, cx))
            .into_any_element()
    }

    /// The branch and Push (`push`: whether Push shows).
    pub(super) fn render_branch_header(&self, push: bool, t: &Tokens, cx: &mut Context<Self>) -> Div {
        // While the first status runs, the branch from the history read.
        let branch = self
            .deps
            .project
            .read(cx)
            .git()
            .map(|git| git.branch.name.clone())
            .or_else(|| self.snapshot.as_ref().and_then(|snapshot| snapshot.refs.head_branch.clone()))
            .unwrap_or_default();
        let count = self.snapshot.as_ref().map_or(0, |snapshot| snapshot.push);
        let rejected = self.push_rejected;
        let busy = self.busy.clone();
        let label: SharedString = match &busy {
            Some(busy) if busy.starts_with("Push") => busy.clone(),
            _ if count > 0 => format!("Push {count}").into(),
            _ => "Push".into(),
        };
        let lit = self.pushed_hint && count > 0 && !rejected;
        let button = div()
            .id("changes-push")
            .control(accesskit::Role::Button, label.clone(), t)
            .aria_disabled(count == 0 || busy.is_some())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .px(px(9.))
            .h(px(if lit { 21. } else { 23. }))
            .rounded(px(6.))
            .text_size(px(12.))
            .map(|this| {
                if lit {
                    this.bg(t.accent).text_color(t.on_accent).font_weight(FontWeight::SEMIBOLD)
                } else if rejected {
                    this.border_1().border_color(with_alpha(t.red, 0x80)).text_color(t.red)
                } else {
                    this.border_1().border_color(t.border_strong).text_color(t.text)
                }
            })
            .when(count == 0 || busy.is_some(), |this| this.opacity(0.5))
            .when(count > 0 && busy.is_none(), |this| {
                this.cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(cx.listener(|this, _, window, cx| this.push(window, cx)))
            })
            .child(Icon::new(IconName::ArrowUp).size(px(14.)).text_color(if lit {
                t.on_accent
            } else if rejected {
                t.red
            } else {
                t.text
            }))
            .child(label);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .pl(px(14.))
            .pr(px(10.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
            .child(
                div().flex_1().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(branch),
            )
            .when(push, |this| this.child(button))
    }

    /// Your changes: the section, its rows, or what to say when there are
    /// none.
    #[allow(clippy::too_many_arguments)] // Renders the windowed section from its scroll geometry and GPUI context.
    fn render_mine(
        &mut self,
        mine: &[Mine],
        checking: bool,
        dim: bool,
        scrolled: f32,
        viewport_h: f32,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = if checking { "Your changes".to_string() } else { format!("Your changes · {}", mine.len()) };
        let has_unstaged = mine.iter().any(|file| file.staged != Staged::All);
        // Nothing can be staged while another program holds the index.
        let stage_all = (has_unstaged && !dim).then(|| {
            link("changes-stage-all", "Stage all", t.blue, t, cx.listener(|this, _, window, cx| this.stage_all_unstaged(window, cx)))
                .into_any_element()
        });
        let mut column = div().flex().flex_col().child(section(section_label(label, t.text_muted).pt(px(0.5)), stage_all));
        if checking {
            return column.child(div().flex().flex_col().children([120., 90., 140.].into_iter().enumerate().map(|(ix, width)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .px(px(14.))
                    .child(skeleton_veiled(("changes-skeleton-a", ix), px(14.).into(), 14., 0x12, t, cx))
                    .child(skeleton_veiled(("changes-skeleton-b", ix), px(width).into(), 9., 0x12, t, cx))
                    .child(div().flex_1())
                    .child(skeleton_veiled(("changes-skeleton-c", ix), px(30.).into(), 8., 0x0d, t, cx))
            })));
        }
        if mine.is_empty() {
            return column.child(empty_note(
                IconName::CircleCheck,
                with_alpha(t.green, 0x1f),
                t.green,
                "Nothing to commit",
                "Your files match the last commit on this branch.",
                220.,
                t,
            ));
        }
        let mut sight = Sight::new(scrolled - SECTION_HEADER, viewport_h, FILES_OVERSCAN);
        let seen = sight.rows_in_sight(mine.len(), FILE_ROW_STRIDE);
        for file in &mine[seen.clone()] {
            sight.push(
                FILE_ROW_STRIDE,
                div().flex_none().h(px(FILE_ROW_STRIDE)).pb(px(1.)).child(self.render_mine_row(file, t, window, cx)).into_any_element(),
            );
        }
        sight.skip((mine.len() - seen.end) as f32 * FILE_ROW_STRIDE);
        let rows = div().flex().flex_col().px(px(6.)).when(dim, |this| this.opacity(0.5)).children(sight.into_rows());
        column = column.child(rows);
        column
    }

    fn render_mine_row(&mut self, file: &Mine, t: &Tokens, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (name, folder) = model::name_and_folder(&file.path);
        let id: SharedString = format!("mine:{}", file.path).into();
        let selected = matches!(&self.picked, Some(Pick::Mine(path)) if *path == file.path) && matches!(self.mode, super::Mode::Changes);
        // A menu or dialog open over the list takes the hover (the design
        // shows the row plain under them).
        let hovered = self.hovered_file.as_ref() == Some(&id) && self.menu.is_none() && self.dialog.is_none();
        let arrived = self.arrived.contains_key(&file.path);
        let blocks = (file.staged == Staged::Partly)
            .then(|| self.snapshot.as_ref().and_then(|snapshot| snapshot.blocks.get(&file.path).copied()))
            .flatten();
        let path = file.path.clone();
        let absolute = self.root.as_ref().map(|root| root.join(&file.path)).unwrap_or_default();
        let staged = file.staged;
        let checkbox = checkbox(staged, t)
            .id(SharedString::from(format!("{id}:check")))
            .control(accesskit::Role::CheckBox, format!("Stage {}", file.path), t)
            .aria_toggled(match staged {
                Staged::All => accesskit::Toggled::True,
                Staged::Partly => accesskit::Toggled::Mixed,
                Staged::No => accesskit::Toggled::False,
            })
            .cursor_pointer()
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, window, cx| this.set_staged(path.clone(), staged != Staged::All, window, cx)
            }));
        let tools = hovered.then(|| {
            let (open, undo, stage) = (absolute.clone(), path.clone(), path.clone());
            let (added, removed) = (file.added, file.removed);
            div()
                .flex()
                .flex_none()
                .gap(px(7.))
                .child(icon_button(
                    ("changes-row-open", 0usize),
                    IconName::FileText,
                    13.,
                    "Open file",
                    None,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| this.open_in_editor(open.clone(), 0, window, cx)),
                ))
                .child(icon_button(
                    ("changes-row-undo", 0usize),
                    IconName::Undo2,
                    11.,
                    "Undo changes",
                    None,
                    false,
                    t,
                    cx.listener(move |this, event: &ClickEvent, _, cx| {
                        // Under the row, reaching back over the names, as the
                        // design places it.
                        let at = event.position();
                        this.dialog = Some(super::Dialog::UndoMine {
                            path: undo.clone(),
                            added,
                            removed,
                            at: point(at.x - px(126.), at.y + px(18.)),
                        });
                        cx.notify();
                    }),
                ))
                .child(icon_button(
                    ("changes-row-stage", 0usize),
                    if staged == Staged::All { IconName::Minus } else { IconName::Plus },
                    15.,
                    if staged == Staged::All { "Unstage" } else { "Stage" },
                    Some("Space"),
                    true,
                    t,
                    cx.listener(move |this, _, window, cx| this.set_staged(stage.clone(), staged != Staged::All, window, cx)),
                ))
        });
        let menu_path = path.clone();
        let (comment_count, comment_to_check) = super::comments::file_badge_counts(None, self.root.as_deref(), &file.path, cx);
        div()
            .id(id.clone())
            .control(accesskit::Role::ListItem, file.path.clone(), t)
            .aria_selected(selected)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(7.))
            .h(px(26.))
            .pl(px(10.))
            .pr(px(if hovered { 8. } else { 10. }))
            .rounded(px(6.))
            .cursor_pointer()
            .map(|this| {
                // Just kept: the pink tint shows where the files went, even
                // on the open one (the design's "Kept" state).
                if arrived {
                    this.bg(with_alpha(t.pink, 0x1a))
                } else if selected {
                    this.bg(with_alpha(t.blue, 0x24))
                } else if hovered {
                    this.bg(t.surface_subtle)
                } else {
                    this
                }
            })
            .on_hover(cx.listener({
                let id = id.clone();
                move |this, hovered: &bool, _, cx| {
                    let next = if *hovered {
                        Some(id.clone())
                    } else if this.hovered_file.as_ref() == Some(&id) {
                        None
                    } else {
                        return;
                    };
                    if this.hovered_file != next {
                        this.hovered_file = next;
                        cx.notify();
                    }
                }
            }))
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, _, cx| this.pick(Pick::Mine(path.clone()), cx)
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_mine_menu(menu_path.clone(), staged, event.position, cx);
                    cx.stop_propagation();
                }),
            )
            .child(checkbox)
            .child(file_icon(&PathBuf::from(&file.path), t.text_secondary, t).size(px(14.)))
            .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(name))
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
            .when_some(blocks, |this, (staged, total)| {
                this.child(div().flex_none().text_size(px(11.5)).text_color(t.blue).child(format!("{staged} of {total} blocks")))
            })
            .child(div().flex_1())
            .when(comment_count > 0 && tools.is_none(), |this| {
                this.child(super::comments::file_comment_badge(comment_count, comment_to_check, t))
            })
            .map(|this| match tools {
                Some(tools) => this.child(tools),
                None => this.child(letter(file.kind, t)),
            })
            .into_any_element()
    }

    /// Everything for one of your files (right-click).
    fn open_mine_menu(&mut self, path: String, staged: Staged, at: Point<Pixels>, cx: &mut Context<Self>) {
        let absolute = self.root.as_ref().map(|root| root.join(&path)).unwrap_or_default();
        let (added, removed) =
            self.deps.project.read(cx).git().and_then(|git| git.files.iter().find(|file| file.path == path)).map_or((0, 0), |file| {
                (file.staged_stat.added + file.unstaged_stat.added, file.staged_stat.deleted + file.unstaged_stat.deleted)
            });
        let (open, show, stage, ask, give, copy, files, ignore, undo) = (
            absolute.clone(),
            path.clone(),
            path.clone(),
            path.clone(),
            path.clone(),
            absolute.clone(),
            absolute.clone(),
            path.clone(),
            path.clone(),
        );
        let stage_label = if staged == Staged::All { "Unstage" } else { "Stage" };
        let rows = vec![
            Row::Item(
                Item::new("Open file", move |this, _, window, cx| this.open_in_editor(open.clone(), 0, window, cx))
                    .icon(IconName::FileText, 13.),
            ),
            Row::Item(
                Item::new("Show changes", move |this, _, _, cx| this.pick(Pick::Mine(show.clone()), cx)).icon(IconName::GitCompare, 12.),
            ),
            Row::Item(
                Item::new(stage_label, move |this, _, window, cx| this.set_staged(stage.clone(), staged != Staged::All, window, cx))
                    .icon(if staged == Staged::All { IconName::Minus } else { IconName::Plus }, 15.)
                    .keys("Space"),
            ),
            Row::Sep,
            Row::Item(
                Item::new("Ask AI about these changes", move |this, _, window, cx| this.ask_about_file(ask.clone(), window, cx))
                    .icon(IconName::Sparkles, 13.)
                    .color(|t| t.purple),
            ),
            Row::Item(
                Item::new("Give to an agent", move |this, at, _, cx| this.open_give_menu(give.clone(), at, cx))
                    .icon(IconName::Bot, 19.)
                    .submenu(),
            ),
            Row::Sep,
            Row::Item(
                Item::new("Copy path", move |_, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string_lossy().into_owned()))
                })
                .icon(IconName::Copy, 13.),
            ),
            Row::Item(
                Item::new("Show in Files", move |this, _, window, cx| this.show_in_files(files.clone(), window, cx))
                    .icon(IconName::FolderOpen, 14.),
            ),
            Row::Item(Item::new("Add to .gitignore", move |this, _, window, cx| this.ignore(ignore.clone(), window, cx))),
            Row::Sep,
            Row::Item(
                Item::new("Undo changes\u{2026}", move |this, at, _, cx| {
                    this.dialog = Some(super::Dialog::UndoMine { path: undo.clone(), added, removed, at });
                    cx.notify();
                })
                .icon(IconName::Undo2, 11.)
                .color(|t| t.red),
            ),
        ];
        // Just below and right of the pointer, as the design draws it.
        self.open_menu(point(at.x + px(4.), at.y + px(6.)), 250., rows, cx);
    }

    /// Give to an agent ›: a new task about the file, for a Worker.
    fn open_give_menu(&mut self, path: String, at: Point<Pixels>, cx: &mut Context<Self>) {
        let (fix, finish, test) = (path.clone(), path.clone(), path);
        let rows = vec![
            Row::Item(Item::new("Finish these changes", move |this, _, window, cx| this.give(format!("Finish my uncommitted changes to {finish}: look at its diff (`git diff HEAD -- {finish}`) and complete what it started."), window, cx)).icon(IconName::Pencil, 13.)),
            Row::Item(Item::new("Review these changes", move |this, _, window, cx| this.give(format!("Review my uncommitted changes to {fix} (`git diff HEAD -- {fix}`) and tell me what is wrong or missing. Don't edit anything."), window, cx)).icon(IconName::Eye, 14.)),
            Row::Item(Item::new("Write tests for them", move |this, _, window, cx| this.give(format!("Write tests for my uncommitted changes to {test} (`git diff HEAD -- {test}`), then run them."), window, cx)).icon(IconName::FlaskConical, 14.)),
        ];
        self.open_menu(point(at.x + px(120.), at.y - px(10.)), 220., rows, cx);
    }

    /// Start a task with `prompt`.
    pub(super) fn give(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
        });
    }

    /// Ask AI about your uncommitted changes to `path`.
    fn ask_about_file(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.give(format!("Explain my uncommitted changes to {path} (`git diff HEAD -- {path}`): what they do and anything that looks wrong. Don't edit anything."), window, cx);
    }

    fn show_in_files(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.pin_files(&path, window, cx));
        });
    }

    fn ignore(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run_git(
            "Ignoring",
            move |root| dove_git::sync::ignore(&root, &path),
            |_, result, window, cx| {
                if let Err(error) = result {
                    Self::fail(window, cx, format!("{error:#}"));
                }
            },
            window,
            cx,
        );
    }

    /// From agents · not kept yet: each task's files.
    fn render_agents(&mut self, groups: &[&Group], scrolled: f32, viewport_h: f32, t: &Tokens, cx: &mut Context<Self>) -> Div {
        if groups.is_empty() {
            return div()
                .flex()
                .flex_col()
                .child(section(section_label("From agents · 0", t.text_muted), None))
                .child(div().px(px(14.)).text_size(px(12.)).text_color(t.text_muted).child("No agent changes waiting."));
        }
        let mut column = div().flex().flex_col().child(section(section_label("From agents · not kept yet", t.pink), None));
        let mut offset = SECTION_HEADER;
        for group in groups {
            let keep = (*group).clone();
            let mut rows = div().flex().flex_col().pt(px(2.)).pb(px(4.)).px(px(6.)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .py(px(4.))
                    .px(px(10.))
                    .child(role_icon(group.role, 13., t))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(group.task.title.clone()),
                    )
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(group.role.label()))
                    .child(div().flex_1())
                    .child(link(
                        SharedString::from(format!("changes-keep-all-{}", group.task.session.entity_id())),
                        "Keep all",
                        t.blue,
                        t,
                        cx.listener(move |this, _, _, cx| this.keep_group(&keep, cx)),
                    )),
            );
            offset += 30.;
            let mut sight = Sight::new(scrolled - offset, viewport_h, FILES_OVERSCAN);
            let seen = sight.rows_in_sight(group.files.len(), FILE_ROW_STRIDE);
            for file in &group.files[seen.clone()] {
                sight.push(
                    FILE_ROW_STRIDE,
                    div().flex_none().h(px(FILE_ROW_STRIDE)).pb(px(1.)).child(self.render_agent_row(group, file, t, cx)).into_any_element(),
                );
            }
            sight.skip((group.files.len() - seen.end) as f32 * FILE_ROW_STRIDE);
            rows = rows.children(sight.into_rows());
            offset += group.files.len() as f32 * FILE_ROW_STRIDE + 6.;
            column = column.child(rows);
        }
        column.child(
            div()
                .pt(px(2.))
                .pb(px(8.))
                .px(px(16.))
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(t.text_muted)
                .child("Kept changes move up to Your changes, where you commit them."),
        )
    }

    fn render_agent_row(&mut self, group: &Group, file: &ChangeFile, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = group.task.session.entity_id();
        let path = file.new_path.clone().or_else(|| file.old_path.clone()).unwrap_or_default();
        let selected = matches!(&self.picked, Some(Pick::Agent { session: s, path: p }) if *s == session && *p == path)
            && matches!(self.mode, super::Mode::Changes);
        let (name, folder) = model::name_and_folder(&file.display);
        let counts = file.counts;
        let pick = Pick::Agent { session, path: path.clone() };
        let (menu_group, menu_file) = (group.clone(), file.clone());
        let (comment_count, comment_to_check) =
            super::comments::file_badge_counts(Some(&group.task.session), self.root.as_deref(), &file.display, cx);
        div()
            .id(SharedString::from(format!("agent:{session}:{}", file.display)))
            .control(accesskit::Role::ListItem, file.display.clone(), t)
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
            .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(pick.clone(), cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_agent_menu(&menu_group, &menu_file, event.position, cx);
                    cx.stop_propagation();
                }),
            )
            .child(file_icon(&path, t.text_secondary, t).size(px(14.)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .text_color(t.text)
                    .child(name),
            )
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
            .child(div().flex_1())
            .when(comment_count > 0, |this| this.child(super::comments::file_comment_badge(comment_count, comment_to_check, t)))
            .when_some(counts, |this, counts| this.child(counts_label(counts.added, counts.removed, 11.5, t)))
            .into_any_element()
    }

    /// Everything for one of an agent's files (right-click).
    fn open_agent_menu(&mut self, group: &Group, file: &ChangeFile, at: Point<Pixels>, cx: &mut Context<Self>) {
        let path = file.new_path.clone().or_else(|| file.old_path.clone()).unwrap_or_default();
        let (keep_group, keep_file) = (group.clone(), file.clone());
        let (undo_set, undo_session, undo_id) = (group.set.clone(), group.task.session.clone(), file.id);
        let (open, copy) = (path.clone(), path.clone());
        let session = group.task.session.clone();
        let rows = vec![
            Row::Item(
                Item::new("Open file", move |this, _, window, cx| this.open_in_editor(open.clone(), 0, window, cx))
                    .icon(IconName::FileText, 13.),
            ),
            Row::Item(Item::new("Keep", move |this, _, _, cx| this.keep_file(&keep_group, &keep_file, cx)).icon(IconName::Check, 14.)),
            Row::Item(
                Item::new("Open the task", move |this, _, window, cx| this.open_chat(session.clone(), window, cx))
                    .icon(IconName::MessageSquare, 13.),
            ),
            Row::Sep,
            Row::Item(
                Item::new("Copy path", move |_, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string_lossy().into_owned()))
                })
                .icon(IconName::Copy, 13.),
            ),
            Row::Sep,
            Row::Item(
                Item::new("Undo the agent's change", move |this, _, window, cx| {
                    this.undo_agent(undo_set.clone(), undo_session.clone(), Some(undo_id), window, cx)
                })
                .icon(IconName::Undo2, 11.)
                .color(|t| t.red),
            ),
        ];
        self.open_menu(point(at.x + px(4.), at.y + px(6.)), 230., rows, cx);
    }

    /// Show a task's chat.
    pub(super) fn open_chat(&mut self, session: Entity<crate::agents::AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_session(session, window, cx));
        });
    }

    /// A held isolated worker change in the Changes sidebar: shows status
    /// (`review` vs `conflict`), file count, and direct Review / Merge / Discard actions.
    fn render_held_merge(
        &self,
        session: &Entity<crate::agents::AgentSession>,
        held: &dove_agent::isolation::HeldMerge,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let summary = crate::panes::agents_panel::held::summarize(held);
        let hue = if held.clean { t.yellow } else { t.red };
        let action = session.read(cx).held_merge_action(&held.worker);
        let busy = action.is_some();
        let merge_label = if action == Some(crate::agents::HeldMergeAction::Merging) { "Merging…" } else { "Merge" };
        let discard_label = if action == Some(crate::agents::HeldMergeAction::Discarding) { "Discarding…" } else { "Discard" };
        let session_id = session.entity_id();
        let review_session = session.clone();
        let review_held = held.clone();
        let merge_session = session.clone();
        let merge_worker = held.worker.clone();
        let discard_session = session.clone();
        let discard_worker = held.worker.clone();
        div()
            .id(SharedString::from(format!("changes-held-{session_id}-{}", held.worker)))
            .flex()
            .flex_col()
            .gap(px(4.))
            .mx(px(10.))
            .mb(px(6.))
            .py(px(6.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(with_alpha(hue, 0x10))
            .border_1()
            .border_color(with_alpha(hue, 0x40))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Icon::new(if held.clean { IconName::GitMerge } else { IconName::TriangleAlert })
                            .flex_none()
                            .size(px(12.))
                            .text_color(hue),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(SharedString::from(held.worker.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(7.))
                            .bg(with_alpha(hue, 0x29))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(hue)
                            .child(summary.status_badge),
                    ),
            )
            .child(div().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(format!(
                "{} · +{} −{}",
                model::files(summary.files),
                summary.added,
                summary.removed
            ))))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(2.))
                    .child(link(
                        SharedString::from(format!("changes-held-review-{session_id}-{}", held.worker)),
                        "Review",
                        t.blue,
                        t,
                        move |_, window, cx| crate::panes::agents_panel::held::open_held_review(&review_session, &review_held, window, cx),
                    ))
                    .child(
                        div()
                            .id(SharedString::from(format!("changes-held-merge-{session_id}-{}", held.worker)))
                            .control(accesskit::Role::Button, merge_label, t)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if held.clean { t.green } else { t.text_secondary })
                            .when(busy, |this| this.opacity(0.5))
                            .when(!busy, |this| {
                                this.cursor_pointer().hover(|this| this.underline()).on_click(move |_, window, cx| {
                                    merge_session.update(cx, |session, cx| session.settle_held_merge(&merge_worker, true, window, cx));
                                })
                            })
                            .child(merge_label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("changes-held-discard-{session_id}-{}", held.worker)))
                            .control(accesskit::Role::Button, discard_label, t)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.red)
                            .when(busy, |this| this.opacity(0.5))
                            .when(!busy, |this| {
                                this.cursor_pointer().hover(|this| this.underline()).on_click(move |_, window, cx| {
                                    discard_session.update(cx, |session, cx| session.settle_held_merge(&discard_worker, false, window, cx));
                                })
                            })
                            .child(discard_label),
                    ),
            )
            .into_any_element()
    }

    /// A task ready to review: its mark, title, files and Review.
    fn render_ready(&self, group: &Group, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = group.task.session.clone();
        let role = group.task.agents.first().map_or(group.role, |agent| agent.role);
        div()
            .id(SharedString::from(format!("ready:{}", session.entity_id())))
            .control(accesskit::Role::Button, format!("Review {}", group.task.title), t)
            .flex()
            .items_center()
            .gap(px(7.))
            .py(px(4.))
            .px(px(16.))
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .on_click(cx.listener({
                let session = session.clone();
                move |this, _, _, cx| this.review_task(session.clone(), None, cx)
            }))
            .child(role_icon(role, 15., t))
            .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(group.task.title.clone()))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(model::files(group.files.len())))
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(t.blue).child("Review"))
            .into_any_element()
    }

    /// What the last action did, over the commit box.
    fn render_banner(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let banner = self.banner.as_ref()?;
        let row = div().flex().flex_none().items_center().gap(px(7.)).py(px(8.)).px(px(12.)).border_t_1().border_color(t.border_subtle);
        let undo = link("changes-banner-undo", "Undo", t.blue, t, cx.listener(|this, _, window, cx| this.undo_banner(window, cx)))
            .text_size(px(12.));
        Some(match banner {
            Banner::Committed { made } => row
                .bg(with_alpha(t.green, 0x14))
                .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                .child(div().text_size(px(12.5)).text_color(t.text).child(if made.amend { "Amended" } else { "Committed" }))
                .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(made.short().to_string()))
                .child(div().flex_1())
                .child(undo)
                .into_any_element(),
            Banner::Kept { files, task, role, .. } => row
                .bg(with_alpha(t.pink, 0x12))
                .child(role_icon(*role, 13., t))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(t.text)
                        .child(format!("Kept {} from {task}", model::files(*files))),
                )
                .child(div().flex_1())
                .child(undo)
                .into_any_element(),
        })
    }

    /// The banner's Undo: take that commit back (its changes stay staged and
    /// its message comes back to commit again; an amend gives back the
    /// commit it replaced), or make the kept files pending again.
    fn undo_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.banner.take() {
            Some(Banner::Committed { made }) => {
                let amend = made.amend;
                self.run_git(
                    "Undoing the commit",
                    move |root| {
                        let pushed = dove_git::sync::on_upstream(&root, &made.id);
                        let message = dove_git::sync::undo_commit(&root, &made)?;
                        // An amend undone: Amend is ticked again, for the commit it replaced.
                        let amend_pushed = amend && dove_git::sync::on_upstream(&root, "HEAD");
                        Ok((message, pushed, amend_pushed))
                    },
                    move |this, result, window, cx| match result {
                        Ok((message, pushed, amend_pushed)) => {
                            if this.commit.message.read(cx).value().trim().is_empty() {
                                this.commit.message.update(cx, |input, cx| input.set_value(message, window, cx));
                            }
                            this.commit.amend = amend;
                            this.commit.amend_pushed = amend_pushed;
                            super::commit::tell_if_pushed(pushed, window, cx);
                        }
                        Err(error) => Self::fail(window, cx, format!("{error:#}")),
                    },
                    window,
                    cx,
                )
            }
            Some(Banner::Kept { set, mark, .. }) => {
                set.update(cx, |set, cx| set.take_back_keep(mark, cx));
                self.arrived.clear();
            }
            None => {}
        }
        cx.notify();
    }

    /// "Checking 214,000 files for changes", while the first status runs;
    /// why it failed, when it did.
    fn render_checking(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = self.deps.project.read(cx).git_error().cloned() {
            return div().pt(px(12.)).pb(px(10.)).px(px(14.)).text_size(px(12.)).text_color(t.error_text).child(error).into_any_element();
        }
        let files = self.tracked_file_count(cx);
        let words =
            if files > 0 { format!("Checking {} files for changes", thousands(files)) } else { "Checking the files for changes".into() };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(12.))
            .pb(px(10.))
            .px(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(crate::kit::spinner(13., t.text_secondary))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(words)),
            )
            .child(working_bar(t, cx))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Big repositories take a few seconds the first time."))
            .into_any_element()
    }

    /// How many files the root's index tracks: read once, off the UI
    /// thread (the index of a big repository is many megabytes); 0 until
    /// then.
    fn tracked_file_count(&mut self, cx: &mut Context<Self>) -> usize {
        let Some(root) = self.root.clone() else { return 0 };
        if let Some((read, files)) = &self.tracked_files
            && *read == root
        {
            return *files;
        }
        self.tracked_files = Some((root.clone(), 0));
        cx.spawn(async move |this, cx| {
            let files = cx.background_executor().spawn({
                let root = root.clone();
                async move { dove_git::sync::tracked_files(&root) }
            });
            let files = files.await;
            let _ = this.update(cx, |this, cx| {
                if this.tracked_files.as_ref().is_some_and(|(read, _)| *read == root) {
                    this.tracked_files = Some((root, files));
                    cx.notify();
                }
            });
        })
        .detach();
        0
    }

    /// Another git program's lock is in the way.
    fn render_locked(&self, made: std::time::SystemTime, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let age = model::ago(Self::seconds_since(made)).replace(" ago", " old").replace("now", "just made");
        div()
            .flex()
            .flex_col()
            .child(
                div().pt(px(12.)).pb(px(4.)).px(px(10.)).child(
                    alert_box(t.yellow, t)
                        .child(alert_title(IconName::TriangleAlert, t.yellow, "Another Git program is busy here", t))
                        .child(body_text(
                            "A file called index.lock is in the way. If no other Git program is running, it's safe to remove.",
                            t,
                        ))
                        .child(
                            div()
                                .py(px(5.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .bg(t.shade(0x40))
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(t.error_text)
                                .child(format!(".git/index.lock · {age}")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .pt(px(2.))
                                .child(
                                    crate::kit::Btn::new("changes-lock-retry", "Try again")
                                        .on_click(cx.listener(|this, _, _, cx| this.git_changed(cx))),
                                )
                                .child(crate::kit::Btn::new("changes-lock-remove", "Remove the lock").on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.run_git(
                                            "Removing the lock",
                                            |root| dove_git::sync::remove_index_lock(&root),
                                            |_, result, window, cx| {
                                                if let Err(error) = result {
                                                    Self::fail(window, cx, format!("{error:#}"));
                                                }
                                            },
                                            window,
                                            cx,
                                        )
                                    },
                                ))),
                        ),
                ),
            )
            .child(div().flex().pt(px(6.)).px(px(14.)).child(ai_button(
                "changes-lock-who",
                "What's using it?",
                t,
                cx.listener(|this, _, window, cx| this.who_holds_the_lock(window, cx)),
            )))
            .into_any_element()
    }

    /// What's using it?: the git programs running now, if any.
    fn who_holds_the_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let job = cx.background_executor().spawn(async move { git_processes() });
        cx.spawn_in(window, async move |_, cx| {
            let running = job.await;
            let _ = cx.update(|window, cx| {
                let words = match running {
                    Ok(running) if running.is_empty() => {
                        "No Git program is running, so nothing is using the lock. It's safe to remove.".to_string()
                    }
                    Ok(running) => format!("Still running: {}. Wait for it to finish, then try again.", running.join(", ")),
                    Err(error) => format!("Couldn't list the running programs: {error}"),
                };
                crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, words);
            });
        })
        .detach();
    }

    /// The remote turned the push away.
    fn render_rejected(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let waiting = self.snapshot.as_ref().map_or(0, |snapshot| snapshot.incoming_count);
        let remote = if self.snapshot.as_ref().is_some_and(|snapshot| snapshot.github) { "GitHub" } else { "The remote" };
        let replaces = self.push_replaces.is_some();
        let words = match waiting {
            // Your own commits from before an amend or an undo.
            _ if replaces => {
                "The remote still has the commit you amended or undid. Push to replace it with yours, or pull it back in first.".to_string()
            }
            0 => "The remote has commits on this branch that you don't have yet. Pull them first, then push again.".to_string(),
            1 => format!("{remote} has 1 commit on this branch that you don't have yet. Pull it first, then push again."),
            n => format!("{remote} has {n} commits on this branch that you don't have yet. Pull them first, then push again."),
        };
        div()
            .pt(px(12.))
            .pb(px(4.))
            .px(px(10.))
            .child(
                alert_box(t.red, t)
                    .child(alert_title(IconName::TriangleAlert, t.red, "Push rejected", t))
                    .child(body_text(words, t))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .pt(px(2.))
                            .when(replaces, |this| {
                                this.child(
                                    crate::kit::Btn::new("changes-push-replacing", "Push, replacing the remote's")
                                        .primary()
                                        .on_click(cx.listener(|this, _, window, cx| this.push_replacing(window, cx))),
                                )
                            })
                            .child(
                                crate::kit::Btn::new("changes-pull-push", "Pull, then push")
                                    .when(!replaces, |this| this.primary())
                                    .on_click(cx.listener(|this, _, window, cx| this.ask_pull(true, window, cx))),
                            )
                            .when(waiting > 0, |this| {
                                this.child(crate::kit::Btn::new("changes-see-commit", "See the commit").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.side.tab = super::side::Tab::History;
                                        cx.notify();
                                    },
                                )))
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// A section's caps row ("YOUR CHANGES · 2") with an action on the right.
pub(super) fn section(label: Div, action: Option<AnyElement>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .pt(px(14.))
        .pb(px(6.))
        .px(px(14.))
        .child(label)
        .child(div().flex_1())
        .children(action)
}

/// A blue word that does something ("Stage all", "Keep all", "Undo"): a
/// Tab stop (Enter and Space click it), ringed while focused.
pub(super) fn link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    color: Hsla,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .control(accesskit::Role::Link, label.clone(), t)
        .flex_none()
        .text_size(px(11.5))
        .text_color(color)
        .cursor_pointer()
        .hover(|this| this.opacity(0.8))
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(label)
}

/// A 22px icon button on a hovered row (`strong`: the stage button's fill;
/// `keys`: its shortcut, shown muted and in mono after the tip).
#[allow(clippy::too_many_arguments)] // one call per row button; a builder would only rename the arguments
fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    size: f32,
    tip: &'static str,
    keys: Option<&'static str>,
    strong: bool,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = t.border_default;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(5.))
        .when(strong, |this| this.bg(t.surface_active))
        .hover(move |this| this.bg(hover))
        .managed_tooltip_at(gpui_kit::component::Placement::Bottom, move |window, cx| {
            Tooltip::element(move |_, cx| {
                let t = tokens(cx);
                div().flex().items_center().child(div().text_size(px(11.5)).text_color(t.text).child(tip)).when_some(keys, |this, keys| {
                    this.child(
                        div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(format!("  {keys}")),
                    )
                })
            })
            .build(window, cx)
        })
        .control(accesskit::Role::Button, tip, t)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
}

/// The 14px checkbox: filled with a check, filled with a dash, or empty.
pub(super) fn checkbox(state: Staged, t: &Tokens) -> Div {
    let box_ = div().flex().flex_none().items_center().justify_center().size(px(14.)).rounded(px(4.));
    match state {
        Staged::All => box_.bg(t.accent).child(Icon::new(IconName::Check).size(px(14.)).text_color(t.on_accent)),
        Staged::Partly => box_.bg(t.accent).child(div().w(px(8.)).h(px(2.)).rounded(px(1.)).bg(t.on_accent)),
        Staged::No => box_.border_1().border_color(t.border_strong),
    }
}

/// The change's letter: M in git's modified ink, A green, D red.
pub(super) fn letter(kind: ChangeKind, t: &Tokens) -> Div {
    let (letter, color) = match kind {
        ChangeKind::Added | ChangeKind::Untracked => ("A", t.green),
        ChangeKind::Deleted => ("D", t.red),
        ChangeKind::Renamed => ("R", t.git_modified),
        ChangeKind::Conflicted => ("!", t.red),
        ChangeKind::Modified | ChangeKind::TypeChange => ("M", t.git_modified),
    };
    div().flex_none().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(color).child(letter)
}

/// "+26  −7".
pub(super) fn counts_label(added: usize, removed: usize, size: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .gap(px(7.))
        .text_size(px(size))
        .child(div().text_color(t.green).child(format!("+{added}")))
        .child(div().text_color(t.red).child(format!("\u{2212}{removed}")))
}

/// An empty state: a tinted tile with an icon, a title and a sentence.
pub(super) fn empty_note(icon: IconName, tile: Hsla, ink: Hsla, title: &str, body: &str, width: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.))
        .py(px(16.))
        .px(px(20.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(12.))
                .bg(tile)
                .child(Icon::new(icon).size(px(12.)).text_color(ink)),
        )
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.to_string()))
        .child(div().w(px(width)).text_center().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(body.to_string()))
}

/// The tinted box of a problem (yellow: busy; red: rejected).
pub(super) fn alert_box(hue: Hsla, _: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(7.))
        .py(px(10.))
        .px(px(12.))
        .rounded(px(9.))
        .bg(with_alpha(hue, 0x14))
        .border_1()
        .border_color(with_alpha(hue, 0x59))
}

fn alert_title(icon: IconName, hue: Hsla, title: &str, t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(7.))
        .child(Icon::new(icon).size(px(12.)).text_color(hue))
        .child(div().text_size(px(12.5)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.to_string()))
}

fn body_text(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(text.into())
}

/// A purple AI button ("What's using it?", "Combine with AI").
pub(super) fn ai_button(
    id: impl Into<ElementId>,
    label: &'static str,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .control(accesskit::Role::Button, label, t)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(23.))
        .pl(px(9.))
        .pr(px(10.))
        .rounded(px(6.))
        .bg(with_alpha(t.purple, 0x24))
        .border_1()
        .border_color(with_alpha(t.purple, 0x73))
        .text_size(px(12.))
        .text_color(t.purple)
        .cursor_pointer()
        .hover(|this| this.opacity(0.85))
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
        .child(label)
}

/// A thin bar saying work is under way, its blue part sweeping across
/// (still, half way, when motion is off): how long the first status takes
/// is not known ahead.
fn working_bar(t: &Tokens, cx: &App) -> AnyElement {
    let sweep = crate::motion::duration(std::time::Duration::from_millis(1400), cx);
    let part = div().absolute().top_0().h_full().w(relative(0.55)).rounded(px(2.)).bg(t.blue);
    let part = if sweep.is_zero() {
        part.left_0().into_any_element()
    } else {
        part.with_animation("changes-working-bar", Animation::new(sweep).repeat(), |part, delta| part.left(relative(delta * 1.55 - 0.55)))
            .into_any_element()
    };
    div().relative().h(px(3.)).rounded(px(2.)).overflow_hidden().bg(t.surface_active).child(part).into_any_element()
}

/// 214000 → "214,000".
pub(super) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The git programs running now, by name and process id.
fn git_processes() -> Result<Vec<String>, String> {
    let processes = dove_os::process::list().map_err(|error| error.to_string())?;
    Ok(processes
        .into_iter()
        .filter(|process| matches!(process.name.to_ascii_lowercase().as_str(), "git.exe" | "git"))
        .map(|process| format!("{} (process {})", process.name, process.pid))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn counts_get_thousands_separators() {
        assert_eq!(thousands(214_000), "214,000");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }
}
