//! Ctrl+I's change inside the editor ("Ctrl+I: Ask AI's change, to keep or
//! undo", "Ask AI inside the editor"). What AI writes streams into the
//! asked lines in place ("⟳ Writing: …  Stop"; the old lines still to be
//! replaced dim below a cursor line). Done, the change shows as a diff in
//! the code: a bar over it ("✦ skip the refresh while the file is hidden
//! · 2 changes · Opus 5.5  Undo all  Keep all Ctrl Y"), each change's
//! removed lines on red and added lines on green with AI's purple in the
//! gutter, Undo and Keep beside each change, and under it a follow-up field
//! that has AI rewrite just this change. Keeping or undoing one change
//! counts down in the bar ("1 change left · 1 kept  Undo the rest  Keep the
//! rest"); Ctrl Z takes back a line, and the change follows.
//!
//! The change is a region of lines and its base: the lines as they were
//! before AI wrote, with the changes kept since taken in. The region's
//! blocks against the base are the changes (`agent_changes::place`); the
//! region follows edits around and inside it (a tracked line background).

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{
        Enter, Escape, GutterDecoration, GutterDecorationCollection, Input, InputEvent, InputState, LineBackground,
        LineBackgroundCollection, LineGap, OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane, RopeExt as _,
        TextDecoration, TextDecorationCollection,
    },
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    FilePanel,
    agent_changes::{Placed, kept_base, place},
    inline_edit::{SYSTEM, change_prompt, new_lines},
};
use crate::{
    kit::{Btn, Role},
    theme::{Tokens, tokens, with_alpha},
};

/// The bar over the change.
const BAR: f32 = 30.;
/// The follow-up row under it.
const FOLLOW: f32 = 44.;
/// The note under the follow-up field.
const NOTE: f32 = 22.;
/// The cursor line under what is written so far.
const CURSOR_LINE: f32 = 9.;

/// Where the change stands.
enum Phase {
    /// AI is writing: its text so far, the lines of it in the buffer, and
    /// the flag Stop sets.
    Writing { streamed: String, written: usize, stop: Arc<AtomicBool>, _task: Task<()> },
    /// Written: the changes wait for Keep or Undo.
    Ready,
    /// The model failed: why. The lines are as they were.
    Failed(SharedString),
}

/// Ctrl+I's change in the buffer.
pub(crate) struct AiChange {
    /// What was asked last ("skip the refresh while the file is hidden").
    instruction: String,
    /// What was asked first, for a follow-up's context.
    first: String,
    role: &'static str,
    /// The model writing it ("Opus 5.5"), once known.
    model: SharedString,
    /// The region's lines before AI wrote, with kept changes taken in.
    base: Vec<String>,
    /// The region's lines when this round of writing started (what the
    /// written lines replace, and what the dimmed rest shows).
    before: Vec<String>,
    /// Ctrl+I on an empty line: new code, its blank line not a removal.
    insert: bool,
    /// Changes kept so far.
    kept: usize,
    phase: Phase,
    /// The changes, on the region's lines (0 = its first).
    hunks: Vec<Placed>,
    /// The region's lines as last seen, to tell edits apart.
    seen: Vec<String>,
    follow: Entity<InputState>,
    follow_open: bool,
    _follow_events: Subscription,
}

impl AiChange {
    /// "2 changes · Opus 5.5", "1 change left · 1 kept".
    fn header(&self) -> (String, Option<String>) {
        let left = self.hunks.len();
        if self.kept > 0 {
            return (format!("{left} {} left", if left == 1 { "change" } else { "changes" }), Some(format!("{} kept", self.kept)));
        }
        (self.instruction.clone(), None)
    }

    fn meta(&self) -> Option<String> {
        let count = self.hunks.len();
        if self.kept > 0 || count < 2 {
            return None;
        }
        Some(if self.model.is_empty() { format!("{count} changes") } else { format!("{count} changes · {}", self.model) })
    }
}

/// A file pane's Ctrl+I: the open prompt card, the change, and their marks
/// in the editor.
pub(crate) struct AiEdits {
    pub(super) prompt: Option<(Entity<super::inline_edit::InlinePrompt>, Subscription)>,
    change: Option<AiChange>,
    pub(super) backgrounds: LineBackgroundCollection,
    gutter: GutterDecorationCollection,
    pub(super) ruler: OverviewRulerDecorationCollection,
    /// The old lines still to be replaced while AI writes.
    dim: TextDecorationCollection,
    /// The change's lines, tracked through edits (drawn clear).
    region: LineBackgroundCollection,
    /// Lines to change once the agent on them is done (the card's Wait).
    pub(super) waiting: Option<super::inline_edit::Waiting>,
    /// Explain's answer under the code.
    pub(super) explain: Option<super::explain::Explain>,
    /// The next edit, and the note where an agent is working.
    pub(super) typing: super::typing::Typing,
}

impl AiEdits {
    pub fn new(editor: &Entity<gpui_kit::component::input::EditorState>, cx: &mut App) -> Self {
        let typing = super::typing::Typing::new(editor, cx);
        editor.update(cx, |editor, cx| Self {
            prompt: None,
            change: None,
            backgrounds: editor.create_line_backgrounds_collection(Vec::new(), cx),
            gutter: editor.create_gutter_decorations_collection(Vec::new(), cx),
            ruler: editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            dim: editor.create_decorations_collection(Vec::new(), cx),
            region: editor.create_line_backgrounds_collection(Vec::new(), cx),
            waiting: None,
            explain: None,
            typing,
        })
    }

    pub fn has_change(&self) -> bool {
        self.change.is_some()
    }
}

/// The lines of an answer still streaming, as far as they are written: a
/// fence line and the change markers left out, and the line being written
/// only once it can't still turn into one of them.
pub(crate) fn written_lines(streamed: &str) -> Vec<String> {
    let markers = ["```", "<<<CHANGE>>>", "<<<END>>>"];
    let (whole, part) = streamed.rsplit_once('\n').unwrap_or(("", streamed));
    let mut lines: Vec<String> = if streamed.contains('\n') {
        whole.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect()
    } else {
        Vec::new()
    };
    let part = part.strip_suffix('\r').unwrap_or(part);
    let unsure = part.trim().is_empty()
        || markers.iter().any(|marker| marker.starts_with(part.trim_start()) || part.trim_start().starts_with(marker));
    if !unsure {
        lines.push(part.to_owned());
    }
    lines.retain(|line| !line.trim_start().starts_with("```") && !matches!(line.trim(), "<<<CHANGE>>>" | "<<<END>>>"));
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    lines
}

/// The lines written so far in place of `before`'s first ones, the rest of
/// `before` after them.
pub(crate) fn while_writing(written: &[String], before: &[String]) -> Vec<String> {
    let mut lines = written.to_vec();
    lines.extend(before.iter().skip(written.len()).cloned());
    lines
}

/// `lines` as a text the diff reads: one line each, a break after every one.
fn joined(lines: &[String]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// The changes from `base` to `lines`; for new code on an empty line, the
/// blank line it replaced is no removal.
pub(crate) fn hunks(base: &[String], lines: &[String], insert: bool) -> Vec<Placed> {
    let new = joined(lines);
    let mut placed = place(&joined(base), &new, &new);
    if insert {
        for hunk in &mut placed {
            if hunk.removed.iter().all(|line| line.trim().is_empty()) {
                hunk.removed.clear();
            }
        }
        placed.retain(|hunk| !(hunk.removed.is_empty() && hunk.lines.is_empty()));
    }
    placed
}

impl FilePanel {
    /// The change's rows in the buffer, as tracked through edits.
    fn ai_region(&self, cx: &App) -> Option<Range<usize>> {
        let range = self.ai.region.get_ranges(cx).into_iter().next()?;
        let rope = self.editor.read(cx).text();
        let first = rope.offset_to_point(range.start).row;
        let last = rope.offset_to_point(range.end).row;
        Some(first..last + 1)
    }

    /// Track `rows` as the change's lines.
    fn set_ai_region(&mut self, rows: &Range<usize>, cx: &mut Context<Self>) {
        let rope = self.editor.read(cx).text();
        let count = rope.lines_len().max(1);
        let first = rows.start.min(count - 1);
        let last = rows.end.saturating_sub(1).max(first).min(count - 1);
        let range = rope.line_start_offset(first)..rope.line_end_offset(last);
        self.ai.region.set(vec![LineBackground::new(range, gpui_kit::transparent_black())], cx);
    }

    fn rows_text(&self, rows: &Range<usize>, cx: &App) -> Vec<String> {
        let rope = self.editor.read(cx).text();
        let count = rope.lines_len();
        (rows.start..rows.end.min(count))
            .map(|row| rope.slice(rope.line_start_offset(row)..rope.line_end_offset(row)).to_string())
            .collect()
    }

    /// Put `lines` in place of buffer rows `rows` (an empty range inserts
    /// them before that row). The rows they take.
    fn replace_rows(&mut self, rows: Range<usize>, lines: &[String], window: &mut Window, cx: &mut Context<Self>) -> Range<usize> {
        let rope = self.editor.read(cx).text().clone();
        let count = rope.lines_len().max(1);
        let (range, text) = if !rows.is_empty() {
            let last = (rows.end - 1).min(count - 1);
            if !lines.is_empty() {
                (rope.line_start_offset(rows.start.min(count - 1))..rope.line_end_offset(last), lines.join("\n"))
            } else if rows.end < count {
                (rope.line_start_offset(rows.start)..rope.line_start_offset(rows.end), String::new())
            } else if rows.start > 0 {
                (rope.line_end_offset(rows.start - 1)..rope.line_end_offset(last), String::new())
            } else {
                (0..rope.len(), String::new())
            }
        } else if lines.is_empty() {
            return rows;
        } else if rows.start < count {
            let at = rope.line_start_offset(rows.start);
            (at..at, format!("{}\n", lines.join("\n")))
        } else {
            (rope.len()..rope.len(), format!("\n{}", lines.join("\n")))
        };
        // The caret stays where it was (the code doesn't scroll to the end
        // of what AI wrote); inside the rows, it goes to their start.
        let caret = self.editor.read(cx).selected_range();
        let shift = |at: usize| {
            if at <= range.start {
                at
            } else if at >= range.end {
                at + text.len() - range.len()
            } else {
                range.start
            }
        };
        let caret = shift(caret.start)..shift(caret.end);
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(text, window, cx);
            editor.set_selected_range(caret, cx);
        });
        rows.start..rows.start + lines.len()
    }

    /// Have `role`'s model change 0-based `rows` as `instruction` says,
    /// streaming its answer into them (Ctrl+I's Change, Fix with AI).
    pub(super) fn start_ai_change(
        &mut self,
        rows: Range<usize>,
        instruction: String,
        role: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A change still waiting is kept as it is.
        self.end_ai_change(cx);
        let before = self.rows_text(&rows, cx);
        let insert = before.len() == 1 && before[0].trim().is_empty();
        // The frame's form: an example of a follow-up, in quotes.
        let follow = cx.new(|cx| InputState::new(window, cx).placeholder("Follow up: “also add a test for it”"));
        let follow_events = cx.subscribe_in(&follow, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.follow_up(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        self.ai.change = Some(AiChange {
            first: instruction.clone(),
            instruction,
            role,
            model: SharedString::default(),
            base: before.clone(),
            before: before.clone(),
            insert,
            kept: 0,
            phase: Phase::Ready,
            hunks: Vec::new(),
            seen: before,
            follow,
            follow_open: true,
            _follow_events: follow_events,
        });
        self.set_ai_region(&rows, cx);
        // The selection goes (and its toolbar with it): the change shows
        // in its place.
        let at = self.editor.read(cx).text().line_start_offset(rows.start.min(self.editor.read(cx).text().lines_len().saturating_sub(1)));
        self.editor.update(cx, |editor, cx| editor.set_selected_range(at..at, cx));
        self.write_ai_change(window, cx);
    }

    /// Ask the model for the region's new text and stream it in.
    fn write_ai_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let lines = self.rows_text(&rows, cx);
        let text = self.editor.read(cx).text().to_string();
        let place = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let language = crate::panes::language_for(&self.path);
        let Some(change) = self.ai.change.as_mut() else {
            return;
        };
        let instruction = if change.instruction == change.first {
            change.instruction.clone()
        } else {
            format!("{} (the marked lines are your change for: {})", change.instruction, change.first)
        };
        let question = change_prompt(&text, &rows, &instruction, &place, language);
        let role = change.role;
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = smol::channel::unbounded::<(bool, String)>();
        let never_send = crate::ai::never_send(Some(self.deps.project.read(cx).root()), &self.path);
        let work = {
            let stop = stop.clone();
            cx.background_executor().spawn(async move {
                if never_send {
                    anyhow::bail!(crate::ai::NEVER_SENT);
                }
                dove_agents::native::complete_streaming(role, SYSTEM, &question, |event| {
                    let _ = match event {
                        dove_agents::native::Streamed::Model(name) => sender.try_send((true, name.to_owned())),
                        dove_agents::native::Streamed::Text(text) => sender.try_send((false, text.to_owned())),
                    };
                    !stop.load(Ordering::Relaxed)
                })
            })
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok((model, piece)) = receiver.recv().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    if model {
                        if let Some(change) = this.ai.change.as_mut() {
                            change.model = piece.into();
                        }
                        cx.notify();
                    } else {
                        this.streamed(&piece, window, cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            let answer = work.await;
            let _ = this.update_in(cx, |this, window, cx| this.written(answer, window, cx));
        });
        change.before = lines.clone();
        change.seen = lines;
        change.hunks.clear();
        change.phase = Phase::Writing { streamed: String::new(), written: 0, stop, _task: task };
        change.follow_open = false;
        self.show_ai_change(cx);
    }

    /// More of the answer: it goes in place as it comes, the line being
    /// written too.
    fn streamed(&mut self, piece: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let Some(change) = self.ai.change.as_mut() else {
            return;
        };
        let Phase::Writing { streamed, written, .. } = &mut change.phase else {
            return;
        };
        streamed.push_str(piece);
        let lines = written_lines(streamed);
        let content = while_writing(&lines, &change.before);
        if content == change.seen {
            return;
        }
        *written = lines.len();
        change.seen = content.clone();
        let rows = self.replace_rows(rows, &content, window, cx);
        self.set_ai_region(&rows, cx);
        self.show_ai_change(cx);
    }

    /// The answer is in (or failed, or was stopped).
    fn written(&mut self, answer: anyhow::Result<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let Some(change) = self.ai.change.as_mut() else {
            return;
        };
        let Phase::Writing { streamed, stop, .. } = &change.phase else {
            return;
        };
        let stopped = stop.load(Ordering::Relaxed);
        let content = match answer {
            Err(err) => {
                // The lines go back as they were.
                let before = change.before.clone();
                change.phase = Phase::Failed(format!("{err:#}").into());
                change.seen = before.clone();
                let rows = self.replace_rows(rows, &before, window, cx);
                self.set_ai_region(&rows, cx);
                self.show_ai_change(cx);
                return;
            }
            // Stop keeps what was written so far.
            Ok(_) if stopped => while_writing(&written_lines(streamed), &change.before),
            Ok(answer) => {
                let indent: String =
                    change.before.first().map(|line| line.chars().take_while(|c| c.is_whitespace()).collect()).unwrap_or_default();
                let text = if streamed.trim().is_empty() { new_lines(&answer, &indent) } else { new_lines(streamed, &indent) };
                if text.is_empty() && change.insert { Vec::new() } else { text.split('\n').map(str::to_owned).collect() }
            }
        };
        change.phase = Phase::Ready;
        change.seen = content.clone();
        change.follow_open = true;
        let rows = self.replace_rows(rows, &content, window, cx);
        self.set_ai_region(&rows, cx);
        self.refresh_ai_hunks(cx);
        if self.ai.change.as_ref().is_some_and(|change| change.hunks.is_empty()) {
            self.end_ai_change(cx);
            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, "AI left the lines as they were.");
            return;
        }
        // The whole change shows, down to its follow-up row.
        if let Some(change) = &self.ai.change {
            let line_height = f32::from(tokens(cx).editor_line_height);
            let top_removed = change.hunks.iter().filter(|hunk| hunk.lines.start == 0).map(|hunk| hunk.removed.len()).sum::<usize>();
            let removed = change.hunks.iter().map(|hunk| hunk.removed.len()).sum::<usize>() - top_removed;
            let below = (rows.len() + removed) as f32 * line_height + FOLLOW;
            self.reveal(rows.start, BAR + top_removed as f32 * line_height, below, cx);
        }
    }

    /// Scroll down the least that shows `below` px from the top of 0-based
    /// `row` (lines and what is drawn between them), keeping `above` px
    /// over it in view. Nothing when the row isn't on screen.
    pub(super) fn reveal(&mut self, row: usize, above: f32, below: f32, cx: &mut Context<Self>) {
        let by = {
            let editor = self.editor.read(cx);
            if !editor.visible_row_range().is_some_and(|rows| rows.contains(&row)) {
                return;
            }
            let start = editor.text().line_start_offset(row);
            let Some(line) = editor.range_to_bounds(&(start..start)) else {
                return;
            };
            let view = editor.input_bounds();
            let top = f32::from(line.top());
            let overflow = top + below - f32::from(view.bottom());
            let room = top - above - f32::from(view.top());
            overflow.min(room)
        };
        if by <= 0. {
            return;
        }
        self.editor.update(cx, |editor, cx| {
            let offset = editor.scroll_offset();
            editor.set_scroll_offset(point(offset.x, offset.y - px(by)), cx);
        });
    }

    /// Stop: what is written stays, to keep or undo.
    fn stop_ai_change(&mut self, cx: &mut Context<Self>) {
        if let Some(AiChange { phase: Phase::Writing { stop, .. }, .. }) = &self.ai.change {
            stop.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    /// The follow-up field's words: AI rewrites the change with them.
    fn follow_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.ai.change.as_mut() else {
            return;
        };
        let words = change.follow.read(cx).value().trim().to_owned();
        if words.is_empty() || !matches!(change.phase, Phase::Ready) {
            return;
        }
        change.instruction = words;
        change.follow.update(cx, |input, cx| input.set_value("", window, cx));
        self.write_ai_change(window, cx);
    }

    /// The region's changes against its base, again.
    fn refresh_ai_hunks(&mut self, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let lines = self.rows_text(&rows, cx);
        if let Some(change) = self.ai.change.as_mut() {
            change.hunks = hunks(&change.base, &lines, change.insert);
            change.seen = lines;
        }
        self.show_ai_change(cx);
    }

    /// The buffer changed: the change follows. Edited inside while AI
    /// writes, the writing stops; done, the changes are diffed again and a
    /// change with none left (all taken back with Ctrl Z) ends.
    pub(super) fn check_ai_change(&mut self, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let lines = self.rows_text(&rows, cx);
        let Some(change) = self.ai.change.as_ref() else {
            return;
        };
        if lines == change.seen {
            return;
        }
        let (writing, ready) = (matches!(change.phase, Phase::Writing { .. }), matches!(change.phase, Phase::Ready));
        if writing {
            self.stop_ai_change(cx);
        } else if ready {
            self.refresh_ai_hunks(cx);
            if self.ai.change.as_ref().is_some_and(|change| change.hunks.is_empty()) {
                self.end_ai_change(cx);
            }
        }
    }

    /// The change is over: its marks go.
    pub(super) fn end_ai_change(&mut self, cx: &mut Context<Self>) {
        if let Some(AiChange { phase: Phase::Writing { stop, .. }, .. }) = &self.ai.change {
            stop.store(true, Ordering::Relaxed);
        }
        self.ai.change = None;
        self.ai.region.set(Vec::new(), cx);
        self.show_ai_change(cx);
    }

    /// Keep change `ix`: the base takes it in.
    fn keep_ai_hunk(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let lines = self.rows_text(&rows, cx);
        let Some(change) = self.ai.change.as_mut() else {
            return;
        };
        let Some(hunk) = change.hunks.get(ix) else {
            return;
        };
        let Some(base) = kept_base(&joined(&change.base), &joined(&lines), &hunk.part) else {
            return;
        };
        change.base = base.lines().map(str::to_owned).collect();
        change.kept += 1;
        self.refresh_ai_hunks(cx);
        if self.ai.change.as_ref().is_some_and(|change| change.hunks.is_empty()) {
            self.end_ai_change(cx);
        }
    }

    /// Undo change `ix`: its old lines go back.
    fn undo_ai_hunk(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = self.ai_region(cx) else {
            return;
        };
        let Some(hunk) = self.ai.change.as_ref().and_then(|change| change.hunks.get(ix).cloned()) else {
            return;
        };
        let at = rows.start + hunk.lines.start..rows.start + hunk.lines.end;
        self.replace_rows(at, &hunk.removed, window, cx);
        let len = (rows.len() + hunk.removed.len()).saturating_sub(hunk.lines.len());
        if len == 0 {
            self.end_ai_change(cx);
            return;
        }
        self.set_ai_region(&(rows.start..rows.start + len), cx);
        self.refresh_ai_hunks(cx);
        if self.ai.change.as_ref().is_some_and(|change| change.hunks.is_empty()) {
            self.end_ai_change(cx);
        }
    }

    /// Keep all (the rest): the change stays as it is.
    pub(super) fn keep_ai_change(&mut self, cx: &mut Context<Self>) {
        self.end_ai_change(cx);
    }

    /// Undo all (the rest): the base goes back.
    pub(super) fn undo_ai_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(rows), Some(change)) = (self.ai_region(cx), self.ai.change.as_ref()) else {
            return;
        };
        let base =
            if change.insert && change.base.iter().all(|line| line.trim().is_empty()) { vec![String::new()] } else { change.base.clone() };
        self.end_ai_change(cx);
        self.replace_rows(rows, &base, window, cx);
    }

    /// Whether the change covers 0-based `line`, for Ctrl Y.
    pub(super) fn ai_change_at(&self, line: usize, cx: &App) -> bool {
        self.ai.change.as_ref().is_some_and(|change| matches!(change.phase, Phase::Ready))
            && self.ai_region(cx).is_some_and(|rows| rows.contains(&line))
    }

    /// The marks: written and added lines on green with AI's bar, the
    /// scrollbar mark, the old lines still to be replaced dimmed, and the
    /// gaps.
    fn show_ai_change(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        let color = Role::Ai.color(&t);
        let mut backgrounds = Vec::new();
        let mut gutter = Vec::new();
        let mut ruler = Vec::new();
        let mut dim = Vec::new();
        if let (Some(change), Some(rows)) = (self.ai.change.as_ref(), self.ai_region(cx)) {
            let added: Vec<Range<usize>> = match &change.phase {
                Phase::Writing { written, .. } => std::iter::once(0..*written).collect(),
                Phase::Ready => change.hunks.iter().map(|hunk| hunk.lines.clone()).collect(),
                Phase::Failed(_) => Vec::new(),
            };
            for lines in added.into_iter().filter(|lines| !lines.is_empty()) {
                let range = self.rows_range(&(rows.start + lines.start..rows.start + lines.end), cx);
                backgrounds.push(LineBackground::new(range.clone(), with_alpha(t.green, 0x1c)));
                gutter.push(GutterDecoration::new(range).with_color(color));
            }
            if let Phase::Writing { written, .. } = &change.phase
                && rows.start + written < rows.end
            {
                let range = self.rows_range(&(rows.start + written..rows.end), cx);
                dim.push(TextDecoration::new(range, HighlightStyle { color: Some(t.text_faint), ..HighlightStyle::default() }));
            }
            ruler.push(OverviewRulerDecoration::new(self.rows_range(&rows, cx)).with_lane(OverviewRulerLane::Full).with_color(color));
        }
        self.ai.backgrounds.set(backgrounds, cx);
        self.ai.gutter.set(gutter, cx);
        self.ai.ruler.set(ruler, cx);
        self.ai.dim.set(dim, cx);
        self.set_line_gaps(cx);
        cx.notify();
    }

    /// The gaps of the change: its bar over it with the removed lines of a
    /// change at its top, each other change's removed lines, the cursor
    /// line while AI writes, and the follow-up row under it.
    pub(super) fn ai_change_gaps(&self, panel: WeakEntity<FilePanel>, cx: &App) -> Vec<LineGap> {
        let (Some(change), Some(rows)) = (self.ai.change.as_ref(), self.ai_region(cx)) else {
            return Vec::new();
        };
        let line_height = f32::from(tokens(cx).editor_line_height);
        let removed_at = |line: usize| -> Option<(usize, f32)> {
            let ix = change.hunks.iter().position(|hunk| hunk.lines.start == line && !hunk.removed.is_empty())?;
            Some((ix, change.hunks[ix].removed.len() as f32 * line_height))
        };
        let mut gaps = Vec::new();
        // The bar, with the removed lines of a change at the top.
        let top = removed_at(0);
        let height = BAR + top.map_or(0., |(_, height)| height);
        let weak = panel.clone();
        gaps.push(LineGap::new(rows.start, px(height), move |window, cx| render_gap(&weak, Gap::Top(top.map(|(ix, _)| ix)), window, cx)));
        let len = rows.len();
        match &change.phase {
            Phase::Writing { written, .. } => {
                let weak = panel.clone();
                gaps.push(LineGap::new(rows.start + written, px(CURSOR_LINE), move |window, cx| {
                    render_gap(&weak, Gap::Cursor, window, cx)
                }));
            }
            Phase::Ready => {
                for (ix, hunk) in change.hunks.iter().enumerate() {
                    let at = hunk.lines.start;
                    if at == 0 || at >= len || hunk.removed.is_empty() {
                        continue;
                    }
                    let weak = panel.clone();
                    let height = hunk.removed.len() as f32 * line_height;
                    gaps.push(LineGap::new(rows.start + at, px(height), move |window, cx| render_gap(&weak, Gap::Removed(ix), window, cx)));
                }
                // Under the change: the removed lines of a change at its
                // end, then the follow-up row.
                let end = if len > 0 { removed_at(len) } else { None };
                let follow =
                    if change.follow_open { FOLLOW + if change.follow.read(cx).value().trim().is_empty() { 0. } else { NOTE } } else { 0. };
                let height = follow + end.map_or(0., |(_, height)| height);
                if height > 0. {
                    let weak = panel.clone();
                    gaps.push(LineGap::new(rows.end, px(height), move |window, cx| {
                        render_gap(&weak, Gap::Bottom(end.map(|(ix, _)| ix)), window, cx)
                    }));
                }
            }
            Phase::Failed(_) => {}
        }
        gaps
    }

    /// Undo and Keep beside each change whose first line is in the buffer
    /// (a change with removed lines has them on its first removed line).
    pub(super) fn render_ai_chips(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (Some(change), Some(rows)) = (self.ai.change.as_ref(), self.ai_region(cx)) else {
            return Vec::new();
        };
        if !matches!(change.phase, Phase::Ready) || change.hunks.len() < 2 && change.kept == 0 {
            return Vec::new();
        }
        let editor = self.editor.read(cx);
        let visible = editor.visible_row_range();
        let pane = self.bounds.get();
        let weak = cx.weak_entity();
        let t = tokens(cx);
        change
            .hunks
            .iter()
            .enumerate()
            .filter(|(_, hunk)| hunk.removed.is_empty() && !hunk.lines.is_empty())
            .filter_map(|(ix, hunk)| {
                let row = rows.start + hunk.lines.start;
                if !visible.as_ref().is_some_and(|rows| rows.contains(&row)) {
                    return None;
                }
                let start = editor.text().line_start_offset(row);
                let bounds = editor.range_to_bounds(&(start..start))?;
                let top = bounds.top() - pane.top() + (bounds.size.height - px(15.)) / 2.;
                Some(div().absolute().right(px(10.)).top(top).child(chips(ix, weak.clone(), &t)).into_any_element())
            })
            .collect()
    }
}

/// Which gap of the change to draw.
#[derive(Clone, Copy)]
enum Gap {
    /// The bar, and the removed lines of change `ix` at the top.
    Top(Option<usize>),
    /// Change `ix`'s removed lines.
    Removed(usize),
    /// The removed lines of change `ix` at the end, and the follow-up row.
    Bottom(Option<usize>),
    /// The cursor line while AI writes.
    Cursor,
}

fn render_gap(panel: &WeakEntity<FilePanel>, gap: Gap, _: &mut Window, cx: &mut App) -> AnyElement {
    let Some(this) = panel.upgrade() else {
        return div().into_any_element();
    };
    let t = tokens(cx);
    let this = this.read(cx);
    let Some(change) = this.ai.change.as_ref() else {
        return div().into_any_element();
    };
    let removed = |ix: usize| -> Vec<AnyElement> {
        let Some(hunk) = change.hunks.get(ix) else {
            return Vec::new();
        };
        let show_chips = change.hunks.len() > 1 || change.kept > 0;
        hunk.removed
            .iter()
            .enumerate()
            .map(|(row, line)| removed_row(line, (show_chips && row == 0).then(|| chips(ix, panel.clone(), &t)), &t).into_any_element())
            .collect()
    };
    match gap {
        Gap::Top(ix) => v_flex()
            .id("ai-change-top")
            .w_full()
            .block_mouse_except_scroll()
            .child(render_bar(change, panel.clone(), &t))
            .children(ix.map(removed).unwrap_or_default())
            .into_any_element(),
        Gap::Removed(ix) => {
            v_flex().id(("ai-change-removed", ix)).w_full().block_mouse_except_scroll().children(removed(ix)).into_any_element()
        }
        Gap::Bottom(ix) => v_flex()
            .id("ai-change-bottom")
            .w_full()
            .block_mouse_except_scroll()
            .children(ix.map(removed).unwrap_or_default())
            .when(change.follow_open, |this| {
                let typed = !change.follow.read(cx).value().trim().is_empty();
                this.child(render_follow(change, typed, panel.clone(), &t))
            })
            .into_any_element(),
        Gap::Cursor => h_flex()
            .w_full()
            .h(px(CURSOR_LINE))
            .child(
                h_flex()
                    .h_full()
                    .pl(px(57.))
                    .bg(with_alpha(t.purple, 0x0d))
                    .child(div().w(px(220.)).h(px(CURSOR_LINE)).rounded(px(4.5)).bg(t.surface_active)),
            )
            .into_any_element(),
    }
}

/// "✦ skip the refresh … · 2 changes · Opus 5.5  Undo all  Keep all Ctrl Y";
/// "⟳ Writing: …  Stop"; "1 change left · 1 kept  Undo the rest  Keep the
/// rest"; a failure with Try again.
fn render_bar(change: &AiChange, panel: WeakEntity<FilePanel>, t: &Tokens) -> Stateful<Div> {
    let color = Role::Ai.color(t);
    let bar = h_flex()
        .id("ai-change-bar")
        .w_full()
        .h(px(BAR))
        .pl(px(57.))
        .pr(px(10.))
        .gap(px(8.))
        .bg(with_alpha(color, 0x17))
        .border_t_1()
        .border_color(with_alpha(color, 0x4d))
        .font_family(t.ui_font.clone())
        .text_size(px(12.))
        .text_color(t.text);
    let (one, two) = (panel.clone(), panel);
    match &change.phase {
        Phase::Writing { .. } => bar
            .child(crate::kit::spinner(13., color))
            .child(div().flex_shrink(1.).min_w_0().truncate().child(format!("Writing: {}", change.instruction)))
            .child(div().flex_1())
            .child(Btn::new("ai-stop", "Stop").small().icon(IconName::Square).on_click(move |_, _, cx| {
                let _ = one.update(cx, |this, cx| this.stop_ai_change(cx));
            })),
        Phase::Failed(error) => bar
            .child(Icon::new(IconName::CircleAlert).size(px(13.)).text_color(t.red).flex_none())
            .child(div().flex_shrink(1.).min_w_0().truncate().text_color(t.text).child(format!("Couldn't change it: {error}")))
            .child(div().flex_1())
            .child(Btn::new("ai-close", "Close").small().on_click(move |_, _, cx| {
                let _ = one.update(cx, |this, cx| this.end_ai_change(cx));
            }))
            .child(Btn::new("ai-retry", "Try again").small().primary().on_click(move |_, window, cx| {
                let _ = two.update(cx, |this, cx| this.write_ai_change(window, cx));
            })),
        Phase::Ready => {
            let (title, kept) = change.header();
            let several = change.hunks.len() > 1;
            let (undo, keep) = match (change.kept > 0, several) {
                (true, _) => ("Undo the rest", "Keep the rest"),
                (false, true) => ("Undo all", "Keep all"),
                (false, false) => ("Undo", "Keep"),
            };
            bar.child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(color).flex_none())
                .child(div().flex_shrink(1.).min_w_0().truncate().child(title))
                .children(kept.map(|kept| div().flex_none().text_size(px(11.5)).text_color(t.green).child(kept)))
                .children(change.meta().map(|meta| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(meta)))
                .child(div().flex_1())
                .child(Btn::new("ai-undo", undo).small().on_click(move |_, window, cx| {
                    let _ = one.update(cx, |this, cx| this.undo_ai_change(window, cx));
                }))
                .child(
                    Btn::new("ai-keep", keep)
                        .small()
                        .primary()
                        .when(several && change.kept == 0, |btn| btn.kbd(crate::actions::keys_name("ctrl-y")))
                        .on_click(move |_, _, cx| {
                            let _ = two.update(cx, |this, cx| this.keep_ai_change(cx));
                        }),
                )
        }
    }
}

/// The follow-up field, its hint, and the note while a follow-up is typed.
fn render_follow(change: &AiChange, typed: bool, panel: WeakEntity<FilePanel>, t: &Tokens) -> Div {
    let color = Role::Ai.color(t);
    v_flex()
        .w_full()
        .child(
            h_flex()
                .w_full()
                .h(px(FOLLOW))
                .pl(px(57.))
                .pr(px(10.))
                .gap(px(10.))
                .bg(with_alpha(color, 0x0d))
                .border_b_1()
                .border_color(with_alpha(color, 0x4d))
                .font_family(t.ui_font.clone())
                .on_action(move |_: &Escape, window, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        if let Some(change) = this.ai.change.as_mut() {
                            change.follow_open = false;
                        }
                        this.set_line_gaps(cx);
                        this.editor.update(cx, |editor, cx| editor.focus(window, cx));
                        cx.notify();
                    });
                })
                // The field's Enter sends (`PressEnter`); a one-line input
                // passes the key on, and the editor around this row would
                // then break the line at its caret. It stops here.
                .on_action(|_: &Enter, _, _| {})
                .child(
                    h_flex()
                        .w(px(470.))
                        .flex_shrink(1.)
                        .min_w_0()
                        .h(px(30.))
                        .px(px(10.))
                        .gap(px(8.))
                        .rounded(px(7.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(with_alpha(color, if typed { 0xff } else { 0x80 }))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(color).flex_none())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&change.follow).appearance(false).text_size(px(12.5)).px_0().py_0().h(px(16.))),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(t.surface_active)
                                .font_family(t.mono_font.clone())
                                .text_size(px(10.5))
                                .text_color(t.text_muted)
                                .child("Enter"),
                        ),
                )
                .child(div().flex_none().text_size(px(11.5)).text_color(t.text_faint).whitespace_nowrap().child(concat!(
                    "Undo a line with ",
                    crate::actions::secondary_name!(),
                    " Z · Esc closes"
                ))),
        )
        .when(typed, |this| {
            this.child(
                h_flex()
                    .h(px(NOTE))
                    .pt(px(8.))
                    .pl(px(57.))
                    .gap(px(6.))
                    .child(Icon::new(IconName::Lightbulb).size(px(14.)).text_color(t.text_muted))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child("Only this change is rewritten. Changes you already kept stay."),
                    ),
            )
        })
}

/// A removed line in place: red tint, AI's bar in the gutter, the old code
/// in its washed red; Undo and Keep at the right on a change's first line.
fn removed_row(line: &str, chips: Option<Div>, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .h(t.editor_line_height)
        .bg(with_alpha(t.red, 0x1c))
        .child(div().flex_none().w(px(44.)))
        .child(div().flex_none().w(px(3.)).h_full().bg(Role::Ai.color(t)))
        .child(div().flex_none().w(px(10.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .text_color(t.removed_code)
                .child(SharedString::from(line.replace('\t', "    "))),
        )
        .children(chips.map(|chips| chips.flex_none().pr(px(10.))))
}

/// "Undo  Keep" beside change `ix`.
fn chips(ix: usize, panel: WeakEntity<FilePanel>, t: &Tokens) -> Div {
    let chip = |id: &'static str, label: &'static str, keep: bool| {
        div()
            .id((id, ix))
            .flex_none()
            .px(px(7.))
            .py(px(1.))
            .rounded(px(4.))
            .cursor_pointer()
            .bg(if keep { with_alpha(t.purple, 0x38) } else { t.border_subtle })
            .hover(|style| style.opacity(0.85))
            .font_family(t.ui_font.clone())
            .text_size(px(11.))
            .line_height(px(13.))
            .text_color(if keep { t.text } else { t.text_secondary })
            .child(label)
    };
    let (undo, keep) = (panel.clone(), panel);
    h_flex()
        .gap(px(4.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(chip("ai-hunk-undo", "Undo", false).on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = undo.update(cx, |this, cx| this.undo_ai_hunk(ix, window, cx));
        }))
        .child(chip("ai-hunk-keep", "Keep", true).on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = keep.update(cx, |this, cx| this.keep_ai_hunk(ix, cx));
        }))
}

#[cfg(test)]
mod tests {
    use super::{hunks, while_writing, written_lines};
    use std::prelude::rust_2024::test;

    fn lines(text: &str) -> Vec<String> {
        text.split('\n').map(str::to_owned).collect()
    }

    #[test]
    fn lines_go_in_as_they_are_written() {
        assert_eq!(written_lines("    loop {"), ["    loop {"]);
        assert_eq!(written_lines("    loop {\n        edits.settled(debou"), ["    loop {", "        edits.settled(debou"]);
        // A fence, a marker and blank lines before the code never land in
        // the file, not even half written.
        assert_eq!(written_lines("```rust\n\n    a;\n    b"), ["    a;", "    b"]);
        assert_eq!(written_lines("    a;\n``"), ["    a;"]);
        assert_eq!(written_lines("    a;\n<<<E"), ["    a;"]);
        assert_eq!(written_lines("a\r\nb\r\n"), ["a", "b"]);
    }

    #[test]
    fn the_rest_of_the_old_lines_waits_under_what_is_written() {
        let before = lines("old 1\nold 2\nold 3");
        assert_eq!(while_writing(&lines("new 1"), &before), ["new 1", "old 2", "old 3"]);
        // Written past the old lines: only the new ones.
        assert_eq!(while_writing(&lines("n1\nn2\nn3\nn4"), &before), ["n1", "n2", "n3", "n4"]);
    }

    #[test]
    fn each_change_is_a_block_of_the_region() {
        let base = lines("loop {\n    a;\n    refresh();\n}");
        let now = lines("loop {\n    if hidden {\n        continue;\n    }\n    a;\n    refresh().ok();\n}");
        let found = hunks(&base, &now, false);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].lines, 1..4);
        assert!(found[0].removed.is_empty());
        assert_eq!(found[1].lines, 5..6);
        assert_eq!(found[1].removed, ["    refresh();"]);
    }

    #[test]
    fn new_code_on_an_empty_line_removes_nothing() {
        let found = hunks(&lines(""), &lines("#[test]\nfn a() {}"), true);
        assert_eq!(found.len(), 1);
        assert!(found[0].removed.is_empty());
        assert_eq!(found[0].lines, 0..2);
        // The same as a change elsewhere: the blank line shows removed.
        assert_eq!(hunks(&lines(""), &lines("#[test]\nfn a() {}"), false)[0].removed, [""]);
    }
}
