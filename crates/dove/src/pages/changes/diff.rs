//! The middle column: one file's change, hunk by hunk. Its header (name,
//! folder, counts, Unified or Split, Open file), who changed it when an
//! agent did (with Undo and Keep for the whole file), then each hunk under
//! the code it is in with what can be done to it: Undo and Keep for an
//! agent's, Undo and Stage for yours, Unstage for what is staged. A line
//! under the pointer offers the same for itself; lines picked by dragging
//! over their numbers can be kept, undone, asked about or sent back to the
//! agent that wrote them.
//!
//! The texts come from the file's change set; the diff, its hunks and the
//! syntax colours are worked out off the UI thread ([`load`]).

use std::{
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_diff::{RowKind, Side, SideKind};
use dove_review::{Thread, ThreadId};
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesPage, Group, Pick, comments,
    files::{empty_note, link},
    hunks::{self, FileDiff, Hunk},
    model::{self, Mine},
};
use crate::{
    changes::{Act, ChangeFile, ChangeSet, FileId, SideText},
    kit::{Control as _, role_icon, skeleton, skeleton_veiled},
    panes::{diff_surface::compute::Highlights, file_icon, language_for},
    theme::{Tokens, tokens, with_alpha},
};

/// A line row.
const ROW: f32 = 20.;
/// The comment lane left of line numbers.
const LANE: f32 = 20.;
/// A line number column.
const NUMBER: f32 = 38.;
/// The +/− column.
const SIGN: f32 = 18.;
/// Where code starts in a unified row.
const CODE_X: f32 = LANE + NUMBER * 2. + SIGN;
/// The code font's advance at 12.5px, for placing things after a line.
const ADVANCE: f32 = 7.5;
/// A hunk's header.
const HEADER: f32 = 30.;
/// "Before · … | After · …" over a side-by-side diff.
const COLUMNS: f32 = 26.;
/// "STAGED" over a section: its padding and one 10.5px line (the
/// workspace's 1.21 line height).
const STRIP: f32 = 16. + 10.5 * 1.21;
/// "N more hunks": its padding and one 12px line.
const MORE: f32 = 20. + 12. * 1.21;
/// How far past the list's visible part rows are built: a wheel turn eases
/// the list along before the next build.
const OVERSCAN: f32 = 600.;
/// Maximum bytes of a single code line shaped in the Changes diff view.
const MAX_DISPLAY_LINE_BYTES: usize = 2048;
/// Skip whole-file tree-sitter highlighting above this combined size.
const MAX_HIGHLIGHT_BYTES: usize = 2 * 1024 * 1024;

/// What can be done to a part of the shown file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    /// An agent's change: Keep and Undo.
    Agent,
    /// Your change not staged: Stage and Undo.
    Unstaged,
    /// Your change staged: Unstage.
    Staged,
    /// History or a pull request: nothing.
    View,
}

/// One of the shown file's diffs (yours may have one staged and one not).
pub struct Section {
    pub kind: SectionKind,
    pub set: Entity<ChangeSet>,
    pub file: FileId,
    pub revision: u64,
    pub diff: Arc<FileDiff>,
    pub colors: Arc<[Highlights; 2]>,
    pub path: PathBuf,
    pub display: SharedString,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed(SharedString),
    /// Not text; its sizes.
    Binary,
}

/// Lines picked by dragging over their numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picked {
    pub section: usize,
    pub anchor: usize,
    pub head: usize,
}

impl Picked {
    pub fn rows(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head) + 1
    }
}

#[derive(Default)]
pub struct DiffState {
    /// What is loaded: each section's kind, set, file and revision.
    key: Vec<(SectionKind, EntityId, FileId, u64)>,
    pub sections: Vec<Section>,
    pub status: Status,
    /// A change set said something changed: compare revisions again.
    pub stale: bool,
    pub expanded: bool,
    pub split: bool,
    /// A big change was asked for anyway.
    pub show_big: bool,
    /// "Kept. This file is now part of your changes." for the file shown.
    pub kept_banner: bool,
    pub hovered: Option<(usize, usize)>,
    pub picked: Option<Picked>,
    /// A line (1-based, of the new text) to scroll to once the diff shows.
    pub reveal: Option<usize>,
    dragging: bool,
    task: Option<Task<()>>,
    pub scroll: ScrollHandle,
}

impl DiffState {
    /// Forget what was shown: another file is picked.
    pub fn reset(&mut self) {
        *self = Self { split: self.split, ..Self::default() };
    }
}

/// What to load: each section's kind, set and file.
pub type Targets = Vec<(SectionKind, Entity<ChangeSet>, FileId)>;

impl ChangesPage {
    /// The sections the picked file is made of.
    fn targets(&self, groups: &[Group], cx: &App) -> Targets {
        match &self.picked {
            Some(Pick::Agent { session, path }) => {
                let Some(group) = Self::group_of(groups, *session) else { return Vec::new() };
                group
                    .files
                    .iter()
                    .find(|file| file.new_path.as_deref() == Some(path.as_path()) || file.old_path.as_deref() == Some(path.as_path()))
                    .map(|file| vec![(SectionKind::Agent, group.set.clone(), file.id)])
                    .unwrap_or_default()
            }
            Some(Pick::Mine(path)) => {
                let mut targets = Vec::new();
                for (kind, set) in [(SectionKind::Unstaged, &self.working), (SectionKind::Staged, &self.staged)] {
                    let Some(set) = set else { continue };
                    if let Some(file) = set.read(cx).files().iter().find(|file| file.display.as_ref() == path) {
                        targets.push((kind, set.clone(), file.id));
                    }
                }
                targets
            }
            None => Vec::new(),
        }
    }

    /// Load `targets` unless they are what is shown.
    pub(super) fn ensure_diff(&mut self, targets: Targets, cx: &mut Context<Self>) {
        let key: Vec<(SectionKind, EntityId, FileId, u64)> = targets
            .iter()
            .filter_map(|(kind, set, file)| Some((*kind, set.entity_id(), *file, set.read(cx).file(*file)?.revision)))
            .collect();
        self.diff.stale = false;
        if key == self.diff.key && self.diff.status != Status::Idle {
            return;
        }
        self.diff.key = key;
        if targets.is_empty() {
            self.diff.sections.clear();
            self.diff.status = Status::Idle;
            return;
        }
        self.diff.status = if self.diff.sections.is_empty() { Status::Loading } else { self.diff.status.clone() };
        let theme = cx.theme().highlight_theme.clone();
        let mut reads = Vec::new();
        for (kind, set, file) in targets {
            let Some(changed) = set.read(cx).file(file).cloned() else { continue };
            let texts = set.update(cx, |set, cx| set.load_texts(file, cx));
            reads.push((kind, set, changed, texts));
        }
        self.diff.task = Some(cx.spawn(async move |this, cx| {
            let mut loaded = Vec::new();
            let mut failure = None;
            for (kind, set, changed, texts) in reads {
                match texts.await {
                    Ok(texts) => {
                        let side = |side: &SideText| match side {
                            SideText::Text(text) => Some(text.clone()),
                            SideText::Absent | SideText::Unknown => Some(Arc::<str>::from("")),
                            SideText::Binary { .. } => None,
                        };
                        match (side(&texts.old), side(&texts.new)) {
                            (Some(old), Some(new)) => loaded.push((kind, set, changed, texts.revision, old, new)),
                            _ => failure = Some(Status::Binary),
                        }
                    }
                    Err(error) => failure = Some(Status::Failed(error)),
                }
            }
            let computed = cx
                .background_executor()
                .spawn(async move {
                    loaded
                        .into_iter()
                        .map(|(kind, set, changed, revision, old, new)| {
                            let path = changed.new_path.clone().or_else(|| changed.old_path.clone()).unwrap_or_default();
                            let language = language_for(Path::new(&*changed.display));
                            let diff = FileDiff::new(old, new);
                            let colors = if diff.too_big() || diff.old.len() + diff.new.len() > MAX_HIGHLIGHT_BYTES {
                                [Highlights::default(), Highlights::default()]
                            } else {
                                [Highlights::new(&diff.old, language, &theme), Highlights::new(&diff.new, language, &theme)]
                            };
                            Section {
                                kind,
                                set,
                                file: changed.id,
                                revision,
                                diff: Arc::new(diff),
                                colors: Arc::new(colors),
                                path,
                                display: changed.display.clone(),
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diff.status = match failure {
                    Some(status) if computed.is_empty() => status,
                    _ => Status::Ready,
                };
                this.diff.sections = computed;
                this.diff.hovered = None;
                this.diff.picked = None;
                this.rebase_comments(cx);
                cx.notify();
            });
        }));
    }

    /// The middle column of the usual view.
    pub(super) fn render_diff(&mut self, groups: &[Group], mine: &[Mine], window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let targets = self.targets(groups, cx);
        self.ensure_diff(targets, cx);
        let Some(pick) = self.picked.clone() else {
            // The first status still running: the diff's place, greyed.
            if self.deps.project.read(cx).git().is_none() {
                const LINES: [f32; 8] = [180., 320., 260., 400., 220., 300., 160., 340.];
                return div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(t.panel_bg)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.))
                            .h(px(44.))
                            .px(px(14.))
                            .bg(t.chrome_bg)
                            .border_b_1()
                            .border_color(t.veil(0x0f))
                            .child(skeleton_veiled("changes-diff-skeleton-icon", px(14.).into(), 14., 0x12, &t, cx))
                            .child(skeleton("changes-diff-skeleton-name", px(120.).into(), 10., &t, cx)),
                    )
                    .child(
                        div().flex().flex_col().gap(px(9.)).pt(px(16.)).pl(px(56.)).children(
                            LINES
                                .iter()
                                .enumerate()
                                .map(|(ix, width)| skeleton_veiled(("changes-diff-skeleton", ix), px(*width).into(), 9., 0x0d, &t, cx)),
                        ),
                    )
                    .into_any_element();
            }
            // A repository with no commits: every file is new, none is
            // picked for you.
            let (icon, title, body) = if self.snapshot.as_ref().is_some_and(|snapshot| snapshot.unborn) {
                (IconName::FileText, "Pick a file to see its changes", "Every file is new in a repository with no commits.")
            } else {
                (IconName::GitCompare, "Nothing to show here", "Pick a commit in History to see what it changed.")
            };
            return div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(t.panel_bg)
                .child(empty_note(icon, t.veil(0x0f), t.text_secondary, title, body, 260., &t))
                .into_any_element();
        };
        let (path, display) = match &pick {
            Pick::Mine(path) => (self.root.as_ref().map(|root| root.join(path)).unwrap_or_default(), path.clone()),
            Pick::Agent { path, .. } => {
                let display = self
                    .root
                    .as_deref()
                    .and_then(|root| path.strip_prefix(root).ok())
                    .map_or_else(|| path.to_string_lossy().into_owned(), |path| path.to_string_lossy().replace('\\', "/"));
                (path.clone(), display)
            }
        };
        let mut column = div().flex().flex_col().size_full().bg(t.panel_bg);
        column = column.child(self.render_diff_header(&path, &display, false, None, &t, cx));
        if let Pick::Agent { session, .. } = &pick
            && let Some(group) = Self::group_of(groups, *session)
            && let Some(file) = group
                .files
                .iter()
                .find(|file| file.new_path.as_deref() == Some(path.as_path()) || file.old_path.as_deref() == Some(path.as_path()))
        {
            column = column.child(self.render_attribution(group, file, false, &t, cx));
        } else if self.diff.kept_banner && matches!(pick, Pick::Mine(_)) {
            column = column.child(kept_note(&t));
        }
        let _ = mine;
        column.child(self.render_body(&path, false, window, cx)).into_any_element()
    }

    /// The file's header: icon, name, folder, counts, then Unified/Split (or
    /// Viewed and Next file while reviewing) and Open file.
    pub(super) fn render_diff_header(
        &mut self,
        path: &Path,
        display: &str,
        reviewing: bool,
        viewed: Option<bool>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let (name, _) = model::name_and_folder(display);
        let mut folder = model::folder_of(display).to_string();
        let added_file = self.diff.sections.first().is_some_and(|section| section.diff.old.is_empty() && !section.diff.new.is_empty());
        if added_file && reviewing {
            folder = if folder.is_empty() { "new file".into() } else { format!("{folder} · new file") };
        }
        let (added, removed) = self.diff.sections.iter().fold((0, 0), |(a, r), section| (a + section.diff.added, r + section.diff.removed));
        let open = path.to_path_buf();
        let line =
            self.diff.sections.first().and_then(|section| section.diff.hunks.first()).map_or(0, |hunk| hunk.part.new.start as u32 + 1);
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
            .child(file_icon(path, t.text_secondary, t).size(px(14.)))
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name))
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(folder))
            .when(self.diff.status == Status::Ready, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .child(div().text_color(t.green).child(format!("+{}", super::files::thousands(added))))
                        .when(removed > 0 || !added_file, |this| {
                            this.child(div().text_color(t.red).child(format!("\u{2212}{}", super::files::thousands(removed))))
                        }),
                )
            })
            .child(div().flex_1())
            .map(|this| match viewed {
                Some(viewed) => this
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
                            .child(super::files::checkbox(if viewed { model::Staged::All } else { model::Staged::No }, t))
                            .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Viewed")),
                    )
                    .child(
                        link("changes-next-file", "Next file", t.blue, t, cx.listener(|this, _, _, cx| this.next_review_file(cx)))
                            .text_size(px(12.)),
                    ),
                None => this.child(self.render_layout_switch(t, cx)).child(
                    div()
                        .id("changes-open-file")
                        .control(accesskit::Role::Button, "Open file", t)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(5.))
                        .h(px(21.))
                        .pl(px(8.))
                        .pr(px(9.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.veil(0x0d)))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_in_editor(open.clone(), line, window, cx)))
                        .child(Icon::new(IconName::FileText).size(px(13.)).text_color(t.text_secondary))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Open file")),
                ),
            })
    }

    /// Unified | Split.
    fn render_layout_switch(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let split = self.diff.split;
        let item = |id: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .control(accesskit::Role::Tab, label, t)
                .aria_selected(on)
                .flex()
                .items_center()
                .h(px(18.))
                .px(px(9.))
                .rounded(px(5.))
                .text_size(px(11.5))
                .cursor_pointer()
                .when(on, |this| this.bg(t.veil(0x1a)).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!on, |this| this.text_color(t.text_secondary).hover(|this| this.text_color(t.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.diff.split = label == "Split";
                    this.diff.picked = None;
                    cx.notify();
                }))
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(6.))
            .bg(t.veil(0x0d))
            .child(item("changes-unified", "Unified", !split, cx))
            .child(item("changes-split", "Split", split, cx))
    }

    /// Who changed the file, with Undo and Keep for it.
    pub(super) fn render_attribution(
        &mut self,
        group: &Group,
        file: &ChangeFile,
        reviewing: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let role = super::file_role(&group.task.session, file, cx);
        let wrote = reviewing && file.old_path.is_none();
        let who = super::file_agent(&group.task.session, file, cx);
        let what = if wrote {
            format!("{who} wrote this file")
        } else if reviewing {
            format!("{who} changed this file")
        } else {
            format!("{who} changed this file in {}", group.task.title)
        };
        let note: SharedString = if reviewing {
            review_step(&group.task.session, file, cx).map_or_else(|| "not kept yet".into(), |step| format!("for {step}").into())
        } else {
            "not kept yet".into()
        };
        let (keep_group, keep_file) = (group.clone(), file.clone());
        let (set, session, id) = (group.set.clone(), group.task.session.clone(), file.id);
        let (undo_label, keep_label) = if reviewing { ("Undo file", "Keep file") } else { ("Undo", "Keep") };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .py(px(8.))
            .px(px(14.))
            .bg(with_alpha(role.color(t), 0x12))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(role_icon(role, 13., t))
            .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(what))
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(note))
            .child(div().flex_1())
            .child(
                crate::kit::Btn::new("changes-undo-file", undo_label)
                    .on_click(cx.listener(move |this, _, window, cx| this.undo_agent(set.clone(), session.clone(), Some(id), window, cx))),
            )
            .child(
                crate::kit::Btn::new("changes-keep-file", keep_label)
                    .primary()
                    .on_click(cx.listener(move |this, _, _, cx| this.keep_file(&keep_group, &keep_file, cx))),
            )
    }

    /// The hunks, or why there are none.
    pub(super) fn render_body(&mut self, path: &Path, whole: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let centered = |child: Div| div().flex().flex_1().items_center().justify_center().child(child).into_any_element();
        match &self.diff.status {
            Status::Idle | Status::Loading => {
                return div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(16.))
                    .children((0..8usize).map(|ix| {
                        crate::kit::skeleton(("changes-diff-skeleton", ix), relative(0.3 + (ix % 4) as f32 * 0.12).into(), 10., &t, cx)
                    }))
                    .into_any_element();
            }
            Status::Failed(error) => {
                return centered(empty_note(
                    IconName::TriangleAlert,
                    with_alpha(t.red, 0x1f),
                    t.red,
                    "Couldn't read this change",
                    error,
                    320.,
                    &t,
                ));
            }
            Status::Binary => {
                return centered(empty_note(
                    IconName::File,
                    t.veil(0x0f),
                    t.text_secondary,
                    "Not text",
                    "This file isn't text, so there are no lines to compare.",
                    260.,
                    &t,
                ));
            }
            Status::Ready => {}
        }
        if self.diff.sections.iter().any(|section| section.diff.too_big()) && !self.diff.show_big {
            let lines: usize = self.diff.sections.iter().map(|section| section.diff.added + section.diff.removed).sum();
            return centered(self.render_too_big(path, lines, &t, cx));
        }
        let split = self.diff.split;
        // The line to reveal: its section, hunk and row.
        let reveal = self.diff.reveal.take().and_then(|line| {
            self.diff
                .sections
                .iter()
                .enumerate()
                .find_map(|(ix, section)| section.diff.row_of_line(line, split).map(|(hunk, row)| (ix, hunk, row)))
        });
        if let Some((_, hunk, _)) = reveal
            && hunk >= hunks::SHOWN
        {
            self.diff.expanded = true;
        }
        if let Some((section, _, row)) = reveal
            && let Some((header, top)) = self.row_place(section, row, whole)
        {
            // A few rows above the line stay in sight, its header too.
            let offset = self.diff.scroll.offset();
            self.diff.scroll.set_offset(point(offset.x, px(-(top - 3. * ROW).max(header))));
            // Near the end the list stops short of that: build again where
            // it stopped.
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        self.sync_review_doc(cx);
        let commentable = self.diff.sections.first().is_some_and(|section| section.kind != SectionKind::View);
        let file_threads: Vec<Thread> = if commentable {
            self.diff.sections.first().map(|section| self.threads_for_file(&section.display, cx)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let scrolled = -f32::from(self.diff.scroll.offset().y);
        let mut sight = Sight {
            top: scrolled - OVERSCAN,
            bottom: scrolled + f32::from(window.viewport_size().height) + OVERSCAN,
            y: 0.,
            gap: 0.,
            rows: Vec::new(),
        };
        if split && sight.sees(COLUMNS) {
            sight.push(COLUMNS, split_columns(self.diff.sections.first().map(|section| section.kind), &t).into_any_element());
        }
        let several = self.diff.sections.len() > 1;
        let mut shown_threads = HashSet::new();
        for ix in 0..self.diff.sections.len() {
            if several && sight.sees(STRIP) {
                sight.push(STRIP, section_strip(self.diff.sections[ix].kind, &t).into_any_element());
            }
            self.render_section(ix, whole, &file_threads, &mut shown_threads, &mut sight, &t, window, cx);
        }
        let remaining: Vec<Thread> = file_threads.iter().filter(|thread| !shown_threads.contains(&thread.id)).cloned().collect();
        if !remaining.is_empty() {
            sight.push(
                STRIP,
                super::files::section(crate::kit::section_label("Other comments on this file", t.text_muted), None)
                    .h(px(STRIP))
                    .pt(px(10.))
                    .pb(px(6.))
                    .into_any_element(),
            );
            for thread in &remaining {
                let composing = self.comments.composer.as_ref().is_some_and(|composer| composer.thread == thread.id);
                let expanded = self.comments.expanded.contains(&thread.id);
                let height = comments::estimate_thread_height(thread, composing, expanded);
                let card = self.render_inline_thread(thread, window, cx);
                sight.push(height, card);
            }
        }
        sight.close_gap();
        let list = div()
            .id("changes-diff-rows")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.diff.scroll)
            .pb(px(10.))
            .children(sight.rows);
        let review_bar = commentable.then(|| self.render_review_bar(cx)).flatten();
        div().flex().flex_col().flex_1().min_h_0().relative().child(list).children(review_bar).into_any_element()
    }

    /// One section's hunks: the rows in `sight` built, the rest blank space.
    #[allow(clippy::too_many_arguments)] // Rendering a section threads viewport, file comments, and GPUI window/context together.
    fn render_section(
        &mut self,
        ix: usize,
        whole: bool,
        file_threads: &[Thread],
        shown_threads: &mut HashSet<ThreadId>,
        sight: &mut Sight,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let section = &self.diff.sections[ix];
        let file = section.diff.clone();
        let colors = section.colors.clone();
        let kind = section.kind;
        let split = self.diff.split;
        // A file that is all new shows whole, with no hunk headers.
        let all_new = file.old.is_empty() && whole;
        let total = file.hunks.len();
        let shown = if all_new { total } else { hunks::shown(total, self.diff.expanded) };
        let has_threads = !file_threads.is_empty();
        for (number, hunk) in file.hunks.iter().take(shown).enumerate() {
            if !all_new && sight.sees(HEADER) {
                sight.push(HEADER, self.render_hunk_header(ix, number, hunk, kind, t, cx).into_any_element());
            }
            let rows = if split { hunk.side_rows.clone() } else { hunk.rows.clone() };
            // When inline comment cards exist on this file, avoid skipping
            // rows above the viewport with pure fixed-height estimates so
            // cards never cause scroll jumps.
            let seen = if has_threads { 0..rows.len() } else { sight.rows_in_sight(rows.len()) };
            for row in rows.start + seen.start..rows.start + seen.end {
                let element = if split {
                    self.render_side_row(ix, row, &file, &colors, kind, file_threads, t, cx)
                } else {
                    self.render_row(ix, row, &file, &colors, kind, file_threads, t, cx)
                };
                sight.push(ROW, element);
                if has_threads {
                    for thread in file_threads {
                        if shown_threads.contains(&thread.id) {
                            continue;
                        }
                        let attaches = if split {
                            comments::side_row_ends_anchor(&file.diff.side_row(row), &thread.anchor)
                        } else {
                            comments::row_ends_anchor(&file.diff.row(row), &thread.anchor)
                        };
                        if attaches {
                            shown_threads.insert(thread.id);
                            let composing = self.comments.composer.as_ref().is_some_and(|composer| composer.thread == thread.id);
                            let expanded = self.comments.expanded.contains(&thread.id);
                            let height = comments::estimate_thread_height(thread, composing, expanded);
                            let card = self.render_inline_thread(thread, window, cx);
                            sight.push(height, card);
                        }
                    }
                }
            }
            sight.skip((rows.len() - seen.end) as f32 * ROW);
        }
        if shown < total && sight.sees(MORE) {
            let more = total - shown;
            sight.push(
                MORE,
                div()
                    .flex_none()
                    .h(px(MORE))
                    .py(px(10.))
                    .px(px(14.))
                    .child(
                        link(
                            ("changes-more-hunks", ix),
                            if more == 1 { "1 more hunk".to_string() } else { format!("{more} more hunks") },
                            t.blue,
                            t,
                            cx.listener(|this, _, _, cx| {
                                this.diff.expanded = true;
                                cx.notify();
                            }),
                        )
                        .text_size(px(12.)),
                    )
                    .into_any_element(),
            );
        }
    }

    fn render_hunk_header(&self, section: usize, number: usize, hunk: &Hunk, kind: SectionKind, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let id = |what: &str| SharedString::from(format!("changes-hunk-{section}-{number}-{what}"));
        let action = |label: &'static str, color: Hsla, act: HunkAct, cx: &mut Context<Self>| {
            link(id(label), label, color, t, cx.listener(move |this, _, window, cx| this.act_on_hunk(section, number, act, window, cx)))
        };
        let actions: Vec<Stateful<Div>> = match kind {
            SectionKind::Agent => {
                vec![action("Undo hunk", t.text_secondary, HunkAct::Undo, cx), action("Keep hunk", t.blue, HunkAct::Keep, cx)]
            }
            SectionKind::Unstaged => {
                vec![action("Undo hunk", t.text_secondary, HunkAct::Discard, cx), action("Stage hunk", t.blue, HunkAct::Stage, cx)]
            }
            SectionKind::Staged => vec![action("Unstage hunk", t.blue, HunkAct::Unstage, cx)],
            SectionKind::View => Vec::new(),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .h(px(HEADER))
            .pl(px(14.))
            .pr(px(12.))
            .bg(t.veil(0x08))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(hunk.header()),
            )
            .child(div().flex_1())
            .children(actions)
    }

    /// One unified row.
    #[allow(clippy::too_many_arguments)] // A row needs its section, file, threads and colours; bundling them would only rename the same values.
    fn render_row(
        &self,
        section: usize,
        row: usize,
        file: &Arc<FileDiff>,
        colors: &Arc<[Highlights; 2]>,
        kind: SectionKind,
        file_threads: &[Thread],
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = file.diff.row(row);
        let (bg, sign, sign_color) = match at.kind {
            RowKind::Removed => (Some(with_alpha(t.red, 0x17)), "-", t.red),
            RowKind::Added => (Some(with_alpha(t.green, 0x17)), "+", t.green),
            RowKind::Context => (None, "", t.text_faint),
        };
        let picked = self.diff.picked.filter(|picked| picked.section == section).is_some_and(|picked| picked.rows().contains(&row));
        let picked_first = self
            .diff
            .picked
            .filter(|picked| picked.section == section && !self.diff.dragging)
            .is_some_and(|picked| picked.rows().start == row);
        let hovered = self.diff.hovered == Some((section, row));
        let changed = at.kind != RowKind::Context;
        let thread_bar = file_threads
            .iter()
            .find(|thread| !thread.state.is_closed() && comments::row_matches_anchor(&at, &thread.anchor))
            .map(|thread| comments::thread_marker_color(thread, t));
        let (side, line) = match (at.new, at.old) {
            (Some(new), _) if at.kind != RowKind::Removed => (Side::New, new),
            (_, Some(old)) => (Side::Old, old),
            (Some(new), None) => (Side::New, new),
            (None, None) => (Side::New, 0),
        };
        let code = code_text(file, colors, side, line, at.kind == RowKind::Removed, t);
        let lane = div().flex().flex_none().items_center().justify_center().w(px(LANE)).h_full().when(
            hovered && kind != SectionKind::View && !self.diff.dragging,
            |this| {
                this.child(
                    div()
                        .id(("changes-comment-gutter", section * 1_000_000 + row))
                        .control(accesskit::Role::Button, "Comment on this line", t)
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(15.))
                        .rounded(px(4.))
                        .bg(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.opacity(0.85))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| this.comment_on_rows(section, row..row + 1, window, cx)))
                        .child(Icon::new(IconName::Plus).size(px(11.)).text_color(white())),
                )
            },
        );
        let number = |line: Option<usize>| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(NUMBER))
                .pr(px(8.))
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_faint)
                .children(line.map(|line| (line + 1).to_string()))
        };
        let numbers = div()
            .id(("changes-row-numbers", section * 1_000_000 + row))
            .flex()
            .flex_none()
            .h_full()
            .items_center()
            .cursor(CursorStyle::PointingHand)
            .child(number(at.old))
            .child(number(at.new))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.diff.picked = Some(Picked { section, anchor: row, head: row });
                    this.diff.dragging = true;
                    cx.notify();
                }),
            );
        div()
            .id(("changes-row", section * 1_000_000 + row))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(px(ROW))
            .when_some(bg, |this, bg| this.bg(bg))
            .when(hovered && !picked, |this| this.bg(t.veil(0x0d)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some((section, row))
                } else if this.diff.hovered == Some((section, row)) {
                    None
                } else {
                    this.diff.hovered
                };
                if next != this.diff.hovered {
                    this.diff.hovered = next;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if this.diff.dragging
                    && event.pressed_button == Some(MouseButton::Left)
                    && let Some(picked) = this.diff.picked.as_mut()
                    && picked.section == section
                    && picked.head != row
                {
                    picked.head = row;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.diff.dragging = false;
                    // On read-only diffs (History/PR), picking a context line
                    // offers no actions, so clear it.
                    if let Some(picked) = this.diff.picked
                        && let Some(section) = this.diff.sections.get(picked.section)
                        && section.kind == SectionKind::View
                        && section.diff.part_of_rows(picked.rows()).is_none()
                    {
                        this.diff.picked = None;
                    }
                    cx.notify();
                }),
            )
            .when(!picked, |this| {
                this.when_some(thread_bar, |this, color| this.child(div().absolute().left_0().top_0().w(px(3.)).h_full().bg(color)))
            })
            // The pick lies over the line's own tint, as a selection does.
            .when(picked, |this| {
                this.child(div().absolute().left_0().top_0().size_full().bg(with_alpha(t.blue, 0x2e)))
                    .child(div().absolute().left_0().top_0().w(px(3.)).h_full().bg(t.blue))
            })
            .child(lane)
            .child(numbers)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(SIGN))
                    .justify_center()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(sign_color)
                    .child(sign),
            )
            .child(code)
            .when(hovered && changed && kind != SectionKind::View && self.diff.picked.is_none(), |this| {
                // Clear of the line's end, out of the way of the pointer on it.
                let (shown, _) = truncate_line(file.line(side, line));
                let width = shown.chars().count() as f32 * ADVANCE;
                this.child(self.render_line_actions(section, row, kind, CODE_X + width + 69., t, cx))
            })
            .when(picked_first, |this| {
                this.children(self.render_line_tools(t, cx).map(|bar| {
                    div().absolute().left(px(150.)).top(px(-6.)).child(
                        deferred(anchored().anchor(Anchor::BottomLeft).snap_to_window_with_margin(px(8.)).child(bar)).with_priority(2),
                    )
                }))
            })
            .into_any_element()
    }

    /// Undo line · Keep line · Comment · Ask, at the end of the hovered line.
    fn render_line_actions(&self, section: usize, row: usize, kind: SectionKind, left: f32, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let chip = |id: &'static str, label: &'static str, color: Hsla, act: HunkAct, cx: &mut Context<Self>| {
            div()
                .id(id)
                .control(accesskit::Role::Button, label, t)
                .py(px(1.))
                .px(px(7.))
                .rounded(px(4.))
                .text_size(px(11.5))
                .text_color(color)
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x12)))
                .on_click(cx.listener(move |this, _, window, cx| this.act_on_rows(section, row..row + 1, act, window, cx)))
                .child(label)
        };
        let chips: Vec<Stateful<Div>> = match kind {
            SectionKind::Agent => vec![
                chip("changes-undo-line", "Undo line", t.text_secondary, HunkAct::Undo, cx),
                chip("changes-keep-line", "Keep line", t.blue, HunkAct::Keep, cx),
            ],
            SectionKind::Unstaged => vec![
                chip("changes-undo-line", "Undo line", t.text_secondary, HunkAct::Discard, cx),
                chip("changes-stage-line", "Stage line", t.blue, HunkAct::Stage, cx),
            ],
            SectionKind::Staged => vec![chip("changes-unstage-line", "Unstage line", t.blue, HunkAct::Unstage, cx)],
            SectionKind::View => Vec::new(),
        };
        div()
            .absolute()
            .left(px(left))
            .top(px(0.))
            .flex()
            .items_center()
            .gap(px(2.))
            .h(px(20.))
            .px(px(3.))
            .rounded(px(6.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .children(chips)
            .child(
                div()
                    .id("changes-comment-line")
                    .control(accesskit::Role::Button, "Comment on this line", t)
                    .py(px(1.))
                    .px(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x12)))
                    .on_click(cx.listener(move |this, _, window, cx| this.comment_on_rows(section, row..row + 1, window, cx)))
                    .child(Icon::new(IconName::MessagesSquare).size(px(13.)).text_color(t.blue)),
            )
            .child(
                div()
                    .id("changes-ask-line")
                    .control(accesskit::Role::Button, "Ask AI about this line", t)
                    .py(px(1.))
                    .px(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x12)))
                    .on_click(cx.listener(move |this, _, window, cx| this.ask_about_rows(section, row..row + 1, window, cx)))
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple)),
            )
    }

    /// The bar over picked lines: how many, Keep/Undo/Stage, Comment, Ask,
    /// Back to Worker.
    fn render_line_tools(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picked = self.diff.picked?;
        if self.diff.dragging {
            return None;
        }
        let section = self.diff.sections.get(picked.section)?;
        let rows = picked.rows();
        let part = section.diff.part_of_rows(rows.clone());
        let kind = section.kind;
        if kind == SectionKind::View && part.is_none() {
            return None;
        }
        let lines = part.as_ref().map_or_else(|| rows.len(), |part| part.old.len() + part.new.len());
        let button = |id: &'static str, label: &'static str, act: HunkAct, cx: &mut Context<Self>| {
            let rows = rows.clone();
            div()
                .id(id)
                .control(accesskit::Role::Button, label, t)
                .py(px(3.))
                .px(px(8.))
                .rounded(px(5.))
                .text_size(px(12.))
                .text_color(t.text)
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x12)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act_on_rows(picked.section, rows.clone(), act, window, cx);
                    this.diff.picked = None;
                }))
                .child(label)
        };
        let acts: Vec<Stateful<Div>> = if part.is_some() {
            match kind {
                SectionKind::Agent => {
                    vec![button("changes-keep-lines", "Keep", HunkAct::Keep, cx), button("changes-undo-lines", "Undo", HunkAct::Undo, cx)]
                }
                SectionKind::Unstaged => {
                    vec![
                        button("changes-stage-lines", "Stage", HunkAct::Stage, cx),
                        button("changes-undo-lines", "Undo", HunkAct::Discard, cx),
                    ]
                }
                SectionKind::Staged => vec![button("changes-unstage-lines", "Unstage", HunkAct::Unstage, cx)],
                SectionKind::View => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let has_acts = !acts.is_empty();
        let comment = (kind != SectionKind::View).then(|| {
            let rows = rows.clone();
            div()
                .id("changes-comment-lines")
                .control(accesskit::Role::Button, "Comment on these lines", t)
                .flex()
                .items_center()
                .gap(px(5.))
                .py(px(3.))
                .pl(px(7.))
                .pr(px(8.))
                .rounded(px(5.))
                .text_size(px(12.))
                .text_color(t.blue)
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x12)))
                .on_click(cx.listener(move |this, _, window, cx| this.comment_on_rows(picked.section, rows.clone(), window, cx)))
                .child(Icon::new(IconName::MessagesSquare).size(px(13.)).text_color(t.blue))
                .child("Comment")
        });
        let back = (kind == SectionKind::Agent).then(|| {
            let rows = rows.clone();
            div()
                .id("changes-back-to-agent")
                .control(accesskit::Role::Button, "Back to Worker", t)
                .flex()
                .items_center()
                .gap(px(5.))
                .py(px(3.))
                .pl(px(7.))
                .pr(px(8.))
                .rounded(px(5.))
                .text_size(px(12.))
                .text_color(t.text)
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x12)))
                .on_click(cx.listener(move |this, _, window, cx| this.back_to_agent(picked.section, rows.clone(), window, cx)))
                .child(Icon::new(IconName::Pencil).size(px(13.)).text_color(t.pink))
                .child("Back to Worker")
        });
        let ask_rows = rows.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(3.))
                .rounded(px(8.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.veil(0x1f))
                .shadow(vec![t.drop_shadow(8., 22., 0x90)])
                .child(div().py(px(3.)).px(px(8.)).text_size(px(12.)).text_color(t.text_muted).child(if lines == 1 {
                    "1 line".to_string()
                } else {
                    format!("{lines} lines")
                }))
                .children(acts)
                .when(has_acts || kind != SectionKind::View, |this| this.child(div().w(px(1.)).h(px(16.)).bg(t.veil(0x1f))))
                .children(comment)
                .child(
                    div()
                        .id("changes-ask-lines")
                        .control(accesskit::Role::Button, "Ask AI about these lines", t)
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .py(px(3.))
                        .pl(px(7.))
                        .pr(px(8.))
                        .rounded(px(5.))
                        .text_size(px(12.))
                        .text_color(t.purple)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.veil(0x12)))
                        .on_click(cx.listener(move |this, _, window, cx| this.ask_about_rows(picked.section, ask_rows.clone(), window, cx)))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                        .child("Ask"),
                )
                .children(back)
                .into_any_element(),
        )
    }

    /// Where row `row` of section `section` is from the top of the list, and
    /// where its hunk's header is (its first row when it has none), as
    /// [`Self::render_body`] places them.
    fn row_place(&self, section: usize, row: usize, whole: bool) -> Option<(f32, f32)> {
        let split = self.diff.split;
        let mut top = if split { COLUMNS } else { 0. };
        let several = self.diff.sections.len() > 1;
        for (ix, current) in self.diff.sections.iter().enumerate() {
            if several {
                top += STRIP;
            }
            let all_new = current.diff.old.is_empty() && whole;
            let total = current.diff.hunks.len();
            let shown = if all_new { total } else { hunks::shown(total, self.diff.expanded) };
            for hunk in current.diff.hunks.iter().take(shown) {
                let header = top;
                if !all_new {
                    top += HEADER;
                }
                let rows = if split { &hunk.side_rows } else { &hunk.rows };
                if ix == section && rows.contains(&row) {
                    return Some((header, top + (row - rows.start) as f32 * ROW));
                }
                top += rows.len() as f32 * ROW;
            }
            if shown < total {
                top += MORE;
            }
        }
        None
    }

    /// "This change is too big to show right away".
    fn render_too_big(&self, path: &Path, lines: usize, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let open = path.to_path_buf();
        let summarise = path.to_path_buf();
        empty_note(IconName::FileText, t.veil(0x0f), t.text_secondary, "This change is too big to show right away", &format!("{} lines changed. Showing it can take a few seconds.", super::files::thousands(lines)), 300., t)
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(crate::kit::Btn::new("changes-show-anyway", "Show anyway").on_click(cx.listener(|this, _, _, cx| {
                        this.diff.show_big = true;
                        this.diff.expanded = true;
                        cx.notify();
                    })))
                    .child(crate::kit::Btn::new("changes-big-open", "Open file").on_click(cx.listener(move |this, _, window, cx| this.open_in_editor(open.clone(), 0, window, cx)))),
            )
            .child(super::files::ai_button("changes-summarise", "Summarise what changed", t, cx.listener(move |this, _, window, cx| {
                let path = summarise.to_string_lossy().into_owned();
                this.give(format!("Summarise what changed in {path} (`git diff HEAD -- {path}`): what kinds of changes, and anything worth a closer look. Don't edit anything."), window, cx);
            })))
    }
}

/// What a hunk or line action does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkAct {
    Keep,
    Undo,
    Stage,
    Unstage,
    Discard,
}

/// The file at `path` as it is now, to bring back after some of its lines
/// are thrown away; what they leave is read once they are gone.
fn undone_file(root: Option<&Path>, path: &Path) -> Option<super::Undone> {
    let relative = path.strip_prefix(root?).ok()?.to_string_lossy().replace('\\', "/");
    let before = Some(std::fs::read(path).ok()?);
    Some(super::Undone {
        path: relative,
        files: vec![crate::changes::Snapshot { path: path.to_path_buf(), before, after: None }],
        at: std::time::Instant::now(),
    })
}

impl ChangesPage {
    /// Act on hunk `number` of section `section`.
    fn act_on_hunk(&mut self, section: usize, number: usize, act: HunkAct, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.diff.sections.get(section).and_then(|section| section.diff.hunks.get(number)).cloned() else { return };
        self.act_on_rows(section, hunk.rows, act, window, cx);
    }

    /// Act on the changed lines among rows `rows` of section `section`.
    fn act_on_rows(&mut self, section: usize, rows: Range<usize>, act: HunkAct, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.diff.sections.get(section) else { return };
        let (set, file, revision, diff) = (at.set.clone(), at.file, at.revision, at.diff.clone());
        let Some(part) = diff.part_of_rows(rows.clone()) else { return };
        // Your lines thrown away: the file as it was, to bring back from
        // History or with Ctrl+Z, as a whole file undone is.
        let undone = if act == HunkAct::Discard { undone_file(self.root.as_deref(), &at.path) } else { None };
        let task = match act {
            HunkAct::Keep => {
                let text = diff.with_rows(rows);
                if let Err(error) = set.update(cx, |set, cx| set.keep_text(file, revision, text, cx)) {
                    Self::fail(window, cx, format!("{error:?}"));
                }
                self.after_keep_or_undo(&set, cx);
                return;
            }
            HunkAct::Undo => set.update(cx, |set, cx| set.act_on_part(file, revision, Act::Undo, part, cx)),
            HunkAct::Stage => set.update(cx, |set, cx| set.act_on_part(file, revision, Act::Stage, part, cx)),
            HunkAct::Unstage => set.update(cx, |set, cx| set.act_on_part(file, revision, Act::Unstage, part, cx)),
            HunkAct::Discard => set.update(cx, |set, cx| set.act_on_part(file, revision, Act::Discard, part, cx)),
        };
        let agent = act == HunkAct::Undo;
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Err(error) => Self::fail(window, cx, error),
                    Ok(_) => {
                        if let Some(mut undone) = undone {
                            for file in &mut undone.files {
                                file.after = std::fs::read(&file.path).ok();
                            }
                            let (name, _) = model::name_and_folder(&undone.path);
                            crate::workspace::notify(
                                window,
                                cx,
                                crate::project::NoticeLevel::Info,
                                format!(
                                    concat!(
                                        "Undid lines in {}. ",
                                        crate::actions::secondary_name!(),
                                        "+Z or History \u{203a} Bring back puts them back."
                                    ),
                                    name
                                ),
                            );
                            this.undone.push(undone);
                            // The Ctrl+Z the notice offers reaches the page,
                            // unless a text box has the keys.
                            if !this.focus_handle.contains_focused(window, cx) {
                                this.focus_handle.focus(window, cx);
                            }
                        }
                    }
                }
                if agent {
                    this.after_keep_or_undo(&set, cx);
                } else {
                    this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                }
            });
        })
        .detach();
    }

    /// An agent's lines were kept or undone: the task may be all done.
    fn after_keep_or_undo(&mut self, set: &Entity<ChangeSet>, cx: &mut Context<Self>) {
        if let Some((session, _)) = set.read(cx).agent_session() {
            let session = session.clone();
            self.after_settle(session, cx);
        }
    }

    /// The picked rows' text, quoted with their file and lines.
    fn quote(&self, section: usize, rows: Range<usize>) -> Option<(String, String)> {
        let section = self.diff.sections.get(section)?;
        let part = section.diff.part_of_rows(rows.clone());
        let display = self
            .root
            .as_deref()
            .and_then(|root| section.path.strip_prefix(root).ok())
            .map_or_else(|| section.path.to_string_lossy().into_owned(), |path| path.to_string_lossy().replace('\\', "/"));
        let mut text = String::new();
        let mut first_new: Option<usize> = None;
        let mut last_new: Option<usize> = None;
        for row in rows {
            let at = section.diff.diff.row(row);
            let (sign, side, line) = match at.kind {
                RowKind::Removed => ('-', Side::Old, at.old?),
                RowKind::Added => ('+', Side::New, at.new?),
                RowKind::Context => (' ', Side::New, at.new?),
            };
            if side == Side::New {
                first_new.get_or_insert(line);
                last_new = Some(line);
            }
            text.push(sign);
            text.push_str(section.diff.line(side, line));
            text.push('\n');
        }
        let lines = match part {
            Some(part) if part.new.is_empty() => format!("{display} (removed lines near line {})", part.new.start + 1),
            Some(part) => format!("{display}:{}-{}", part.new.start + 1, part.new.end),
            None => match (first_new, last_new) {
                (Some(start), Some(end)) if start == end => format!("{display}:{}", start + 1),
                (Some(start), Some(end)) => format!("{display}:{}-{}", start + 1, end + 1),
                _ => return None,
            },
        };
        Some((lines, text))
    }

    /// Ask: a new task asking about the lines.
    fn ask_about_rows(&mut self, section: usize, rows: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((place, text)) = self.quote(section, rows) else { return };
        self.diff.picked = None;
        self.give(format!("Explain this change in {place}. Don't edit anything.\n\n```diff\n{text}```"), window, cx);
    }

    /// Back to the agent: tell the task that wrote the lines what to look
    /// at again (its composer is where the rest is said).
    fn back_to_agent(&mut self, section: usize, rows: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((place, text)) = self.quote(section, rows) else { return };
        let Some(set) = self.diff.sections.get(section).map(|section| section.set.clone()) else { return };
        let Some(session) = set.read(cx).agent_session().map(|(session, _)| session.clone()) else { return };
        self.diff.picked = None;
        session.update(cx, |session, cx| {
            session.prompt(
                format!("Look at these lines you changed in {place} again; they are not right yet:\n\n```diff\n{text}```"),
                Vec::new(),
                cx,
            )
        });
        self.open_chat(session, window, cx);
    }
    /// One side-by-side row: old on the left, new on the right, with a hover
    /// comment trigger on either side.
    #[allow(clippy::too_many_arguments)] // Matches render_row's per-row arguments.
    fn render_side_row(
        &self,
        section: usize,
        row: usize,
        file: &Arc<FileDiff>,
        colors: &Arc<[Highlights; 2]>,
        kind: SectionKind,
        file_threads: &[Thread],
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = file.diff.side_row(row);
        let hovered = self.diff.hovered == Some((section, row));
        let thread_bar = file_threads
            .iter()
            .find(|thread| !thread.state.is_closed() && comments::side_row_matches_anchor(&at, &thread.anchor))
            .map(|thread| (thread.anchor.side, comments::thread_marker_color(thread, t)));
        let half = |line: Option<usize>, side: Side, cx: &mut Context<Self>| {
            let changed = match at.kind {
                SideKind::Context => false,
                SideKind::Modified => true,
                SideKind::Removed => side == Side::Old,
                SideKind::Added => side == Side::New,
            };
            let bg = changed.then(|| if side == Side::Old { with_alpha(t.red, 0x17) } else { with_alpha(t.green, 0x17) });
            let bar = thread_bar.filter(|(s, _)| match side {
                Side::Old => *s == dove_review::Side::Old,
                Side::New => *s == dove_review::Side::New,
            });
            let can_comment = hovered && kind != SectionKind::View && line.is_some();
            div()
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .h_full()
                .when_some(bg, |this, bg| this.bg(bg))
                .when_some(bar, |this, (_, color)| this.child(div().absolute().left_0().top_0().w(px(3.)).h_full().bg(color)))
                .child(div().flex().flex_none().items_center().justify_center().w(px(LANE)).h_full().when(can_comment, |this| {
                    let tag = if side == Side::Old { 0usize } else { 1usize };
                    this.child(
                        div()
                            .id(("changes-side-comment", (section * 2 + tag) * 1_000_000 + row))
                            .control(accesskit::Role::Button, "Comment on this line", t)
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(15.))
                            .rounded(px(4.))
                            .bg(t.blue)
                            .cursor_pointer()
                            .hover(|this| this.opacity(0.85))
                            .on_click(cx.listener(move |this, _, window, cx| this.comment_on_side_row(section, side, row, window, cx)))
                            .child(Icon::new(IconName::Plus).size(px(11.)).text_color(white())),
                    )
                }))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .justify_end()
                        .w(px(34.))
                        .pr(px(8.))
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .children(line.map(|line| (line + 1).to_string())),
                )
                .children(line.map(|line| code_text(file, colors, side, line, side == Side::Old && changed, t)))
        };
        div()
            .id(("changes-side-row", section * 1_000_000 + row))
            .flex()
            .flex_none()
            .h(px(ROW))
            .when(hovered, |this| this.bg(t.veil(0x0d)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some((section, row))
                } else if this.diff.hovered == Some((section, row)) {
                    None
                } else {
                    this.diff.hovered
                };
                if next != this.diff.hovered {
                    this.diff.hovered = next;
                    cx.notify();
                }
            }))
            .child(half(at.old, Side::Old, cx))
            .child(div().flex_none().w(px(1.)).h_full().bg(t.veil(0x0f)))
            .child(half(at.new, Side::New, cx))
            .into_any_element()
    }
}

/// One line's code: syntax colours from its side's whole text, or the
/// removed-line ink.
fn code_text(file: &FileDiff, colors: &[Highlights; 2], side: Side, line: usize, removed: bool, t: &Tokens) -> Div {
    let range = file.range(side, line);
    let full = file.line(side, line);
    let (text, truncated) = truncate_line(full);
    let body = div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().font_family(t.mono_font.clone()).text_size(px(12.5));
    if removed {
        return body.text_color(t.removed_text).child(expand_tabs(text, truncated));
    }
    let highlights = match side {
        Side::Old => &colors[0],
        Side::New => &colors[1],
    };
    if text.contains('\t') || highlights.is_empty() {
        return body.text_color(t.code_text).child(expand_tabs(text, truncated));
    }
    let shown_range = range.start..range.start + text.len();
    let spans: Vec<(Range<usize>, HighlightStyle)> = highlights
        .within(&shown_range)
        .iter()
        .filter_map(|(span, style)| {
            let start = (span.start as usize).max(shown_range.start) - shown_range.start;
            let end = (span.end as usize).min(shown_range.end) - shown_range.start;
            (start < end && text.is_char_boundary(start) && text.is_char_boundary(end)).then_some((start..end, *style))
        })
        .collect();
    let label = if truncated {
        let mut s = String::with_capacity(text.len() + '…'.len_utf8());
        s.push_str(text);
        s.push('…');
        SharedString::from(s)
    } else {
        SharedString::from(text.to_string())
    };
    body.text_color(t.code_text).child(StyledText::new(label).with_highlights(spans))
}

fn truncate_line(text: &str) -> (&str, bool) {
    if text.len() <= MAX_DISPLAY_LINE_BYTES {
        return (text, false);
    }
    let mut end = MAX_DISPLAY_LINE_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn expand_tabs(text: &str, truncated: bool) -> SharedString {
    if text.contains('\t') {
        let mut expanded = text.replace('\t', "    ");
        if truncated {
            expanded.push('…');
        }
        expanded.into()
    } else if truncated {
        let mut out = String::with_capacity(text.len() + '…'.len_utf8());
        out.push_str(text);
        out.push('…');
        out.into()
    } else {
        SharedString::from(text.to_string())
    }
}

/// "Before · last commit | After · now" over a side-by-side diff.
fn split_columns(kind: Option<SectionKind>, t: &Tokens) -> Div {
    let before = match kind {
        Some(SectionKind::Agent) => "Before · before the agent",
        Some(SectionKind::Unstaged) => "Before · staged",
        Some(SectionKind::View) => "Before · its parent",
        _ => "Before · last commit",
    };
    let after = match kind {
        Some(SectionKind::Staged) => "After · staged",
        Some(SectionKind::View) => "After · this commit",
        _ => "After · now",
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(COLUMNS))
        .px(px(14.))
        .border_b_1()
        .border_color(t.veil(0x0f))
        .text_size(px(11.5))
        .text_color(t.text_muted)
        .child(div().flex_1().child(before))
        .child(div().flex_1().child(after))
}

/// "STAGED" over the staged part of a file that is staged in part.
fn section_strip(kind: SectionKind, t: &Tokens) -> Div {
    let label = match kind {
        SectionKind::Staged => "Staged · goes into the next commit",
        _ => "Not staged",
    };
    super::files::section(crate::kit::section_label(label, t.text_muted), None).h(px(STRIP)).pt(px(10.)).pb(px(6.))
}

/// The part of the diff's list in sight (with a margin) while the list is
/// built: only what is there is built, the rest is blank space of the same
/// height, so a change of thousands of lines costs what a screenful does
/// and the list scrolls as far as it would with every row in it.
struct Sight {
    top: f32,
    bottom: f32,
    /// How far down the list has come.
    y: f32,
    /// Blank space not placed yet.
    gap: f32,
    rows: Vec<AnyElement>,
}

impl Sight {
    /// Whether something `height` tall, next in the list, is in sight; if
    /// not, it is passed as blank space.
    fn sees(&mut self, height: f32) -> bool {
        let seen = self.y + height > self.top && self.y < self.bottom;
        if !seen {
            self.skip(height);
        }
        seen
    }

    fn skip(&mut self, height: f32) {
        self.gap += height;
        self.y += height;
    }

    fn push(&mut self, height: f32, row: AnyElement) {
        self.close_gap();
        self.rows.push(row);
        self.y += height;
    }

    fn close_gap(&mut self) {
        if self.gap > 0. {
            self.rows.push(div().flex_none().h(px(self.gap)).into_any_element());
            self.gap = 0.;
        }
    }

    /// Of the next `count` line rows, the ones in sight; those above it are
    /// passed as blank space.
    fn rows_in_sight(&mut self, count: usize) -> Range<usize> {
        let first = (((self.top - self.y) / ROW).floor().max(0.) as usize).min(count);
        let end = (((self.bottom - self.y) / ROW).ceil().max(0.) as usize).clamp(first, count);
        self.skip(first as f32 * ROW);
        first..end
    }
}

/// "Kept. This file is now part of your changes."
fn kept_note(t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(40.))
        .px(px(14.))
        .bg(t.panel_bg)
        .border_b_1()
        .border_color(t.veil(0x0f))
        .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
        .child(div().text_size(px(12.5)).text_color(t.text_secondary).child("Kept. This file is now part of your changes."))
}

/// The plan step a file was changed for ("step 2: work out where a dragged
/// tab lands"): the step in progress when the file was last edited.
fn review_step(session: &Entity<crate::agents::AgentSession>, file: &ChangeFile, cx: &App) -> Option<String> {
    let path = file.new_path.as_deref().or(file.old_path.as_deref())?;
    let session = session.read(cx);
    super::review::step_of_edit(session.items(), session.cwd(), path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn lines_undone_keep_the_whole_file_to_bring_back() {
        let root = std::env::temp_dir().join(format!("dove-undone-lines-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let file = root.join("src").join("lib.rs");
        std::fs::write(&file, "kept\nthrown away\n").unwrap();
        let undone = undone_file(Some(root.as_path()), &file).unwrap();
        assert_eq!(undone.path, "src/lib.rs");
        assert_eq!(undone.files[0].path, file);
        assert_eq!(undone.files[0].before.as_deref(), Some(&b"kept\nthrown away\n"[..]), "the file as it was before its lines went");
        assert!(undone_file(None, &file).is_none());
        assert!(undone_file(Some(root.join("elsewhere").as_path()), &file).is_none(), "a file outside the repository");
        let _ = std::fs::remove_dir_all(&root);
    }
}
