//! An agent's changes inside the editor ("Dove IDE · Code view"): each
//! change nobody kept or undone yet shows where it happened, as a bar over
//! it ("✎ Worker changed 4 lines here · waiting for you  Undo  Keep Ctrl Y"),
//! the lines it removed struck through on red, the lines it added on green
//! with the agent's colour in the gutter, and a mark on the scrollbar.
//!
//! The changes come from the task's one change set (`tasks::change_set`):
//! its old and new texts of this file are diffed into blocks, and each block
//! is placed on the buffer's lines (the buffer can differ from the agent's
//! text by edits not saved yet; a block whose lines were edited is left
//! out). Keep takes the block into the set's old side; Undo writes its old
//! lines back to the file. Both act on the same set the agents panel and the
//! Changes page read, so the others follow.

use std::{collections::HashMap, ops::Range, sync::Arc, time::Duration};

use dove_diff::{Diff, DiffOptions, LineMapping, Picks, RangeMapping, Side};
use gpui_kit::component::input::{
    EditorState, GutterDecoration, GutterDecorationCollection, LineBackground, LineBackgroundCollection, LineGap, OverviewRulerDecoration,
    OverviewRulerDecorationCollection, OverviewRulerLane, RopeExt as _,
};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::FilePanel;
use crate::{
    agents::AgentSession,
    changes::{Act, ChangeSet, ChangeSetEvent, FileId, Part, SideText},
    chrome::hover_card::AgentNote,
    kit::{Btn, Role, role_icon},
    project::NoticeLevel,
    tasks,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// The review bar over a change.
pub(crate) const BAR_HEIGHT: f32 = 26.;

/// Each open file's lines an agent is changing right now (editing them, or
/// at work in the file), and who.
#[derive(Default)]
struct EditingLines(HashMap<std::path::PathBuf, Vec<(Range<usize>, Role)>>);

impl Global for EditingLines {}

/// The agent changing 0-based `row` of `path` right now, if any: no AI
/// suggestion shows there.
pub(crate) fn agent_editing_line(path: &std::path::Path, row: usize, cx: &App) -> Option<Role> {
    agent_editing_lines(path, row, cx).map(|(_, role)| role)
}

/// The lines around 0-based `row` of `path` an agent is changing right
/// now, and the agent.
pub(crate) fn agent_editing_lines(path: &std::path::Path, row: usize, cx: &App) -> Option<(Range<usize>, Role)> {
    let lines = cx.try_global::<EditingLines>()?.0.get(path)?;
    lines.iter().find(|(lines, _)| lines.contains(&row)).cloned()
}

/// Waits this long after a change to the sets or the buffer before placing
/// the changes again.
const SETTLE: Duration = Duration::from_millis(80);

/// One block of an agent's change, placed in the buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    /// The block in the set's texts: removed lines of the old text, added
    /// lines of the new one.
    pub part: Part,
    /// The added lines in the buffer (0-based). For a pure deletion it is
    /// empty and starts at the line that follows the removed ones.
    pub lines: Range<usize>,
    /// The removed lines' text.
    pub removed: Vec<String>,
}

impl Placed {
    /// Whether buffer line `line` (0-based) is one of its added lines, or
    /// the line its removed lines were above.
    pub fn covers(&self, line: usize) -> bool {
        self.lines.contains(&line) || (self.lines.is_empty() && self.lines.start == line)
    }
}

/// The block a caret on buffer line `line` (0-based) is in, if any: Ctrl Y
/// keeps that block, and anywhere else falls through to the editor's Redo.
pub(crate) fn change_at<'a>(blocks: impl IntoIterator<Item = &'a Placed>, line: usize) -> Option<usize> {
    blocks.into_iter().position(|block| block.covers(line))
}

/// The blocks of the change from `old` to `new`, on `buffer`'s lines.
/// A block whose added lines are no longer in the buffer as the agent left
/// them is left out.
pub(crate) fn place(old: &str, new: &str, buffer: &str) -> Vec<Placed> {
    let diff = Diff::new(old, new, &DiffOptions::default());
    let old_lines: Vec<&str> = old.lines().collect();
    // Where the agent's lines are in the buffer, when the buffer differs.
    let edited = (new != buffer).then(|| Diff::new(new, buffer, &DiffOptions::default()));
    let buffer_lines = buffer.lines().count();
    diff.blocks()
        .iter()
        .filter_map(|block| {
            let lines = match &edited {
                None => block.new.clone(),
                Some(map) if block.new.is_empty() => {
                    let at = block.new.start;
                    if at >= map.lines(Side::Old).len() {
                        buffer_lines..buffer_lines
                    } else {
                        match map.map_line(Side::Old, at) {
                            LineMapping::Kept(line) => line..line,
                            LineMapping::Changed { .. } => return None,
                        }
                    }
                }
                Some(map) => match map.map_range(Side::Old, block.new.clone()) {
                    RangeMapping::Kept(lines) => lines,
                    RangeMapping::Changed { .. } => return None,
                },
            };
            let removed = old_lines.get(block.old.clone()).unwrap_or_default().iter().map(|line| line.to_string()).collect();
            Some(Placed { part: Part { old: block.old.clone(), new: block.new.clone() }, lines, removed })
        })
        .collect()
}

/// `old` with the block `part` of the change to `new` taken in: the old
/// side once that block is kept. `None` when no block is `part`.
pub(crate) fn kept_base(old: &str, new: &str, part: &Part) -> Option<String> {
    let diff = Diff::new(old, new, &DiffOptions::default());
    let ix = diff.blocks().iter().position(|block| block.old == part.old && block.new == part.new)?;
    Some(diff.compose(old, new, &Picks::none().block(ix, Side::New)))
}

/// One change of an agent, placed in this file.
#[derive(Clone)]
pub(crate) struct AgentHunk {
    pub set: Entity<ChangeSet>,
    pub session: Entity<AgentSession>,
    pub file: FileId,
    pub revision: u64,
    pub agent: Arc<str>,
    pub role: Role,
    /// The agent is editing the file right now.
    pub editing: bool,
    pub placed: Placed,
}

impl AgentHunk {
    /// "4 lines": the larger side of the change.
    pub fn changed_lines(&self) -> usize {
        self.placed.removed.len().max(self.placed.lines.len()).max(1)
    }

    /// "Worker changed 4 lines here".
    pub fn title(&self) -> String {
        match self.changed_lines() {
            1 => format!("{} changed 1 line here", self.role.label()),
            lines => format!("{} changed {lines} lines here", self.role.label()),
        }
    }

    /// What the change waits on.
    pub fn status(&self) -> &'static str {
        if self.editing { "still editing" } else { "waiting for you" }
    }

    /// When its task last did something: "4 min ago", "now".
    pub fn ago(&self, cx: &App) -> String {
        let age = tasks::age(self.session.read(cx).last_activity().elapsed(), false);
        if age == "now" { age.to_string() } else { format!("{age} ago").replace("m ago", " min ago") }
    }
}

/// A file's texts in one change set, read for placing.
struct Source {
    set: Entity<ChangeSet>,
    session: Entity<AgentSession>,
    file: FileId,
    revision: u64,
    agents: Vec<(Arc<str>, Role)>,
    editing: Option<Arc<str>>,
    old: Arc<str>,
    new: Arc<str>,
}

/// The agents' changes of one file pane: placing them, drawing them in the
/// editor and acting on them.
pub(crate) struct AgentChanges {
    hunks: Vec<AgentHunk>,
    gutter: GutterDecorationCollection,
    backgrounds: LineBackgroundCollection,
    ruler: OverviewRulerDecorationCollection,
    /// The sets this file is in, watched for their changes.
    watched: HashMap<EntityId, Subscription>,
    placing: Task<()>,
    _store: Subscription,
}

impl AgentChanges {
    pub fn new(editor: &Entity<EditorState>, cx: &mut Context<FilePanel>) -> Self {
        let (gutter, backgrounds, ruler) = editor.update(cx, |editor, cx| {
            (
                editor.create_gutter_decorations_collection(Vec::new(), cx),
                editor.create_line_backgrounds_collection(Vec::new(), cx),
                editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            )
        });
        let store = crate::agents::AgentStore::global(cx);
        let store = cx.observe(&store, |this, _, cx| {
            if !this.is_dormant() {
                this.agent_changes.schedule(cx);
            }
        });
        Self { hunks: Vec::new(), gutter, backgrounds, ruler, watched: HashMap::new(), placing: Task::ready(()), _store: store }
    }

    pub fn hunks(&self) -> &[AgentHunk] {
        &self.hunks
    }

    /// The change at buffer line `line` (0-based), if any.
    pub fn at_line(&self, line: usize) -> Option<usize> {
        change_at(self.hunks.iter().map(|hunk| &hunk.placed), line)
    }

    /// Whether buffer line `line` shows an agent's change: the git marks
    /// stay off it.
    pub fn covers(&self, line: usize) -> bool {
        self.at_line(line).is_some()
    }

    /// Place the changes again after a short wait.
    pub fn schedule(&mut self, cx: &mut Context<FilePanel>) {
        self.placing = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |this, cx| this.refresh_agent_changes(cx));
        });
    }
}

impl FilePanel {
    /// Read which tasks changed this file, their texts, and place their
    /// changes on the buffer.
    pub(super) fn refresh_agent_changes(&mut self, cx: &mut Context<Self>) {
        if self.load_error.is_some() {
            return;
        }
        let path = self.path.clone();
        let found = tasks::agents_in_file(&path, cx);
        let mut sources: Vec<Source> = Vec::new();
        let mut waiting: Vec<Task<()>> = Vec::new();
        for agent in found {
            if sources.iter().any(|source| source.session == agent.session) {
                if let Some(source) = sources.iter_mut().find(|source| source.session == agent.session) {
                    source.agents.push((agent.agent.clone(), agent.role));
                }
                continue;
            }
            let set = tasks::change_set(&agent.session, cx);
            let set_id = set.entity_id();
            if let std::collections::hash_map::Entry::Vacant(entry) = self.agent_changes.watched.entry(set_id) {
                let subscription = cx.subscribe(&set, |this, _, event: &ChangeSetEvent, cx| {
                    if !matches!(event, ChangeSetEvent::Described) {
                        this.agent_changes.schedule(cx);
                    }
                });
                entry.insert(subscription);
            }
            let Some(file) = set.read(cx).files().iter().find(|file| file.new_path.as_deref() == Some(path.as_path())).cloned() else {
                continue;
            };
            let texts = set.read(cx).texts(file.id).cloned();
            let Some(texts) = texts else {
                // Read them, then place again.
                let read = set.update(cx, |set, cx| set.load_texts(file.id, cx));
                waiting.push(cx.background_executor().spawn(async move {
                    let _ = read.await;
                }));
                continue;
            };
            let (SideText::Text(old), SideText::Text(new)) = (texts.old, texts.new) else {
                continue;
            };
            sources.push(Source {
                set,
                session: agent.session.clone(),
                file: file.id,
                revision: file.revision,
                agents: vec![(agent.agent.clone(), agent.role)],
                editing: file.editing.clone(),
                old,
                new,
            });
        }
        if !waiting.is_empty() {
            self.agent_changes.placing = cx.spawn(async move |this, cx| {
                for read in waiting {
                    read.await;
                }
                let _ = this.update(cx, |this, cx| this.agent_changes.schedule(cx));
            });
        }
        // Avoid allocating 2x full-file String + Arc<str> on the UI thread when
        // no agent has pending edits for this file (or while viewing a huge file).
        if sources.is_empty() {
            if !self.agent_changes.hunks.is_empty() {
                self.set_agent_hunks(Vec::new(), cx);
            }
            return;
        }
        let buffer: Arc<str> = self.editor.read(cx).text().to_string().into();
        let inputs: Vec<(Arc<str>, Arc<str>)> = sources.iter().map(|source| (source.old.clone(), source.new.clone())).collect();
        let placing =
            cx.background_executor().spawn(async move { inputs.iter().map(|(old, new)| place(old, new, &buffer)).collect::<Vec<_>>() });
        let previous = std::mem::replace(&mut self.agent_changes.placing, Task::ready(()));
        self.agent_changes.placing = cx.spawn(async move |this, cx| {
            previous.await;
            let placed = placing.await;
            let _ = this.update(cx, |this, cx| {
                let mut hunks = Vec::new();
                for (source, blocks) in sources.into_iter().zip(placed) {
                    // Which agent made a block, when several changed the
                    // file: the one editing it now, else the last to join.
                    let (agent, role) = source
                        .editing
                        .as_ref()
                        .and_then(|editing| source.agents.iter().find(|(name, _)| name == editing))
                        .or(source.agents.last())
                        .cloned()
                        .unwrap_or_else(|| ("".into(), Role::Worker));
                    for placed in blocks {
                        hunks.push(AgentHunk {
                            set: source.set.clone(),
                            session: source.session.clone(),
                            file: source.file,
                            revision: source.revision,
                            editing: source.editing.as_ref() == Some(&agent),
                            agent: agent.clone(),
                            role,
                            placed,
                        });
                    }
                }
                hunks.sort_by_key(|hunk| hunk.placed.lines.start);
                this.set_agent_hunks(hunks, cx);
            });
        });
    }

    /// Show `hunks`: their bars and removed lines in gaps, their added
    /// lines' fills, gutter bars and scrollbar marks.
    fn set_agent_hunks(&mut self, hunks: Vec<AgentHunk>, cx: &mut Context<Self>) {
        self.agent_changes.hunks = hunks;
        self.sync_editing_lines(cx);
        let t = tokens(cx);
        let rope = self.editor.read(cx).text().clone();
        let total = rope.len();
        let line_count = rope.lines_len().max(1);
        let range_of = |lines: &Range<usize>| {
            let first = lines.start.min(line_count - 1);
            let last = lines.end.saturating_sub(1).max(lines.start).min(line_count - 1);
            let start = rope.line_start_offset(first);
            let end = rope.line_end_offset(last).max((start + 1).min(total));
            start..end
        };
        let mut gutter = Vec::new();
        let mut backgrounds = Vec::new();
        let mut ruler = Vec::new();
        for hunk in &self.agent_changes.hunks {
            // Gutter bars and ruler marks are solid: the vivid hue in both themes.
            let color = crate::theme::derive_vivid(hunk.role.color(&t));
            if !hunk.placed.lines.is_empty() {
                let range = range_of(&hunk.placed.lines);
                gutter.push(GutterDecoration::new(range.clone()).with_color(color));
                backgrounds.push(LineBackground::new(range.clone(), with_alpha(t.green, 0x14)));
                ruler.push(OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Full).with_color(color));
            } else {
                let at = rope.line_start_offset(hunk.placed.lines.start.min(line_count - 1));
                ruler.push(OverviewRulerDecoration::new(at..at).with_lane(OverviewRulerLane::Full).with_color(color));
            }
        }
        self.agent_changes.gutter.set(gutter, cx);
        self.agent_changes.backgrounds.set(backgrounds, cx);
        self.agent_changes.ruler.set(ruler, cx);
        // The note under lines an agent is changing follows them.
        self.sync_typing(cx);
        self.set_line_gaps(cx);
        // The git marks step aside for the agents' bars.
        let git = std::mem::take(&mut self.hunks);
        self.set_hunks(git, self.tracked, cx);
        cx.notify();
    }

    /// Lines an agent is changing right now: no AI suggestion there, and
    /// the note under them says so. Its edits finish at once, so the agent
    /// still at work in the file counts as changing its blocks; that can
    /// start or end without the blocks changing, so the file pane checks
    /// again as it draws. Whether the lines changed.
    pub(super) fn sync_editing_lines(&mut self, cx: &mut Context<Self>) -> bool {
        let at_work = self.agent_at_work_name(cx);
        self.sync_editing_lines_with(at_work.as_ref(), cx)
    }

    /// Same as [`Self::sync_editing_lines`], reusing an already-computed
    /// active agent name so `FilePanel::render` does not scan sessions twice.
    pub(super) fn sync_editing_lines_with(&mut self, at_work: Option<&Arc<str>>, cx: &mut Context<Self>) -> bool {
        let editing: Vec<(Range<usize>, Role)> = self
            .agent_changes
            .hunks
            .iter()
            .filter(|hunk| hunk.editing || at_work == Some(&hunk.agent))
            .map(|hunk| (hunk.placed.lines.start..hunk.placed.lines.end.max(hunk.placed.lines.start + 1), hunk.role))
            .collect();
        let editing_lines = &mut cx.default_global::<EditingLines>().0;
        if editing_lines.get(&self.path).map_or(editing.is_empty(), |now| *now == editing) {
            return false;
        }
        if editing.is_empty() {
            editing_lines.remove(&self.path);
        } else {
            editing_lines.insert(self.path.clone(), editing);
        }
        true
    }

    /// The editor's gaps: each agent change's bar and removed lines, and
    /// the open peek window.
    pub(super) fn set_line_gaps(&mut self, cx: &mut Context<Self>) {
        let line_height = f32::from(tokens(cx).editor_line_height);
        let weak = cx.weak_entity();
        let keep_kbd = if self.agent_changes.hunks.is_empty() {
            SharedString::default()
        } else {
            crate::palette::keys_in(&crate::actions::KeepChanges, &[crate::actions::FILE_CONTEXT, "Input"], cx).unwrap_or_default()
        };
        let mut gaps: Vec<LineGap> = self
            .agent_changes
            .hunks
            .iter()
            .enumerate()
            .map(|(ix, hunk)| {
                let height = BAR_HEIGHT + inline_removed_rows(hunk.placed.removed.len()) as f32 * line_height;
                let weak = weak.clone();
                let keep_kbd = keep_kbd.clone();
                LineGap::new(hunk.placed.lines.start, px(height), move |_, cx| {
                    match weak.upgrade().and_then(|this| this.read(cx).agent_changes.hunks.get(ix).cloned()) {
                        Some(hunk) => render_hunk(ix, &hunk, keep_kbd.clone(), weak.clone(), cx),
                        None => div().into_any_element(),
                    }
                })
            })
            .collect();
        // The debugger's panic card, under the line that panicked.
        gaps.extend(self.debug.gaps());
        // Explain's answer under its lines; Ctrl+I's change; the next
        // edit's jump and the note where an agent is working.
        gaps.extend(self.explain_gap(weak.clone()));
        gaps.extend(self.typing_gaps(weak.clone()));
        gaps.extend(self.ai_change_gaps(weak, cx));
        // The file's lines while comparing with a change on disk.
        gaps.extend(self.disk_gaps(cx));
        // Inline git hunk preview (`dove::PreviewHunk`).
        gaps.extend(self.hunk_preview_gaps(cx.weak_entity(), cx));
        self.editor.update(cx, |editor, cx| editor.set_line_gaps(gaps, cx));
    }

    /// Keep change `ix`: the set takes it into its old side, nothing is
    /// written.
    pub(super) fn keep_agent_hunk(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.agent_changes.hunks.get(ix).cloned() else {
            return;
        };
        let texts = hunk.set.read(cx).texts(hunk.file).cloned();
        let Some((SideText::Text(old), SideText::Text(new))) = texts.map(|texts| (texts.old, texts.new)) else {
            return;
        };
        let Some(base) = kept_base(&old, &new, &hunk.placed.part) else {
            return;
        };
        let kept = hunk.set.update(cx, |set, cx| set.keep_text(hunk.file, hunk.revision, base, cx));
        if kept.is_err() {
            notify(window, cx, NoticeLevel::Info, "That change moved on. Look at it again and repeat.");
        }
    }

    /// Undo change `ix`: its old lines go back into the file on disk and,
    /// when the buffer holds unsaved edits, into the buffer too.
    pub(super) fn undo_agent_hunk(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.agent_changes.hunks.get(ix).cloned() else {
            return;
        };
        let undo = hunk.set.update(cx, |set, cx| set.act_on_part(hunk.file, hunk.revision, Act::Undo, hunk.placed.part.clone(), cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = undo.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Err(err) => notify(window, cx, NoticeLevel::Error, err),
                Ok(()) if this.dirty => this.put_lines_back(&hunk.placed.lines, &hunk.placed.removed, window, cx),
                Ok(()) => this.reload(window, cx),
            });
        })
        .detach();
    }

    /// Keep or undo every change of `agent` in every file of its task.
    pub(super) fn settle_agent(&mut self, ix: usize, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.agent_changes.hunks.get(ix).cloned() else {
            return;
        };
        let files: Vec<FileId> =
            hunk.set.read(cx).files().iter().filter(|file| file.agents.contains(&hunk.agent)).map(|file| file.id).collect();
        for file in files {
            let set = hunk.set.clone();
            let task = if keep {
                set.update(cx, |set, cx| set.keep(Some(file), cx))
            } else {
                let plan = set.read(cx).plan_undo(Some(file), cx);
                cx.spawn(async move |_, cx| {
                    let plan = plan.await?;
                    set.update(cx, |set, cx| set.undo(Some(file), plan, cx)).await
                })
            };
            cx.spawn_in(window, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |this, window, cx| match result {
                    Err(err) => notify(window, cx, NoticeLevel::Error, err),
                    Ok(()) if !keep && !this.dirty => this.reload(window, cx),
                    Ok(()) => {}
                });
            })
            .detach();
        }
    }

    /// The files `ix`'s agent changed in its task, for "Keep all of
    /// Worker's changes  3 files".
    pub(super) fn agent_file_count(&self, ix: usize, cx: &App) -> usize {
        self.agent_changes
            .hunks
            .get(ix)
            .map_or(0, |hunk| hunk.set.read(cx).files().iter().filter(|file| file.agents.contains(&hunk.agent)).count())
    }

    /// The agent's change on 0-based `line` as the hover card names it:
    /// who, when, and what the agent is doing now.
    pub(super) fn agent_note(&self, line: usize, cx: &App) -> Option<AgentNote> {
        let hunk = &self.agent_changes.hunks[self.agent_changes.at_line(line)?];
        let activity = tasks::summarize(&hunk.session, cx)
            .agents
            .into_iter()
            .find(|agent| agent.name == hunk.agent && agent.working)
            .map(|agent| agent.activity);
        Some(AgentNote { role: hunk.role, agent: hunk.agent.to_string().into(), ago: hunk.ago(cx), activity })
    }

    /// Put `removed` back in place of buffer lines `added` (0-based).
    pub(super) fn put_lines_back(&mut self, added: &Range<usize>, removed: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let rope = self.editor.read(cx).text().clone();
        let lines = rope.lines_len();
        let start = rope.line_start_offset(added.start.min(lines));
        let end = if added.end >= lines { rope.len() } else { rope.line_start_offset(added.end) };
        let open_end = rope.len() > 0 && rope.chunks().last().is_none_or(|chunk| !chunk.ends_with('\n'));
        let text = lines_back(removed, open_end && added.end >= lines, open_end && added.start >= lines);
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(start..end, cx);
            editor.replace(text, window, cx);
        });
        self.on_edit(cx);
    }
}

/// Maximum removed lines rendered inline inside a single editor `LineGap`.
/// Larger deletions (e.g. -2003 lines in a TSV) show a summary tail row instead
/// of building thousands of DOM nodes on every frame.
const MAX_INLINE_REMOVED: usize = 40;

/// Maximum bytes of one removed line rendered inline before truncating.
const MAX_INLINE_REMOVED_BYTES: usize = 1024;

/// Number of visual rows occupied by `removed` inside an inline `LineGap`.
fn inline_removed_rows(removed_count: usize) -> usize {
    if removed_count <= MAX_INLINE_REMOVED { removed_count } else { MAX_INLINE_REMOVED + 1 }
}

/// The bar over change `ix` and its removed lines, the gap's element.
fn render_hunk(ix: usize, hunk: &AgentHunk, keep_kbd: SharedString, panel: WeakEntity<FilePanel>, cx: &mut App) -> AnyElement {
    render_hunk_gap(ix, hunk.role, hunk.title(), hunk.status(), &hunk.placed.removed, keep_kbd, panel, cx)
}

#[allow(clippy::too_many_arguments)] // Renders a standalone inline hunk gap directly in production and visual tests.
fn render_hunk_gap(
    ix: usize,
    role: Role,
    title: String,
    status: &'static str,
    removed: &[String],
    keep_kbd: SharedString,
    panel: WeakEntity<FilePanel>,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let role_color = role.color(&t);
    let undo = panel.clone();
    let keep = panel.clone();
    let line_height = t.editor_line_height;
    let total_removed = removed.len();
    let shown_removed = total_removed.min(MAX_INLINE_REMOVED);
    let omitted = total_removed.saturating_sub(shown_removed);
    v_flex_full()
        .id(("agent-hunk", ix))
        .block_mouse_except_scroll()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(px(BAR_HEIGHT))
                .pl(px(57.))
                .pr(px(12.))
                .gap(px(8.))
                .bg(with_alpha(role_color, 0x1a))
                .font_family(t.ui_font.clone())
                .text_size(px(12.))
                .child(role_icon(role, 13., &t).flex_none())
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .child(div().flex_none().text_color(t.text_muted).child(status))
                .child(div().flex_1())
                .child(Btn::new(("hunk-undo", ix), "Undo").small().on_click(move |_, window, cx| {
                    let _ = undo.update(cx, |this, cx| this.undo_agent_hunk(ix, window, cx));
                }))
                .child(Btn::new(("hunk-keep", ix), "Keep").small().primary().kbd(keep_kbd).on_click(move |_, window, cx| {
                    let _ = keep.update(cx, |this, cx| this.keep_agent_hunk(ix, window, cx));
                })),
        )
        .children(removed.iter().take(shown_removed).map(|line| removed_line(line, line_height, &t)))
        .when(omitted > 0, |this| {
            this.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .h(line_height)
                    .bg(with_alpha(t.red, 0x12))
                    .child(div().flex_none().w(px(44.)))
                    .child(div().flex_none().w(px(3.)).h_full().bg(crate::theme::derive_vivid(t.red)))
                    .child(div().flex_none().w(px(10.)))
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.ui_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("… {omitted} more removed lines")),
                    ),
            )
        })
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            let position = event.position;
            let _ = panel.update(cx, |this, cx| this.open_hunk_menu(ix, position, window, cx));
        })
        .into_any_element()
}

/// A full-width column.
fn v_flex_full() -> Div {
    div().flex().flex_col().w_full()
}

/// One removed line: red tint, a red gutter bar where the agent's colour
/// would be, the code struck through.
pub(super) fn removed_line(line: &str, line_height: Pixels, t: &Tokens) -> Div {
    let preview = if line.len() > MAX_INLINE_REMOVED_BYTES {
        let end = line.floor_char_boundary(MAX_INLINE_REMOVED_BYTES);
        format!("{}…", line[..end].replace('\t', "    "))
    } else {
        line.replace('\t', "    ")
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(line_height)
        .bg(with_alpha(t.red, 0x12))
        .child(div().flex_none().w(px(44.)))
        .child(div().flex_none().w(px(3.)).h_full().bg(crate::theme::derive_vivid(t.red)))
        .child(div().flex_none().w(px(10.)))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .text_color(t.struck_text)
                .line_through()
                .child(SharedString::from(preview)),
        )
}

/// The text that puts `removed` back: a line break after each, but
/// none after the last when `to_open_end` (they end a buffer with no final
/// line break), and one before them when `after_last_line` (they go after
/// that buffer's last line).
fn lines_back(removed: &[String], to_open_end: bool, after_last_line: bool) -> String {
    let mut text: String = removed.iter().map(|line| format!("{line}\n")).collect();
    if to_open_end {
        text.pop();
    }
    if after_last_line && !removed.is_empty() {
        text.insert(0, '\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{change_at, kept_base, place};
    use crate::changes::Part;

    const OLD: &str = "a\nlet debounce = 150;\nb\nc\n";
    const NEW: &str = "a\nlet debounce = cfg();\nif x {\n}\nb\nc\n";

    #[test]
    fn a_change_sits_on_the_lines_the_agent_wrote() {
        let placed = place(OLD, NEW, NEW);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].lines, 1..4);
        assert_eq!(placed[0].removed, ["let debounce = 150;"]);
        assert_eq!(placed[0].part, Part { old: 1..2, new: 1..4 });
    }

    #[test]
    fn unsaved_edits_above_move_the_change_and_edits_inside_hide_it() {
        let above = format!("added by you\n{NEW}");
        assert_eq!(place(OLD, NEW, &above)[0].lines, 2..5);
        let inside = NEW.replace("if x {", "if y {");
        assert!(place(OLD, NEW, &inside).is_empty());
    }

    #[test]
    fn a_deletion_sits_above_the_line_after_it() {
        let placed = place("a\nb\nc\n", "a\nc\n", "a\nc\n");
        assert_eq!(placed[0].lines, 1..1);
        assert_eq!(placed[0].removed, ["b"]);
        let shifted = place("a\nb\nc\n", "a\nc\n", "z\na\nc\n");
        assert_eq!(shifted[0].lines, 2..2);
    }

    #[test]
    fn keeping_one_change_takes_only_it_into_the_old_side() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let new = "1\nTWO\n3\n4\n5\n6\nSEVEN\n8\n";
        let first = &place(old, new, new)[0].part;
        assert_eq!(kept_base(old, new, first).as_deref(), Some("1\nTWO\n3\n4\n5\n6\n7\n8\n"));
        assert_eq!(kept_base(old, new, &Part { old: 0..1, new: 0..1 }), None);
    }

    #[test]
    fn ctrl_y_keeps_only_the_block_the_caret_is_in() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let new = "1\nTWO\nTWO.5\n3\n4\n5\n7\n8\n";
        let blocks = place(old, new, new);
        assert_eq!(blocks.len(), 2);
        // Both added lines of the first block keep it; the lines around it
        // redo instead.
        assert_eq!(change_at(&blocks, 1), Some(0));
        assert_eq!(change_at(&blocks, 2), Some(0));
        assert_eq!(change_at(&blocks, 0), None);
        assert_eq!(change_at(&blocks, 3), None);
        // "6" was deleted: the caret on the line under its bar keeps it, the
        // line above does not.
        assert_eq!(change_at(&blocks, 6), Some(1));
        assert_eq!(change_at(&blocks, 5), None);
        assert_eq!(change_at(&blocks, 7), None);
    }

    #[test]
    fn lines_put_back_after_an_open_last_line_start_on_their_own() {
        let removed = ["c".to_owned()];
        assert_eq!(super::lines_back(&removed, true, true), "\nc");
        assert_eq!(super::lines_back(&removed, true, false), "c");
        assert_eq!(super::lines_back(&removed, false, false), "c\n");
    }

    #[gpui_kit::test]
    fn scrolling_over_an_inline_agent_diff_hunk_scrolls_the_editor(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{
            AppContext as _, Context, Entity, IntoElement, MouseButton, ParentElement as _, Render, ScrollDelta, ScrollEvent, Styled as _,
            VisualTestContext, WeakEntity, Window,
            component::input::{Editor, EditorState, LineGap},
            div, point, px, size,
        };

        struct Host(Entity<EditorState>);

        impl Render for Host {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let lh = crate::theme::tokens(cx).editor_line_height;
                div().size_full().child(Editor::new(&self.0).bordered(false).line_height(lh).h_full())
            }
        }

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init_for_test(cx);
        });

        let text: String = (0..60).map(|i| format!("let line_{i} = {i};\n")).collect();
        let removed: Vec<String> = (0..4).map(|i| format!("let old_line_{i} = {i};")).collect();
        let (window, editor) = {
            let mut created = None;
            let window = cx.open_window(size(px(480.), px(260.)), |window, cx| {
                let lh = f32::from(crate::theme::tokens(cx).editor_line_height);
                let gap_height = super::BAR_HEIGHT + removed.len() as f32 * lh;
                let editor = cx.new(|cx| {
                    let mut state = EditorState::new(window, cx).default_value(text.clone());
                    state.set_scroll_bounce(false, cx);
                    let removed = removed.clone();
                    state.set_line_gaps(
                        vec![LineGap::new(2, px(gap_height), move |_, cx| {
                            super::render_hunk_gap(
                                0,
                                crate::kit::Role::Worker,
                                "Worker changed 4 lines here".into(),
                                "waiting for you",
                                &removed,
                                "Ctrl Y".into(),
                                WeakEntity::new_invalid(),
                                cx,
                            )
                        })],
                        cx,
                    );
                    state
                });
                created = Some(editor.clone());
                Host(editor)
            });
            (window, created.expect("editor created"))
        };

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        for _ in 0..2 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }

        let lh = cx.read(|cx| f32::from(crate::theme::tokens(cx).editor_line_height));
        let bar_pos = point(px(140.), px(2. * lh + super::BAR_HEIGHT * 0.5));
        let removed_pos = point(px(140.), px(2. * lh + super::BAR_HEIGHT + lh));

        // Clicking on the inline hunk bar must not move the editor caret behind it.
        let cursor_before = cx.read(|cx| editor.read(cx).cursor());
        cx.simulate_mouse_down(bar_pos, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(bar_pos, MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| editor.read(cx).cursor()), cursor_before, "clicks on the hunk bar must stay off the editor");

        // Scrolling over the hunk review bar must scroll the editor smoothly.
        let scroll_before = cx.read(|cx| editor.read(cx).scroll_offset().y);
        cx.simulate_event(ScrollEvent { position: bar_pos, delta: ScrollDelta::Pixels(point(px(0.), px(-40.))), ..Default::default() });
        cx.run_until_parked();
        let after_bar = cx.read(|cx| editor.read(cx).scroll_offset().y);
        assert!(after_bar < scroll_before, "wheel over hunk bar should scroll editor: before={scroll_before:?}, after={after_bar:?}");

        // Scrolling over the red removed lines must also scroll the editor.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.simulate_event(ScrollEvent { position: removed_pos, delta: ScrollDelta::Pixels(point(px(0.), px(-40.))), ..Default::default() });
        cx.run_until_parked();
        let after_removed = cx.read(|cx| editor.read(cx).scroll_offset().y);
        assert!(after_removed < after_bar, "wheel over removed lines should scroll editor: before={after_bar:?}, after={after_removed:?}");
    }
}
