//! Acting on part of a file: one change, or some of its lines.
//!
//! A view names the lines by their place in the two texts it shows
//! ([`Part`]); what is done to them depends on where the change came from.
//! Git's changes become a patch of exactly those lines, in the shape
//! `dove-git` stages, unstages and discards ([`part_patch`]); an agent's
//! change is undone by writing the new text again with those lines as they
//! were ([`undo_part`]).
//!
//! Whatever a Discard or an Undo throws away is kept ([`Snapshot`]) so it
//! can be put back: outright while the file is as the action left it, and
//! otherwise line by line where the lines around are still the same
//! ([`reapply`]).

use std::{
    collections::HashSet,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

use dove_diff::{Diff, DiffOptions, LineEnding, Picks, RangeMapping, RowKind, Side};
use dove_git::patch::{self, DiffHunk, DiffLine, FileChange, FileDiff, LineKind};
use gpui_kit::{Context, SharedString, Task};

use super::{Actions, ChangeFile, ChangeSet, FileId, FileKind, FileStatus, FileTexts, GONE, Origin, SideText, WriteError, agent::Settled};

/// Lines of unchanged text around each change in a patch, as git has it.
const CONTEXT: usize = 3;

/// One thing that can be done to a change, to some lines, or to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    /// Accept an agent's lines. Nothing is written.
    Keep,
    /// Write back what an agent's lines replaced.
    Undo,
    Stage,
    Unstage,
    /// Put the working tree's lines back to what the index has.
    Discard,
}

impl Act {
    /// Whether it throws text away (and so can be taken back).
    pub fn discards(self) -> bool {
        matches!(self, Act::Undo | Act::Discard)
    }
}

impl Actions {
    /// What can be done to a file of the change, the accepting action
    /// first.
    pub fn acts(self) -> &'static [Act] {
        match self {
            Actions::KeepUndo => &[Act::Keep, Act::Undo],
            Actions::StageDiscard => &[Act::Stage, Act::Discard],
            Actions::Unstage => &[Act::Unstage],
            Actions::None => &[],
        }
    }
}

/// What can be done to one change or to some lines of a file: what can be
/// done to the file, when the source works line by line (`by_part`) and the
/// file is text that is there on both sides of the action. A deleted, moved
/// or conflicted file is acted on whole.
pub(crate) fn part_acts(actions: Actions, by_part: bool, status: FileStatus, kind: FileKind) -> &'static [Act] {
    if by_part && kind == FileKind::Text && matches!(status, FileStatus::Modified | FileStatus::Added) { actions.acts() } else { &[] }
}

/// Some of a file's changed lines: removed lines by their place in the old
/// text, added lines by theirs in the new one. Unchanged lines inside the
/// ranges count for nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// Which of the two texts a patch is applied to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Onto {
    /// The index, forward, from the working tree: unchanged lines are the
    /// index's own bytes, and an added line ends the way the index's lines
    /// do (as `git add` would store it where git converts line endings).
    /// The same patch in reverse discards from the working tree.
    Index,
    /// The index, in reverse, from `HEAD`: every line is its own text's
    /// bytes and unchanged lines are the index's.
    Staged,
}

/// A file's change as hunks git can apply, and the lines a [`Part`] picks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PartPatch {
    pub file: FileDiff,
    /// `(hunk, line)` of every picked changed line.
    pub picked: HashSet<(usize, usize)>,
}

impl PartPatch {
    pub fn picks(&self, hunk: usize, line: usize) -> bool {
        self.picked.contains(&(hunk, line))
    }
}

/// The change from `old` to `new` as a patch of whole hunks, with the
/// changed lines of `part` picked. `old_path` and `new_path` are relative to
/// the repository (`None` on the side that has no such file).
///
/// Line endings never make a line a change in `dove-diff`, so a line both
/// texts have is written once, with the bytes of the text the patch is
/// applied to. Where the two differ in having a newline at the end of the
/// file, that last line is written as removed and added again, which is how
/// a patch says it; it is never picked, so a part leaves the end of the file
/// as it is.
pub(crate) fn part_patch(old: &str, new: &str, old_path: Option<&str>, new_path: Option<&str>, part: &Part, onto: Onto) -> PartPatch {
    let diff = Diff::new(old, new, &DiffOptions::default());
    let style = match onto {
        Onto::Index => diff.old_lines().ending_style(),
        Onto::Staged => None,
    };
    let line = |kind: LineKind, side: Side, at: usize, restyle: bool| {
        let (text, lines) = match side {
            Side::Old => (old, diff.old_lines()),
            Side::New => (new, diff.new_lines()),
        };
        let ending = lines.ending(at);
        let crlf = match (restyle, style, ending) {
            (_, _, None) => false,
            (true, Some(style), _) => style == LineEnding::CrLf,
            (_, _, Some(ending)) => ending == LineEnding::CrLf,
        };
        let mut content = lines.line(text, at).to_owned();
        if crlf {
            content.push('\r');
        }
        DiffLine { kind, text: content, no_newline: ending.is_none() }
    };
    let context_side = match onto {
        Onto::Index => Side::Old,
        Onto::Staged => Side::New,
    };
    let mut hunks = Vec::new();
    let mut picked = HashSet::new();
    for hunk in diff.hunks(CONTEXT) {
        let mut lines: Vec<DiffLine> = Vec::with_capacity(hunk.rows.len() + 1);
        for row in diff.rows_in(hunk.rows.clone()) {
            match (row.kind, row.old, row.new) {
                (RowKind::Removed, Some(at), _) => {
                    if part.old.contains(&at) {
                        picked.insert((hunks.len(), lines.len()));
                    }
                    lines.push(line(LineKind::Removed, Side::Old, at, false));
                }
                (RowKind::Added, _, Some(at)) => {
                    if part.new.contains(&at) {
                        picked.insert((hunks.len(), lines.len()));
                    }
                    lines.push(line(LineKind::Added, Side::New, at, true));
                }
                (_, Some(old_at), Some(new_at)) => {
                    if diff.old_lines().ending(old_at).is_none() == diff.new_lines().ending(new_at).is_none() {
                        let at = if context_side == Side::Old { old_at } else { new_at };
                        lines.push(line(LineKind::Context, context_side, at, false));
                    } else {
                        lines.push(line(LineKind::Removed, Side::Old, old_at, false));
                        lines.push(line(LineKind::Added, Side::New, new_at, true));
                    }
                }
                _ => {}
            }
        }
        // A side with no lines names the line before it.
        let start = |lines: &Range<usize>| if lines.is_empty() { lines.start as u32 } else { lines.start as u32 + 1 };
        hunks.push(DiffHunk {
            old_start: start(&hunk.old),
            old_count: hunk.old.len() as u32,
            new_start: start(&hunk.new),
            new_count: hunk.new.len() as u32,
            section: String::new(),
            lines,
        });
    }
    let change = match (old_path, new_path) {
        (None, _) => FileChange::Added,
        (_, None) => FileChange::Deleted,
        _ => FileChange::Modified,
    };
    PartPatch {
        file: FileDiff { old_path: old_path.map(str::to_owned), new_path: new_path.map(str::to_owned), change, new_mode: None, hunks },
        picked,
    }
}

/// Stage, unstage or discard the picked lines of `patch` in the repository
/// at `root`.
pub(crate) fn apply_part(root: &Path, act: Act, patch: &PartPatch) -> anyhow::Result<()> {
    let picked = |hunk: usize, line: usize| patch.picks(hunk, line);
    if patch.picked.is_empty() {
        anyhow::bail!("there is no changed line there");
    }
    match act {
        Act::Stage => patch::stage_lines(root, &patch.file, &picked),
        Act::Unstage => patch::unstage_lines(root, &patch.file, &picked),
        Act::Discard => patch::discard_lines(root, &patch.file, &picked),
        Act::Keep | Act::Undo => anyhow::bail!("git's changes are staged or discarded"),
    }
}

/// Stage (`Act::Stage`) or discard (`Act::Discard`) the changed lines
/// `part` of the working tree's file `relative` (with `/`), where `index`
/// is its text in the index and `worktree` its text on disk: the editor's
/// "Stage this change" and "Revert this change". Blocking.
pub(crate) fn apply_working_part(
    git_root: &Path,
    relative: &str,
    index: &str,
    worktree: &str,
    part: &Part,
    act: Act,
) -> anyhow::Result<()> {
    if !matches!(act, Act::Stage | Act::Discard) {
        anyhow::bail!("only staging or discarding acts on the working tree");
    }
    apply_part(git_root, act, &part_patch(index, worktree, Some(relative), Some(relative), part, Onto::Index))
}

/// `new` with the changed lines of `part` as they were in `old`: its
/// removed lines back, its added lines gone. `None` when the part holds no
/// changed line.
pub(crate) fn undo_part(old: &str, new: &str, part: &Part) -> Option<String> {
    let diff = Diff::new(old, new, &DiffOptions::default());
    let mut picks = Picks::all();
    let mut any = false;
    for block in diff.blocks() {
        if block.old.end <= part.old.start && block.new.end <= part.new.start {
            continue;
        }
        for (offset, row) in diff.rows_in(block.rows.clone()).enumerate() {
            let inside = match (row.kind, row.old, row.new) {
                (RowKind::Removed, Some(at), _) => part.old.contains(&at),
                (RowKind::Added, _, Some(at)) => part.new.contains(&at),
                _ => false,
            };
            if inside {
                picks.set_row(block.rows.start + offset, Side::Old);
                any = true;
            }
        }
    }
    any.then(|| diff.compose(old, new, &picks))
}

/// How many changed lines of the change from `old` to `new` are in `part`.
pub(crate) fn changed_lines(old: &str, new: &str, part: &Part) -> usize {
    let diff = Diff::new(old, new, &DiffOptions::default());
    diff.blocks()
        .iter()
        .map(|block| {
            let within = |lines: &Range<usize>, part: &Range<usize>| lines.end.min(part.end).saturating_sub(lines.start.max(part.start));
            within(&block.old, &part.old) + within(&block.new, &part.new)
        })
        .sum()
}

/// `current` with what turned `after` into `before` done to it again: each
/// stretch of lines that differs between `after` and `before` is put into
/// `current` where `current` still has those lines of `after` and the line
/// on either side of them untouched. `None` when any stretch is not so.
///
/// This is how a discarded change comes back into a file that was edited
/// elsewhere since: `after` is the file as the discard left it, `before` as
/// it was, `current` as it is.
pub(crate) fn reapply(after: &str, before: &str, current: &str) -> Option<String> {
    let back = Diff::new(after, before, &DiffOptions::default());
    let since = Diff::new(after, current, &DiffOptions::default());
    let after_lines = back.old_lines().len();
    let mut out = String::with_capacity(current.len() + before.len().saturating_sub(after.len()));
    let mut done = 0;
    let push = |out: &mut String, text: &str| {
        if !text.is_empty() && !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(text);
    };
    for block in back.blocks() {
        let around = block.old.start.saturating_sub(1)..(block.old.end + 1).min(after_lines);
        let RangeMapping::Kept(kept) = since.map_range(Side::Old, around.clone()) else {
            return None;
        };
        // Where the stretch itself is, inside the lines found around it.
        let start = kept.start + (block.old.start - around.start);
        let end = start + block.old.len();
        push(&mut out, &current[since.new_lines().span(done..start)]);
        push(&mut out, &before[back.new_lines().span(block.new.clone())]);
        done = end;
    }
    push(&mut out, &current[since.new_lines().span(done..since.new_lines().len())]);
    Some(out)
}

/// A file before something was thrown away from it and as that left it;
/// `None` for no file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub path: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
}

fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Run `work`, which throws something away from the files at `paths`, and
/// say what each of them held before and holds after. Files it did not
/// change are left out; a file that cannot be read is too.
pub(crate) fn snapshotted<T>(paths: &[PathBuf], work: impl FnOnce() -> T) -> (Vec<Snapshot>, T) {
    let before: Vec<(PathBuf, Option<Vec<u8>>)> = paths.iter().filter_map(|path| Some((path.clone(), read_file(path).ok()?))).collect();
    let result = work();
    let snapshots = before
        .into_iter()
        .filter_map(|(path, before)| {
            let after = read_file(&path).ok()?;
            (after != before).then_some(Snapshot { path, before, after })
        })
        .collect();
    (snapshots, result)
}

/// Why a snapshot could not be put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PutBackError {
    /// The lines it would put back, or the lines around them, changed.
    Changed,
    Failed(String),
}

/// Put back what `snapshot` holds: the file as it was when nothing touched
/// it since, else the lines that were thrown away, into the file as it is
/// now ([`reapply`]). What the file holds afterwards (`None`: no file).
pub(crate) fn put_back(snapshot: &Snapshot) -> Result<Option<Vec<u8>>, PutBackError> {
    let path = &snapshot.path;
    let failed = |err: io::Error| PutBackError::Failed(format!("{}: {err}", path.display()));
    let current = read_file(path).map_err(failed)?;
    let restored = if current == snapshot.after {
        snapshot.before.clone()
    } else {
        fn text(bytes: &Option<Vec<u8>>) -> Option<&str> {
            std::str::from_utf8(bytes.as_deref()?).ok()
        }
        match (text(&snapshot.after), text(&snapshot.before), text(&current)) {
            (Some(after), Some(before), Some(current)) => Some(reapply(after, before, current).ok_or(PutBackError::Changed)?.into_bytes()),
            _ => return Err(PutBackError::Changed),
        }
    };
    match &restored {
        Some(bytes) => path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(path, bytes)).map_err(failed)?,
        None => fs::remove_file(path).map_err(failed)?,
    }
    Ok(restored)
}

/// How many things thrown away a change set keeps to put back.
const DISCARDS_KEPT: usize = 24;

/// Something a Discard or an Undo threw away that can still be put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discarded {
    /// What it was: "2 lines of gutter.rs", "gutter.rs", "4 files".
    pub what: SharedString,
    /// An agent's lines were undone (else git's change was discarded).
    pub undone: bool,
    files: Vec<Snapshot>,
    /// For a file or a whole change of an agent's that was undone: the
    /// edits that were settled before, so they are pending again.
    settled: Option<Settled>,
}

/// "2 lines of gutter.rs".
pub(crate) fn lines_of(lines: usize, file: &ChangeFile) -> SharedString {
    let name = file.display.rsplit('/').next().unwrap_or(&file.display);
    if lines == 1 { format!("1 line of {name}") } else { format!("{lines} lines of {name}") }.into()
}

/// How a set of files is named when something is done to all of them: the
/// one file's name, or how many there are.
pub(crate) fn files_named(files: &[&ChangeFile]) -> SharedString {
    match files {
        [file] => file.display.rsplit('/').next().unwrap_or(&file.display).to_owned().into(),
        files => format!("{} files", files.len()).into(),
    }
}

/// Both texts of a file as text; a side without the file is empty.
fn both_texts(texts: &FileTexts) -> Result<(std::sync::Arc<str>, std::sync::Arc<str>), SharedString> {
    let side = |side: &SideText| match side {
        SideText::Absent => Ok(std::sync::Arc::<str>::from("")),
        SideText::Text(text) => Ok(text.clone()),
        SideText::Unknown | SideText::Binary { .. } => Err(SharedString::new_static("Only text can be acted on line by line.")),
    };
    Ok((side(&texts.old)?, side(&texts.new)?))
}

/// What a write that did not go through says.
fn write_error(error: WriteError) -> SharedString {
    match error {
        WriteError::Stale => "The file changed while that was under way. Look at it again and repeat.".into(),
        WriteError::EditedSince => "The file on disk is no longer what is shown here, so nothing was written.".into(),
        WriteError::Unsupported => "This side of the change is not a file on disk.".into(),
        WriteError::Failed(message) => message,
    }
}

impl ChangeSet {
    /// What can be done to one change or to some lines of `file`: nothing
    /// when the file is acted on whole (see [`part_acts`]).
    pub fn part_acts(&self, file: &ChangeFile) -> &'static [Act] {
        let by_part = match &self.origin {
            Origin::Git(origin) => origin.onto().is_some(),
            Origin::Agent(_) | Origin::Held(_) => true,
        };
        part_acts(self.actions, by_part, file.status, file.kind)
    }

    /// Do `act` to the changed lines `part` of file `id`, as shown at
    /// `revision`: stage, unstage or discard them for git's changes, write
    /// them back as they were for an agent's. (Keeping an agent's lines
    /// writes nothing; it is the view's mark.) What a Discard or an Undo
    /// threw away can be put back ([`Self::put_back`]).
    pub fn act_on_part(
        &mut self,
        id: FileId,
        revision: u64,
        act: Act,
        part: Part,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let Some(file) = self.table.file(id).filter(|file| file.revision == revision) else {
            return Task::ready(Err(write_error(WriteError::Stale)));
        };
        if !self.part_acts(file).contains(&act) {
            return Task::ready(Err("That can't be done to part of this file.".into()));
        }
        let file = file.clone();
        let texts = self.load_texts(id, cx);
        match (&self.origin, act) {
            (Origin::Git(origin), Act::Stage | Act::Unstage | Act::Discard) => {
                let Some(onto) = origin.onto() else {
                    return Task::ready(Err(GONE.into()));
                };
                let root = origin.root().clone();
                cx.spawn(async move |this, cx| {
                    let (old, new) = both_texts(&texts.await?)?;
                    let named = file.clone();
                    let job = cx.background_executor().spawn(async move {
                        let path = &*file.display;
                        let old_path = (file.status != FileStatus::Added).then_some(path);
                        let patch = part_patch(&old, &new, old_path, Some(path), &part, onto);
                        // Only a discard writes to the file on disk.
                        let written: Vec<PathBuf> = file.disk.iter().filter(|_| act == Act::Discard).cloned().collect();
                        let (snapshots, result) =
                            snapshotted(&written, || apply_part(&root, act, &patch).map_err(|err| format!("{err:#}")));
                        (patch.picked.len(), snapshots, result)
                    });
                    let (lines, snapshots, result) = job.await;
                    let _ = this.update(cx, |this, cx| {
                        if !snapshots.is_empty() {
                            this.remember_discarded(
                                Discarded { what: lines_of(lines, &named), undone: false, files: snapshots, settled: None },
                                cx,
                            );
                        }
                        this.refresh(cx);
                    });
                    result.map_err(SharedString::from)
                })
            }
            (Origin::Agent(_) | Origin::Held(_), Act::Undo) => {
                let Some(path) = file.disk.clone() else {
                    return Task::ready(Err(write_error(WriteError::Unsupported)));
                };
                cx.spawn(async move |this, cx| {
                    let (old, new) = both_texts(&texts.await?)?;
                    let read = path.clone();
                    let job = cx.background_executor().spawn(async move {
                        (changed_lines(&old, &new, &part), undo_part(&old, &new, &part), read_file(&read).ok().flatten())
                    });
                    let (lines, text, before) = job.await;
                    let text = text.ok_or_else(|| SharedString::new_static("There is no changed line there."))?;
                    let write = this
                        .update(cx, |this, cx| this.write_text(id, revision, text.clone(), cx))
                        .map_err(|_| SharedString::new_static(GONE))?;
                    write.await.map_err(write_error)?;
                    let _ = this.update(cx, |this, cx| {
                        let files = vec![Snapshot { path, before, after: Some(text.into_bytes()) }];
                        this.remember_discarded(Discarded { what: lines_of(lines, &file), undone: true, files, settled: None }, cx);
                    });
                    Ok(())
                })
            }
            _ => Task::ready(Err("That can't be done to part of this file.".into())),
        }
    }

    /// Run `work`, which throws away something of the files at `paths`,
    /// off the UI thread; keep what it threw away so it can be put back;
    /// then read the change again.
    pub(super) fn act_discarding(
        &mut self,
        what: SharedString,
        paths: Vec<PathBuf>,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let job = cx.background_executor().spawn(async move { snapshotted(&paths, work) });
        cx.spawn(async move |this, cx| {
            let (snapshots, result) = job.await;
            let _ = this.update(cx, |this, cx| {
                if !snapshots.is_empty() {
                    this.remember_discarded(Discarded { what, undone: false, files: snapshots, settled: None }, cx);
                }
                this.refresh(cx);
            });
            result.map_err(SharedString::from)
        })
    }

    /// Keep `discarded` to put back: an agent's undone files with the edits
    /// that were pending before.
    pub(super) fn remember_undone(&mut self, what: SharedString, files: Vec<Snapshot>, settled: Settled, cx: &mut Context<Self>) {
        self.remember_discarded(Discarded { what, undone: true, files, settled: Some(settled) }, cx);
    }

    fn remember_discarded(&mut self, discarded: Discarded, cx: &mut Context<Self>) {
        if self.discarded.len() >= DISCARDS_KEPT {
            self.discarded.remove(0);
        }
        self.discarded.push(discarded);
        cx.notify();
    }

    /// The last thing a Discard or an Undo threw away that can still be put
    /// back.
    pub fn discarded(&self) -> Option<&Discarded> {
        self.discarded.last()
    }

    /// Stop offering to put the last discarded thing back.
    pub fn forget_discarded(&mut self, cx: &mut Context<Self>) {
        if self.discarded.pop().is_some() {
            cx.notify();
        }
    }

    /// Put back the last thing a Discard or an Undo threw away. A file
    /// nothing touched since is as it was before; one edited since gets the
    /// thrown-away lines back where the lines around them are unchanged.
    /// Where they are not, the file is left alone, the error says so, and
    /// the offer stands.
    pub fn put_back(&mut self, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Some(entry) = self.discarded.pop() else {
            return Task::ready(Ok(()));
        };
        cx.notify();
        let files = entry.files.clone();
        let job = cx
            .background_executor()
            .spawn(async move { files.into_iter().map(|snapshot| (put_back(&snapshot), snapshot)).collect::<Vec<_>>() });
        cx.spawn(async move |this, cx| {
            let results = job.await;
            let mut left = Vec::new();
            let mut written = Vec::new();
            let mut error = None;
            for (result, snapshot) in results {
                match result {
                    Ok(now) => written.push((snapshot.path, now)),
                    Err(why) => {
                        let name = snapshot.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                        error.get_or_insert_with(|| match why {
                            PutBackError::Changed => SharedString::from(format!(
                                "The lines around it in {name} changed since, so it can't be put back as it was."
                            )),
                            PutBackError::Failed(message) => message.into(),
                        });
                        left.push(snapshot);
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                if matches!(this.origin, Origin::Agent(_)) {
                    if let Some(settled) = entry.settled.clone() {
                        this.unsettle_agent(settled, cx);
                    }
                    for (path, now) in written {
                        if let Some(text) = now.and_then(|bytes| String::from_utf8(bytes).ok()) {
                            this.agent_wrote(path, text, cx);
                        }
                    }
                } else {
                    this.refresh(cx);
                }
                if !left.is_empty() {
                    this.remember_discarded(Discarded { files: left, ..entry }, cx);
                }
            });
            error.map_or(Ok(()), Err)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::git::tests::{commit_all, git, scratch};
    use core::prelude::v1::test;
    use dove_git::patch::{PatchMode, build_patch};

    /// `count` numbered lines, with the ones at `changed` (from 0) reading
    /// differently.
    fn lines(count: usize, changed: &[usize]) -> String {
        (0..count).map(|line| if changed.contains(&line) { format!("line {line} changed\n") } else { format!("line {line}\n") }).collect()
    }

    /// Ten such lines.
    fn text(changed: &[usize]) -> String {
        lines(10, changed)
    }

    fn patch_of(old: &str, new: &str, part: Part, onto: Onto, mode: PatchMode) -> Option<String> {
        let patch = part_patch(old, new, Some("a.txt"), Some("a.txt"), &part, onto);
        build_patch(&patch.file, &|hunk, line| patch.picks(hunk, line), mode)
    }

    #[test]
    fn a_source_offers_what_it_can_do_and_nothing_else() {
        use Act::{Discard, Keep, Stage, Undo, Unstage};
        assert_eq!(Actions::KeepUndo.acts(), [Keep, Undo]);
        assert_eq!(Actions::StageDiscard.acts(), [Stage, Discard]);
        assert_eq!(Actions::Unstage.acts(), [Unstage]);
        assert!(Actions::None.acts().is_empty());
        // One change or some lines: text that is there on both sides.
        let text = FileKind::Text;
        assert_eq!(part_acts(Actions::StageDiscard, true, FileStatus::Modified, text), [Stage, Discard]);
        assert_eq!(part_acts(Actions::StageDiscard, true, FileStatus::Added, text), [Stage, Discard]);
        assert_eq!(part_acts(Actions::Unstage, true, FileStatus::Modified, text), [Unstage]);
        assert_eq!(part_acts(Actions::KeepUndo, true, FileStatus::Modified, text), [Keep, Undo]);
        // A file that is gone, moved or unmerged is acted on whole; so is
        // one that is not text, and everything of a source that does not
        // work line by line (everything local against HEAD) or at all.
        for status in [FileStatus::Deleted, FileStatus::Renamed { similarity: 90 }, FileStatus::Conflicted, FileStatus::TypeChanged] {
            assert!(part_acts(Actions::StageDiscard, true, status, text).is_empty());
        }
        assert!(
            part_acts(Actions::StageDiscard, true, FileStatus::Modified, FileKind::Binary { old_size: None, new_size: None }).is_empty()
        );
        assert!(part_acts(Actions::StageDiscard, false, FileStatus::Modified, text).is_empty());
        assert!(part_acts(Actions::None, true, FileStatus::Modified, text).is_empty());
        assert!(Discard.discards() && Undo.discards() && !Stage.discards() && !Keep.discards() && !Unstage.discards());
    }

    #[test]
    fn staging_one_change_of_several_is_a_patch_of_that_change_alone() {
        // Two changes close enough to share a hunk, and one far away.
        let (old, new) = (lines(20, &[]), lines(20, &[1, 3, 15]));
        // The second one: old line 3 and new line 3.
        let staged = patch_of(&old, &new, Part { old: 3..4, new: 3..4 }, Onto::Index, PatchMode::Forward).unwrap();
        assert_eq!(
            staged,
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,7 +1,7 @@\n line 0\n line 1\n line 2\n-line 3\n+line 3 changed\n line 4\n line 5\n line 6\n"
        );
        // Discarding the same change is that patch seen from the working
        // tree, where the other change of the hunk stands.
        let discarded = patch_of(&old, &new, Part { old: 3..4, new: 3..4 }, Onto::Index, PatchMode::Reverse).unwrap();
        assert_eq!(
            discarded,
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,7 +1,7 @@\n line 0\n line 1 changed\n line 2\n-line 3\n+line 3 changed\n line 4\n line 5\n line 6\n"
        );
        // Lines with no change in them pick nothing.
        assert_eq!(patch_of(&old, &new, Part { old: 4..8, new: 4..8 }, Onto::Index, PatchMode::Forward), None);
        // Every change picked is the whole file.
        let all = part_patch(&old, &new, Some("a.txt"), Some("a.txt"), &Part { old: 0..20, new: 0..20 }, Onto::Index);
        assert!(all.file.covers_all(&|hunk, line| all.picks(hunk, line)));
        assert_eq!(all.file.hunks.len(), 2);
    }

    #[test]
    fn a_line_range_stages_only_its_lines_of_a_change() {
        // One change of three lines for two; the part is the first removed
        // line and the first added one.
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB1\nB2\ne\n";
        let patch = patch_of(old, new, Part { old: 1..2, new: 1..2 }, Onto::Index, PatchMode::Forward).unwrap();
        assert_eq!(patch, "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,5 +1,5 @@\n a\n-b\n c\n d\n+B1\n e\n");
        // Only the added side: one new line, nothing removed.
        let patch = patch_of(old, new, Part { old: 0..0, new: 2..3 }, Onto::Index, PatchMode::Forward).unwrap();
        assert_eq!(patch, "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,5 +1,6 @@\n a\n b\n c\n d\n+B2\n e\n");
        assert_eq!(changed_lines(old, new, &Part { old: 1..2, new: 1..2 }), 2);
        assert_eq!(changed_lines(old, new, &Part { old: 0..5, new: 0..4 }), 5);
        assert_eq!(changed_lines(old, new, &Part { old: 0..1, new: 3..4 }), 0);
    }

    #[test]
    fn a_patch_keeps_line_endings_and_the_end_of_the_file_as_they_are() {
        // A file of CRLF lines on both sides: every line carries its CR.
        let old = "a\r\nb\r\nc\r\n";
        let new = "a\r\nB\r\nc\r\n";
        let patch = patch_of(old, new, Part { old: 1..2, new: 1..2 }, Onto::Index, PatchMode::Forward).unwrap();
        assert!(patch.ends_with("@@ -1,3 +1,3 @@\n a\r\n-b\r\n+B\r\n c\r\n"), "{patch:?}");
        // The index has LF and the working tree CRLF (git converts): the
        // patch is in the index's bytes.
        let patch = patch_of("a\nb\nc\n", new, Part { old: 1..2, new: 1..2 }, Onto::Index, PatchMode::Forward).unwrap();
        assert!(patch.ends_with("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"), "{patch:?}");
        // From HEAD to the index every line is its own.
        let patch = patch_of("a\nb\nc\n", new, Part { old: 1..2, new: 1..2 }, Onto::Staged, PatchMode::Reverse).unwrap();
        assert!(patch.ends_with("@@ -1,3 +1,3 @@\n a\r\n-b\n+B\r\n c\r\n"), "{patch:?}");

        // The new text lost its last newline next to a change: the last
        // line is written both ways and stays out of the part.
        let old = "a\nb\nc\n";
        let new = "a\nB\nc";
        let part = Part { old: 1..2, new: 1..2 };
        let staged = patch_of(old, new, part.clone(), Onto::Index, PatchMode::Forward).unwrap();
        assert!(staged.ends_with("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"), "{staged:?}");
        let discarded = patch_of(old, new, part.clone(), Onto::Index, PatchMode::Reverse).unwrap();
        assert!(discarded.ends_with("@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n\\ No newline at end of file\n"), "{discarded:?}");
        let patch = part_patch(old, new, Some("a.txt"), Some("a.txt"), &part, Onto::Index);
        assert!(!patch.file.covers_all(&|hunk, line| patch.picks(hunk, line)));
    }

    #[test]
    fn undoing_part_of_an_agents_change_writes_only_those_lines_back() {
        let (old, new) = (text(&[]), text(&[1, 3, 9]));
        assert_eq!(undo_part(&old, &new, &Part { old: 3..4, new: 3..4 }).unwrap(), text(&[1, 9]));
        assert_eq!(undo_part(&old, &new, &Part { old: 0..10, new: 0..10 }).unwrap(), old);
        assert_eq!(undo_part(&old, &new, &Part { old: 4..8, new: 4..8 }), None);
        // One line of a change of several: the added line goes, the line it
        // replaced does not come back unless it is picked too.
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nC\nd\n";
        assert_eq!(undo_part(old, new, &Part { old: 0..0, new: 2..3 }).unwrap(), "a\nB\nd\n");
        assert_eq!(undo_part(old, new, &Part { old: 2..3, new: 2..3 }).unwrap(), "a\nB\nc\nd\n");
    }

    #[test]
    fn what_was_discarded_comes_back_while_the_lines_around_it_are_the_same() {
        let before = text(&[3]);
        let after = text(&[]);
        // Nothing happened since: the text as it was.
        assert_eq!(reapply(&after, &before, &after).unwrap(), before);
        // Edited elsewhere since: the lines come back among the new ones.
        let current = format!("new first line\n{}", text(&[8]));
        assert_eq!(reapply(&after, &before, &current).unwrap(), format!("new first line\n{}", text(&[3, 8])));
        // The line itself, or a line next to it, was edited since.
        assert_eq!(reapply(&after, &before, &text(&[4])), None);
        assert_eq!(reapply(&after, &before, &after.replace("line 3\n", "line three\n")), None);
        // Lines that were added come back where they were.
        let before = "a\nb\nextra 1\nextra 2\nc\n";
        let after = "a\nb\nc\n";
        assert_eq!(reapply(after, before, "a\nb\nc\nd\n").unwrap(), "a\nb\nextra 1\nextra 2\nc\nd\n");
        assert_eq!(reapply(after, before, "a\nB\nc\n"), None);
    }

    /// A repository with one file of ten lines committed, three of them
    /// changed on disk since.
    fn repo(name: &str) -> PathBuf {
        let dir = scratch(name);
        fs::write(dir.join("a.txt"), text(&[])).unwrap();
        commit_all(&dir, "base");
        fs::write(dir.join("a.txt"), text(&[1, 3, 9])).unwrap();
        dir
    }

    fn act(dir: &Path, act: Act, old: &str, new: &str, part: Part, onto: Onto) {
        let patch = part_patch(old, new, Some("a.txt"), Some("a.txt"), &part, onto);
        apply_part(dir, act, &patch).unwrap();
    }

    #[test]
    fn one_change_of_a_file_with_several_is_staged_unstaged_and_discarded_in_a_repository() {
        let dir = repo("parts");
        let (index, disk) = (text(&[]), text(&[1, 3, 9]));
        let read = |path: &str| fs::read_to_string(dir.join(path)).unwrap();
        let staged = || git(&dir, &["show", ":a.txt"]) + "\n";

        // Stage the middle change: the index has it, the disk is the same.
        act(&dir, Act::Stage, &index, &disk, Part { old: 3..4, new: 3..4 }, Onto::Index);
        assert_eq!(staged(), text(&[3]));
        assert_eq!(read("a.txt"), disk);
        assert_eq!(git(&dir, &["status", "--short"]), "MM a.txt");
        assert_eq!(git(&dir, &["diff", "--numstat"]), "2\t2\ta.txt");
        assert_eq!(git(&dir, &["diff", "--cached", "--numstat"]), "1\t1\ta.txt");

        // Discard the last change from the working tree: the index and the
        // other change on disk stay.
        act(&dir, Act::Discard, &text(&[3]), &disk, Part { old: 9..10, new: 9..10 }, Onto::Index);
        assert_eq!(read("a.txt"), text(&[1, 3]));
        assert_eq!(staged(), text(&[3]));
        assert_eq!(git(&dir, &["diff", "--numstat"]), "1\t1\ta.txt");

        // Unstage the staged change again: HEAD against the index.
        act(&dir, Act::Unstage, &index, &text(&[3]), Part { old: 3..4, new: 3..4 }, Onto::Staged);
        assert_eq!(staged(), index);
        assert_eq!(read("a.txt"), text(&[1, 3]));
        assert_eq!(git(&dir, &["status", "--short"]), "M a.txt");
        assert_eq!(git(&dir, &["diff", "--cached", "--numstat"]), "");

        // Nothing there to act on is an error, not a silent success.
        let nothing = part_patch(&index, &text(&[1, 3]), Some("a.txt"), Some("a.txt"), &Part { old: 5..6, new: 5..6 }, Onto::Index);
        assert!(apply_part(&dir, Act::Stage, &nothing).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn selected_lines_are_staged_and_discarded_in_a_repository() {
        let dir = scratch("lines");
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB1\nB2\nB3\ne\nf\n";
        fs::write(dir.join("a.txt"), old).unwrap();
        commit_all(&dir, "base");
        fs::write(dir.join("a.txt"), new).unwrap();
        let staged = || git(&dir, &["show", ":a.txt"]) + "\n";

        // Two of the three added lines and one of the removed ones.
        act(&dir, Act::Stage, old, new, Part { old: 1..2, new: 1..3 }, Onto::Index);
        assert_eq!(staged(), "a\nc\nd\nB1\nB2\ne\n");
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), new);
        // Discard the line added at the end from the disk.
        act(&dir, Act::Discard, &staged(), new, Part { old: 0..0, new: 5..6 }, Onto::Index);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "a\nB1\nB2\nB3\ne\n");
        assert_eq!(git(&dir, &["status", "--short"]), "MM a.txt");

        // Part of a file git does not know yet: the index gets a new file
        // of the picked lines.
        fs::write(dir.join("new.txt"), "one\ntwo\nthree\n").unwrap();
        let patch = part_patch("", "one\ntwo\nthree\n", None, Some("new.txt"), &Part { old: 0..0, new: 1..2 }, Onto::Index);
        apply_part(&dir, Act::Stage, &patch).unwrap();
        assert_eq!(git(&dir, &["show", ":new.txt"]), "two");
        assert_eq!(fs::read_to_string(dir.join("new.txt")).unwrap(), "one\ntwo\nthree\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_discard_is_put_back_whole_or_into_a_file_edited_since() {
        let dir = repo("putback");
        let path = dir.join("a.txt");
        let (index, disk) = (text(&[]), text(&[1, 3, 9]));
        let discard = |part: Part| {
            let patch = part_patch(&index, &fs::read_to_string(&path).unwrap(), Some("a.txt"), Some("a.txt"), &part, Onto::Index);
            let (snapshots, result) = snapshotted(std::slice::from_ref(&path), || apply_part(&dir, Act::Discard, &patch));
            result.unwrap();
            snapshots
        };
        let snapshots = discard(Part { old: 3..4, new: 3..4 });
        assert_eq!(snapshots.len(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), text(&[1, 9]));
        // Taken back at once: the file is what it was.
        assert_eq!(put_back(&snapshots[0]).unwrap(), Some(disk.clone().into_bytes()));
        assert_eq!(fs::read_to_string(&path).unwrap(), disk);

        // Discarded again, then another line is edited: the discarded line
        // comes back and the edit stays.
        let snapshots = discard(Part { old: 3..4, new: 3..4 });
        fs::write(&path, text(&[1, 9]).replace("line 6\n", "line six\n")).unwrap();
        put_back(&snapshots[0]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), disk.replace("line 6\n", "line six\n"));
        // Once the lines themselves were edited there is nothing to put
        // them back into, and the file is left alone.
        let snapshots = discard(Part { old: 3..4, new: 3..4 });
        let edited = fs::read_to_string(&path).unwrap().replace("line 3\n", "line 3 edited by hand\n");
        fs::write(&path, &edited).unwrap();
        assert_eq!(put_back(&snapshots[0]), Err(PutBackError::Changed));
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);

        // A file thrown away whole comes back; one that did not change is
        // not kept at all.
        let new = dir.join("new.txt");
        fs::write(&new, "new\n").unwrap();
        let (snapshots, _) = snapshotted(&[new.clone(), path.clone()], || fs::remove_file(&new).unwrap());
        assert_eq!(snapshots, vec![Snapshot { path: new.clone(), before: Some(b"new\n".to_vec()), after: None }]);
        put_back(&snapshots[0]).unwrap();
        assert_eq!(fs::read_to_string(&new).unwrap(), "new\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
