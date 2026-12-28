//! Blame in the editor (frame "Dove IDE · Code view · blame: who changed
//! each line" and the first row of the sheet "Git: blame, history,
//! branches and pull requests").
//!
//! Ctrl Alt B shows, left of the line numbers, who last changed each line:
//! the agent (in its colour, over a tint of it) or the person, the
//! commit's summary and how long ago, with a bar coloured by age; the bar
//! above says what the colours mean. Hovering a line shows its commit's
//! card: the task an agent's change came from (Open the task), the commit
//! (See the change in the Changes view) and the line's history. With
//! Settings › Git and GitHub › Blame on the current line on (it is off) and
//! the column hidden, the line you're on carries a quiet note at its end
//! ("you, 5 days ago · Gutter: cache blame per file"); hovering the note
//! shows the same card. A file's history and a line's history open over
//! the code (the sheet's "A file's history" and "Line history").

use std::{collections::HashMap, sync::Arc, time::Duration};

use dove_git::{
    blame::{Age, Blame, BlameCommit},
    history::{LineVersion, Stat},
    log::CommitInfo,
};
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{LineAnnotation, LineAnnotationCollection};
use gpui_kit::component::{
    Icon,
    input::{LineBackground, LineBackgroundCollection, LineMargin, MarginLine, RopeExt as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{FilePanel, gutter};
use crate::{
    kit::{Btn, role_icon},
    pages::changes::gitkit::{self, Mark, Who},
    panes::file_icon,
    theme::{Tokens, tokens, with_alpha},
};

/// The blame column's width.
const COLUMN: f32 = 236.;
const CARD_WIDTH: f32 = 430.;
const PANEL_WIDTH: f32 = 460.;
/// How long the card waits for the pointer on its way from the line to it.
const LINGER: Duration = Duration::from_millis(300);
/// How many commits a file's history lists.
const HISTORY_LIMIT: usize = 200;

/// A file's blame and who helped make its commits.
pub(super) struct FileBlame {
    blame: Blame,
    me: Option<String>,
    agents: HashMap<String, Vec<String>>,
    tasks: HashMap<String, Vec<String>>,
}

impl FileBlame {
    fn who(&self, commit: &BlameCommit) -> Who {
        Who::of(&commit.author, &commit.email, self.me.as_deref(), self.agents.get(&commit.id))
    }

    fn task(&self, id: &str) -> Option<String> {
        self.tasks.get(id).and_then(|tasks| tasks.first()).cloned()
    }
}

/// A file's commits for its history, with who helped make them.
pub(super) struct FileHistory {
    commits: Vec<CommitInfo>,
    me: Option<String>,
    agents: HashMap<String, Vec<String>>,
    tasks: HashMap<String, Vec<String>>,
}

/// The file history's filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Agents,
    People,
}

impl Filter {
    /// Whether a commit `agents` helped make (or none did) is listed.
    fn keeps(self, helped: bool) -> bool {
        match self {
            Self::All => true,
            Self::Agents => helped,
            Self::People => !helped,
        }
    }
}

type Read<T> = Option<Result<Arc<T>, SharedString>>;

/// The history open over the code.
enum History {
    File { filter: Filter, read: Read<FileHistory> },
    Line { line: usize, read: Read<Vec<LineVersion>> },
}

/// Where the commit card shows: for `line`, its top-left at `at` (window
/// coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
struct CardAt {
    line: usize,
    at: Point<Pixels>,
}

#[derive(Default)]
pub(super) struct BlameView {
    /// The column shows (Ctrl Alt B).
    shown: bool,
    data: Option<Arc<FileBlame>>,
    reading: Option<Task<()>>,
    /// The text or git changed during the read: read once more after it.
    again: bool,
    card: Option<CardAt>,
    card_hovered: bool,
    linger: Option<Task<()>>,
    stats: HashMap<String, Stat>,
    note: Option<LineAnnotationCollection>,
    noted: Option<(usize, SharedString)>,
    tint: Option<LineBackgroundCollection>,
    history: Option<History>,
    history_task: Option<Task<()>>,
}

impl FilePanel {
    /// The repository and the file's path in it.
    fn blame_place(&self, cx: &App) -> Option<(std::path::PathBuf, String)> {
        let project = self.deps.project.read(cx);
        Some((project.git_root()?.to_path_buf(), project.git_relative(&self.path)?))
    }

    /// Read the blame again (the text changed, or git did).
    pub(super) fn refresh_blame(&mut self, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.view_only {
            return;
        }
        let line_note = self.deps.project.read(cx).git_root().is_some_and(crate::pages::settings::git::blame_line);
        if !blame_wanted(self.blame.shown, line_note, self.blame.history.is_some()) {
            // Nothing shows it: no git work, and no old read left to show
            // once something does.
            self.blame.reading = None;
            self.blame.again = false;
            if self.blame.data.take().is_some() {
                self.apply_blame(cx);
            }
            return;
        }
        // One read at a time: a git blame can't be stopped once started.
        if self.blame.reading.is_some() {
            self.blame.again = true;
            return;
        }
        let Some((root, relative)) = self.blame_place(cx) else {
            self.blame.data = None;
            self.apply_blame(cx);
            return;
        };
        // The unsaved text with the file's own line endings, as git would
        // read it from disk: else a CRLF file differs on every line.
        let contents = self.dirty.then(|| with_line_ending(self.editor.read(cx).text().to_string(), self.line_ending));
        let job = cx.background_executor().spawn(async move {
            let blame = dove_git::blame::file(&root, &relative, contents.as_deref()).ok()?;
            let ids: Vec<String> = blame.commits.iter().filter(|commit| !commit.is_uncommitted()).map(|commit| commit.id.clone()).collect();
            Some(FileBlame {
                me: dove_git::blame::me(&root),
                agents: dove_git::sync::assisted(&root, &ids).unwrap_or_default(),
                tasks: dove_git::sync::tasks(&root, &ids).unwrap_or_default(),
                blame,
            })
        });
        self.blame.reading = Some(cx.spawn(async move |this, cx| {
            let data = job.await;
            let _ = this.update(cx, |this, cx| {
                this.blame.reading = None;
                this.blame.data = data.map(Arc::new);
                this.apply_blame(cx);
                cx.notify();
                if std::mem::take(&mut this.blame.again) {
                    this.refresh_blame(cx);
                }
            });
        }));
    }

    /// Settings changed: Blame on the current line may have turned on, and
    /// it needs the blame.
    pub(super) fn blame_setting_changed(&mut self, cx: &mut Context<Self>) {
        if self.blame.data.is_none() && self.blame.reading.is_none() {
            self.refresh_blame(cx);
        }
    }

    /// Ctrl Alt B: show the column, or hide it.
    pub(super) fn toggle_blame(&mut self, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        self.blame.shown = !self.blame.shown;
        self.blame.card = None;
        if self.blame.data.is_none() {
            self.refresh_blame(cx);
        }
        self.apply_blame(cx);
        cx.notify();
    }

    /// Put the column (or none), the agents' tints and the note on the
    /// editor.
    fn apply_blame(&mut self, cx: &mut Context<Self>) {
        let shown = self.blame.shown && self.blame.data.is_some();
        let geometry = if shown {
            gpui_kit::component::input::GutterGeometry {
                min_column: gutter::GEOMETRY.min_column + px(COLUMN),
                number_left: gutter::GEOMETRY.number_left + px(COLUMN),
                lane_left: gutter::GEOMETRY.lane_left + px(COLUMN),
                ..gutter::GEOMETRY
            }
        } else {
            gutter::GEOMETRY
        };
        let margin = match (&self.blame.data, shown) {
            (Some(data), true) => Some(LineMargin::new(px(COLUMN), column_renderer(data.clone(), cx.weak_entity()))),
            _ => None,
        };
        let t = tokens(cx);
        let tints: Vec<LineBackground> = match (&self.blame.data, shown) {
            (Some(data), true) => {
                let rope = self.editor.read(cx).text().clone();
                let lines = rope.lines_len();
                data.blame
                    .lines
                    .iter()
                    .enumerate()
                    .take(lines)
                    .filter_map(|(line, &commit)| {
                        let role = data.who(&data.blame.commits[commit]).role?;
                        Some(LineBackground::new(
                            rope.line_start_offset(line)..rope.line_end_offset(line),
                            with_alpha(role.color(&t), 0x0d),
                        ))
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        self.editor.update(cx, |editor, cx| {
            editor.set_gutter_geometry(Some(geometry), cx);
            editor.set_line_margin(margin, cx);
        });
        match &self.blame.tint {
            Some(tint) => tint.set(tints, cx),
            None if !tints.is_empty() => {
                let tint = self.editor.update(cx, |editor, cx| editor.create_line_backgrounds_collection(tints, cx));
                self.blame.tint = Some(tint);
            }
            None => {}
        }
        self.sync_blame_note(cx);
    }

    /// The note at the end of the line you're on: who changed it, when and
    /// why. Only with Settings › Git and GitHub › Blame on the current line
    /// on; never while the column shows, on a line nobody committed, with a
    /// selection, beside an agent's change nobody kept, or while a Ctrl+I
    /// change waits.
    pub(super) fn sync_blame_note(&mut self, cx: &mut Context<Self>) {
        let wanted_here = self.deps.project.read(cx).git_root().is_some_and(crate::pages::settings::git::blame_line)
            && !self.ai.has_change()
            && self.ai.prompt.is_none();
        let editor = self.editor.read(cx);
        let line = editor.cursor_position().line as usize;
        let selecting = !editor.selected_range().is_empty();
        let words = self
            .blame
            .data
            .as_ref()
            .filter(|_| wanted_here && !self.blame.shown && !selecting && !self.rendered && !self.agent_changes.covers(line))
            .and_then(|data| {
                let commit = data.blame.commit_of(line).filter(|commit| !commit.is_uncommitted())?;
                let who = data.who(commit);
                Some(SharedString::from(format!(
                    "{}, {} \u{b7} {}",
                    who.short(),
                    gitkit::long_ago(gitkit::now_unix().saturating_sub(commit.time)),
                    commit.summary
                )))
            });
        let wanted = words.map(|words| (line, words));
        if wanted == self.blame.noted {
            return;
        }
        let rope = self.editor.read(cx).text().clone();
        let notes = match &wanted {
            Some((line, words)) => {
                vec![LineAnnotation::note(rope.line_start_offset(*line)..rope.line_end_offset(*line), words.clone(), tokens(cx).text_faint)]
            }
            None => Vec::new(),
        };
        match &self.blame.note {
            Some(note) => note.set(notes, cx),
            None if !notes.is_empty() => {
                let note = self.editor.update(cx, |editor, cx| editor.create_line_annotations_collection(notes, cx));
                self.blame.note = Some(note);
            }
            None => {}
        }
        if self.blame.card.is_some_and(|card| Some(card.line) != wanted.as_ref().map(|(line, _)| *line)) && !self.blame.shown {
            self.blame.card = None;
        }
        self.blame.noted = wanted;
    }

    /// The pointer moved over the pane: over the note, its card shows.
    pub(super) fn blame_pointer_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.blame.shown {
            return;
        }
        let Some((line, _)) = self.blame.noted.clone() else { return };
        let over = self.editor.read(cx).line_note_bounds().is_some_and(|bounds| bounds.contains(&position));
        if over {
            let Some(note) = self.editor.read(cx).line_note_bounds() else { return };
            let pane = self.bounds.get();
            let left = (note.right() - px(CARD_WIDTH)).max(pane.left() + px(8.));
            self.show_card(CardAt { line, at: point(left, note.bottom() + px(6.)) }, cx);
        } else if self.blame.card.is_some() && !self.blame.card_hovered && self.blame.linger.is_none() {
            self.linger_card(cx);
        }
    }

    /// The pointer is on line `line` of the column (or left it).
    fn blame_line_hovered(&mut self, line: usize, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            if self.blame.card.is_some_and(|card| card.line == line) {
                self.linger_card(cx);
            }
            return;
        }
        // A history open over the code is what you're reading: no card.
        if self.blame.history.is_some() {
            return;
        }
        let Some(data) = self.blame.data.clone() else { return };
        let Some(run) = data.blame.run_at(line) else { return };
        if data.blame.commits[run.commit].is_uncommitted() {
            return;
        }
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let last = run.start + run.len - 1;
        let pane = self.bounds.get();
        // Under the run, 8px down; a run running off the bottom (its last
        // line not laid out) shows it near the pane's bottom, wherever on
        // the run the pointer is, so the card stays put on the way to it.
        let floor = pane.bottom() - px(140.);
        let bottom = editor
            .range_to_bounds(&(rope.line_start_offset(last)..rope.line_start_offset(last)))
            .map_or(floor, |bounds| bounds.bottom().min(floor));
        self.show_card(CardAt { line, at: point(pane.left() + px(60.), bottom + px(8.)) }, cx);
    }

    fn show_card(&mut self, card: CardAt, cx: &mut Context<Self>) {
        self.blame.linger = None;
        if self.blame.card == Some(card) {
            return;
        }
        let id = self.blame.data.as_ref().and_then(|data| data.blame.commit_of(card.line)).map(|commit| commit.id.clone());
        self.blame.card = Some(card);
        if let Some(id) = id.filter(|id| !self.blame.stats.contains_key(id))
            && let Some((root, _)) = self.blame_place(cx)
        {
            let job = cx.background_executor().spawn({
                let id = id.clone();
                async move { dove_git::history::commit_stat(&root, &id) }
            });
            cx.spawn(async move |this, cx| {
                if let Ok(stat) = job.await {
                    let _ = this.update(cx, |this, cx| {
                        this.blame.stats.insert(id, stat);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Hide the card unless the pointer reaches it (or another line) soon.
    fn linger_card(&mut self, cx: &mut Context<Self>) {
        self.blame.linger = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINGER).await;
            let _ = this.update(cx, |this, cx| {
                this.blame.linger = None;
                if !this.blame.card_hovered {
                    this.blame.card = None;
                    cx.notify();
                }
            });
        }));
    }

    /// The file's history over the code.
    pub(super) fn open_file_history(&mut self, cx: &mut Context<Self>) {
        let Some((root, relative)) = self.blame_place(cx) else { return };
        self.blame.card = None;
        self.blame.history = Some(History::File { filter: Filter::All, read: None });
        if self.blame.data.is_none() {
            self.refresh_blame(cx);
        }
        let job = cx.background_executor().spawn(async move {
            let commits = dove_git::sync::file_log(&root, &relative, HISTORY_LIMIT)?;
            let ids: Vec<String> = commits.iter().map(|commit| commit.id.clone()).collect();
            Ok::<_, anyhow::Error>(FileHistory {
                me: dove_git::blame::me(&root),
                agents: dove_git::sync::assisted(&root, &ids).unwrap_or_default(),
                tasks: dove_git::sync::tasks(&root, &ids).unwrap_or_default(),
                commits,
            })
        });
        self.blame.history_task = Some(cx.spawn(async move |this, cx| {
            let read = job.await.map(Arc::new).map_err(|error| SharedString::from(format!("{error:#}")));
            let _ = this.update(cx, |this, cx| {
                if let Some(History::File { read: slot, .. }) = &mut this.blame.history {
                    *slot = Some(read);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Line `line`'s (0-based) history over the code.
    pub(super) fn open_line_history(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some((root, relative)) = self.blame_place(cx) else { return };
        self.blame.card = None;
        self.blame.history = Some(History::Line { line, read: None });
        if self.blame.data.is_none() {
            self.refresh_blame(cx);
        }
        let job = cx.background_executor().spawn(async move { dove_git::history::line_versions(&root, &relative, line as u32 + 1, 20) });
        self.blame.history_task = Some(cx.spawn(async move |this, cx| {
            let read = job.await.map(Arc::new).map_err(|error| SharedString::from(format!("{error:#}")));
            let _ = this.update(cx, |this, cx| {
                if let Some(History::Line { read: slot, .. }) = &mut this.blame.history {
                    *slot = Some(read);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn close_blame_popovers(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.blame.history.is_some() || self.blame.card.is_some();
        self.blame.history = None;
        self.blame.card = None;
        if open {
            cx.notify();
        }
        open
    }

    /// The bar over the code while the column shows.
    pub(super) fn render_blame_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.blame.shown || self.blame.data.is_none() || self.rendered || self.load_error.is_some() {
            return None;
        }
        let t = tokens(cx);
        let swatch = |color: Hsla, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child(div().size(px(8.)).rounded(px(2.)).bg(color))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(label))
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(28.))
                .pl(px(10.))
                .pr(px(12.))
                .bg(t.surface_subtle)
                .border_b_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.text_secondary))
                .child(div().text_size(px(12.)).text_color(t.text).child("Blame: who last changed each line"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(swatch(t.pink, "today"))
                        .child(swatch(t.surface_step(0.451), "this week"))
                        .child(swatch(t.border_default, "older")),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("blame-hide")
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .cursor_pointer()
                        .hover(|this| this.text_color(t.text))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_blame(cx)))
                        .child("Hide blame"),
                )
                .child(crate::kit::kbd("Ctrl Alt B", &t))
                .into_any_element(),
        )
    }

    /// The commit card and the history panel, over the code.
    pub(super) fn render_blame_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut overlays = Vec::new();
        let t = tokens(cx);
        let pane = self.bounds.get();
        if let (Some(card), Some(data)) = (self.blame.card, self.blame.data.as_ref())
            && let Some(commit) = data.blame.commit_of(card.line)
        {
            let left = (card.at.x - pane.left()).min(pane.size.width - px(CARD_WIDTH + 8.)).max(px(8.));
            overlays.push(
                div()
                    .id("blame-card-layer")
                    .absolute()
                    .occlude()
                    .left(left)
                    .top(card.at.y - pane.top())
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.blame.card_hovered = *hovered;
                        if !*hovered {
                            this.linger_card(cx);
                        }
                    }))
                    .child(self.render_commit_card(data, commit, card.line, &t, cx))
                    .into_any_element(),
            );
        }
        if let Some(history) = &self.blame.history {
            let panel = match history {
                History::File { filter, read } => self.render_file_history(*filter, read, &t, cx),
                History::Line { line, read } => self.render_line_history(*line, read, &t, cx),
            };
            overlays.push(
                div()
                    .id("blame-history-layer")
                    .absolute()
                    .top(px(64.))
                    .right(px(24.))
                    .w(px(PANEL_WIDTH))
                    .max_h(pane.size.height - px(96.))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .bg(t.chrome_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
                    .overflow_hidden()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.blame.history = None;
                        cx.notify();
                    }))
                    .child(panel)
                    .into_any_element(),
            );
        }
        overlays
    }

    fn render_commit_card(&self, data: &FileBlame, commit: &BlameCommit, line: usize, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let who = data.who(commit);
        let task = data.task(&commit.id);
        let session = task.as_deref().and_then(|task| {
            crate::tasks::tasks(cx).into_iter().find(|summary| summary.title.as_ref() == task).map(|summary| summary.session)
        });
        let stat = self.blame.stats.get(&commit.id).copied();
        let name = match who.role {
            Some(role) => role.label().to_owned(),
            None => who.author_words(),
        };
        let id = commit.id.clone();
        let mut buttons = div().flex().items_center().gap(px(6.)).pt(px(2.));
        if let Some(session) = session {
            buttons = buttons.child(
                Btn::new("blame-open-task", "Open the task")
                    .primary()
                    .icon(IconName::Bot)
                    .on_click(move |_, window, cx| crate::pages::agents::open_task(session.clone(), window, cx)),
            );
        }
        buttons = buttons
            .child(
                Btn::new("blame-see-change", "See the change")
                    .outline()
                    .on_click(move |_, window, cx| crate::pages::changes::show_commit(id.clone(), window, cx)),
            )
            .child(
                Btn::new("blame-line-history", "Line history")
                    .outline()
                    .on_click(cx.listener(move |this, _, _, cx| this.open_line_history(line, cx))),
            );
        div()
            .w(px(CARD_WIDTH))
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(12.))
            .pb(px(12.))
            .px(px(14.))
            .rounded(px(12.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .when_some(who.role, |this, role| this.child(role_icon(role, 13., t)))
                    .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                    .when_some(task, |this, task| {
                        this.child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(format!("in task {task}")))
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(gitkit::long_ago(gitkit::now_unix().saturating_sub(commit.time))),
                    ),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(19.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(commit.summary.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(div().font_family(t.mono_font.clone()).child(commit.short_id().to_owned()))
                    .when_some(stat, |this, stat| {
                        this.child(crate::pages::changes::model::files(stat.files))
                            .child(div().text_color(t.green).child(format!("+{}", stat.added)))
                            .child(div().text_color(t.red).child(format!("\u{2212}{}", stat.removed)))
                    })
                    .child(div().flex_1())
                    .when(who.role.is_some(), |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
                                .child(format!("kept and committed by {}", who.author_words())),
                        )
                    }),
            )
            .child(buttons)
    }

    fn render_file_history(&self, filter: Filter, read: &Read<FileHistory>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let count = match read {
            Some(Ok(history)) => {
                let n = history.commits.len();
                if n == 1 { "history \u{b7} 1 commit".to_owned() } else { format!("history \u{b7} {n} commits") }
            }
            _ => "history".to_owned(),
        };
        let picked = match filter {
            Filter::All => 0,
            Filter::Agents => 1,
            Filter::People => 2,
        };
        let weak = cx.weak_entity();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(38.))
            .px(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(file_icon(&self.path, t.text_secondary, t).size(px(14.)))
            .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(self.name.clone()))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(count))
            .child(div().flex_1())
            .child(gitkit::seg("blame-history-filter", &["All".into(), "Agents".into(), "People".into()], picked, t, move |ix, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(History::File { filter, .. }) = &mut this.blame.history {
                        *filter = [Filter::All, Filter::Agents, Filter::People][ix];
                    }
                    cx.notify();
                });
            }));
        let body = match read {
            None => note_row("Reading the history\u{2026}", t),
            Some(Err(error)) => note_row(error.clone(), t),
            Some(Ok(history)) => {
                let now = gitkit::now_unix();
                let current = self
                    .blame
                    .data
                    .as_ref()
                    .and_then(|data| data.blame.commit_of(self.editor.read(cx).cursor_position().line as usize))
                    .map(|commit| commit.id.clone());
                let mut rows = div().id("blame-file-history").flex().flex_col().overflow_y_scroll();
                let mut shown = 0;
                for (ix, commit) in history.commits.iter().enumerate() {
                    let who = Who::of(&commit.author, &commit.email, history.me.as_deref(), history.agents.get(&commit.id));
                    if !filter.keeps(who.role.is_some()) {
                        continue;
                    }
                    shown += 1;
                    let task = history.tasks.get(&commit.id).and_then(|tasks| tasks.first()).cloned();
                    let picked = current.as_deref() == Some(commit.id.as_str());
                    rows = rows.child(history_row(ix, commit, &who, task, picked, now, t, cx));
                }
                if shown == 0 {
                    rows = rows.child(note_row(
                        if filter == Filter::Agents { "No agent changed this file." } else { "Nobody but agents changed this file." },
                        t,
                    ));
                }
                rows.into_any_element()
            }
        };
        div().flex().flex_col().min_h_0().child(header).child(body).into_any_element()
    }

    fn render_line_history(&self, line: usize, read: &Read<Vec<LineVersion>>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let count = match read {
            Some(Ok(versions)) if versions.len() == 1 => "1 version".to_owned(),
            Some(Ok(versions)) => format!("{} versions", versions.len()),
            _ => String::new(),
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(38.))
            .px(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.text_secondary))
            .child(
                div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format!("Line {} over time", line + 1)),
            )
            .child(div().flex_1())
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(count));
        let body = match read {
            None => note_row("Reading the line's history\u{2026}", t),
            Some(Err(error)) => note_row(error.clone(), t),
            Some(Ok(versions)) if versions.is_empty() => note_row("No commit changed this line yet.", t),
            Some(Ok(versions)) => {
                let now = gitkit::now_unix();
                let me = self.blame.data.as_ref().and_then(|data| data.me.clone());
                let language = crate::panes::language_for(&self.path);
                let mut list = div().id("blame-line-history").flex().flex_col().overflow_y_scroll();
                for (ix, version) in versions.iter().enumerate() {
                    let agents = self.blame.data.as_ref().and_then(|data| data.agents.get(&version.commit.id).cloned());
                    let who = Who::of(&version.commit.author, &version.commit.email, me.as_deref(), agents.as_ref());
                    // The oldest version wrote the line: plain, as the
                    // sheet's last one. A newer commit that only added
                    // lines (git's diff can pair a rewrite that way) is
                    // still a change, in green.
                    let origin = ix + 1 == versions.len() && version.removed.is_empty();
                    let mut block =
                        div().flex().flex_col().gap(px(4.)).py(px(8.)).px(px(12.)).border_b_1().border_color(t.border_subtle).child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(match who.role {
                                    Some(role) => role_icon(role, 13., t).into_any_element(),
                                    None => Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted).into_any_element(),
                                })
                                .child(div().text_size(px(12.)).text_color(t.text).child(who.words()))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(t.text_muted)
                                        .child(crate::pages::changes::model::ago(now.saturating_sub(version.commit.time))),
                                ),
                        );
                    // An empty side would still highlight as one blank line.
                    if !version.removed.is_empty() {
                        for (text, highlights) in gitkit::highlighted(&version.removed, language, cx) {
                            block = block.child(gitkit::code_row(None, text, highlights, Mark::Removed, t));
                        }
                    }
                    if !version.added.is_empty() {
                        for (text, highlights) in gitkit::highlighted(&version.added, language, cx) {
                            block =
                                block.child(gitkit::code_row(None, text, highlights, if origin { Mark::Plain } else { Mark::Added }, t));
                        }
                    }
                    list = list.child(block);
                }
                list.into_any_element()
            }
        };
        div().flex().flex_col().min_h_0().child(header).child(body).into_any_element()
    }
}

/// The renderer of the blame column: a row per visible line, with the
/// commit's who, why and when on the first line of each run.
fn column_renderer(
    data: Arc<FileBlame>,
    pane: WeakEntity<FilePanel>,
) -> impl Fn(&[MarginLine], &mut Window, &mut App) -> AnyElement + 'static {
    move |lines, _, cx| {
        let t = tokens(cx);
        let now = gitkit::now_unix();
        // The editor's margin sets the code font; the column reads as UI.
        let mut column = div().relative().size_full().font_family(t.ui_font.clone());
        for (ix, line) in lines.iter().enumerate() {
            let Some(&commit_ix) = data.blame.lines.get(line.line) else { continue };
            let commit = &data.blame.commits[commit_ix];
            let who = data.who(commit);
            let first = ix == 0 || line.line == 0 || data.blame.lines.get(line.line - 1) != Some(&commit_ix);
            let (bar, fill) = match (who.role, commit.is_uncommitted()) {
                (_, true) => (t.border_default, None),
                (Some(role), false) => (role.color(&t), Some(with_alpha(role.color(&t), 0x1a))),
                (None, false) => (age_color(Age::of(commit.time, now), &t), None),
            };
            let pane = pane.clone();
            let at = line.line;
            let mut row = div()
                .id(("blame-line", line.line))
                .absolute()
                .left_0()
                .top(line.top)
                .w(px(COLUMN))
                .h(line.height)
                .border_l_2()
                .border_color(bar)
                .when_some(fill, |this, fill| this.bg(fill))
                .on_hover(move |hovered: &bool, _, cx| {
                    let _ = pane.update(cx, |this, cx| this.blame_line_hovered(at, *hovered, cx));
                });
            if first {
                let (name, summary, age) = if commit.is_uncommitted() {
                    ("you".to_owned(), "Not committed yet".to_owned(), "now".to_owned())
                } else {
                    (who.short(), commit.summary.clone(), gitkit::short_age(now.saturating_sub(commit.time)))
                };
                // The top line partly scrolled away (the column is clipped at
                // the code's top, the code itself a little higher) keeps its
                // words whole: moved down only by what the clip would cut
                // off them, past the label's own 3px over its text.
                let hidden = if ix == 0 && line.top < px(-3.) { px(-3.) - line.top } else { px(0.) };
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(20.))
                        .mt(hidden)
                        .pl(px(8.))
                        .pr(px(10.))
                        .when_some(who.role.filter(|_| !commit.is_uncommitted()), |this, role| this.child(role_icon(role, 13., &t)))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.5))
                                .text_color(if who.role.is_some() { t.text } else { t.text_secondary })
                                .child(name),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(summary))
                        .child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(age)),
                );
            }
            column = column.child(row);
        }
        column.into_any_element()
    }
}

/// The bar's colour for a change this old: today's pink, then fainter.
fn age_color(age: Age, t: &Tokens) -> Hsla {
    match age {
        Age::Today => t.pink,
        Age::ThisWeek => t.surface_step(0.451),
        Age::ThisMonth => t.surface_step(0.251),
        Age::Older => t.border_default,
    }
}

/// A file history row: who (an agent's icon, else a branch), the summary,
/// who in words, when, the task it came from, the short id.
#[allow(clippy::too_many_arguments)] // A row is drawn from its commit and what is known about it.
fn history_row(
    ix: usize,
    commit: &CommitInfo,
    who: &Who,
    task: Option<String>,
    picked: bool,
    now: i64,
    t: &Tokens,
    cx: &mut Context<FilePanel>,
) -> Stateful<Div> {
    let id = commit.id.clone();
    let session = task
        .as_deref()
        .and_then(|task| crate::tasks::tasks(cx).into_iter().find(|summary| summary.title.as_ref() == task).map(|summary| summary.session));
    div()
        .id(("blame-history-row", ix))
        .flex()
        .flex_none()
        .gap(px(9.))
        .py(px(8.))
        .px(px(12.))
        .border_b_1()
        .border_color(t.border_subtle)
        .cursor_pointer()
        .when(picked, |this| this.bg(with_alpha(t.blue, 0x24)))
        .when(!picked, |this| this.hover(|this| this.bg(t.surface_hover)))
        .on_click(move |_, window, cx| crate::pages::changes::show_commit(id.clone(), window, cx))
        .child(div().pt(px(1.)).child(match who.role {
            Some(role) => role_icon(role, 13., t).into_any_element(),
            None => Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted).into_any_element(),
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .when(picked, |this| this.font_weight(FontWeight::MEDIUM))
                        .text_color(t.text)
                        .child(commit.summary.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(who.words()))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(t.text_faint)
                                .child(gitkit::short_age(now.saturating_sub(commit.time)).replace(" h", "h")),
                        )
                        .when_some(task, |this, task| {
                            this.child(
                                div()
                                    .id(("blame-history-task", ix))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .h(px(19.))
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(t.surface_subtle)
                                    .text_size(px(11.))
                                    .text_color(t.text_secondary)
                                    .when_some(session, |this, session| {
                                        this.cursor_pointer().hover(|this| this.bg(t.surface_hover)).on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            crate::pages::agents::open_task(session.clone(), window, cx)
                                        })
                                    })
                                    .child(Icon::new(IconName::Bot).size(px(12.)).text_color(t.text_secondary))
                                    .child(task),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex_none()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_faint)
                .child(commit.short_id().to_owned()),
        )
}

fn note_row(words: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div().p(px(14.)).text_size(px(12.)).text_color(t.text_muted).child(words.into()).into_any_element()
}

/// Whether a file's blame is read: only while something shows it (the
/// column, the note on the current line, or a history over the code, whose
/// rows name you, the agents and the current line's commit).
fn blame_wanted(column: bool, line_note: bool, history: bool) -> bool {
    column || line_note || history
}

/// `text` (with `\n` line breaks) with `ending`'s line breaks.
fn with_line_ending(text: String, ending: super::LineEnding) -> String {
    match ending {
        super::LineEnding::Lf => text,
        super::LineEnding::Crlf => text.replace('\n', "\r\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::blame_wanted;

    #[test]
    fn blame_is_read_only_while_something_shows_it() {
        // Typing, git and agent changes refresh the blame; with Blame on the
        // current line off (the default) and the column hidden that was
        // four git processes per open file each time.
        assert!(!blame_wanted(false, false, false));
        assert!(blame_wanted(true, false, false));
        assert!(blame_wanted(false, true, false));
        assert!(blame_wanted(false, false, true));
    }

    #[test]
    fn unsaved_text_is_blamed_with_the_files_line_endings() {
        assert_eq!(super::with_line_ending("a\nb\n".into(), super::super::LineEnding::Crlf), "a\r\nb\r\n");
        assert_eq!(super::with_line_ending("a\nb\n".into(), super::super::LineEnding::Lf), "a\nb\n");
    }
}
