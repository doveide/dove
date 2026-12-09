//! Find in the diff: every place a text occurs in the change, folded lines
//! included.
//!
//! The files are searched off the UI thread, all of them for a new text and
//! one at a time as they are read or change afterwards. What is found is
//! kept per file, in row order, so a frame looks up only the rows it draws.
//! Going to a match opens the fold it is behind (and the file, when that is
//! collapsed) just far enough to show it.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::*;

use super::{
    BodyKind, CODE_PAD, DiffSurface, RULER,
    compute::FileData,
    model::{HEADER_HEIGHT, LINE_HEIGHT, Mode, display_columns},
    parts::{count_label, icon_button},
    select::{Match, find_matches, fold_hiding},
};
use crate::{changes::FileId, theme::tokens};

/// Key context of the find bar: the surface's single keys type there.
pub(crate) const FIND_CONTEXT: &str = "DoveChangesFind";
/// The bar's place from the top right corner of the rows.
const BAR_TOP: f32 = HEADER_HEIGHT + 8.;
const BAR_RIGHT: f32 = RULER + 10.;
/// Clear space kept left of a match the search scrolled sideways to.
const MATCH_LEAD: f32 = 48.;

/// A search under way: the bar is open.
pub(crate) struct Find {
    input: Entity<InputState>,
    /// What is being looked for.
    needle: String,
    /// Counts the texts looked for: what an older search found is dropped.
    generation: u64,
    /// The match the search is at: a file and which of its matches.
    pub current: Option<(FileId, usize)>,
    /// Searches still running.
    running: usize,
    searching: Option<Task<()>>,
    _subscription: Subscription,
}

impl DiffSurface {
    /// Open the find bar (or go back to it), starting from the selected
    /// text when that is part of one line.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_card(cx);
        let seed = self
            .selected_text()
            .filter(|text| !text.is_empty() && !text.contains('\n') && self.selection.is_some_and(|selection| !selection.lines));
        if self.find.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in this change"));
            let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => this.find_changed(cx),
                InputEvent::PressEnter { shift, .. } => this.find_step(!*shift, cx),
                _ => {}
            });
            self.find = Some(Find {
                input,
                needle: String::new(),
                generation: 0,
                current: None,
                running: 0,
                searching: None,
                _subscription: subscription,
            });
        }
        let Some(find) = &self.find else {
            return;
        };
        let input = find.input.clone();
        input.update(cx, |input, cx| {
            if let Some(seed) = seed {
                input.set_value(seed, window, cx);
            }
            input.focus(window, cx);
        });
        self.find_changed(cx);
        cx.notify();
    }

    /// Close the find bar and forget what it found.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.take().is_none() {
            return;
        }
        for state in &mut self.files {
            state.found = None;
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// The text in the bar is another one: search every file read so far.
    fn find_changed(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let needle = find.input.read(cx).value().to_string();
        if needle == find.needle {
            return;
        }
        find.needle = needle;
        find.generation += 1;
        find.current = None;
        find.running = 0;
        find.searching = None;
        // The file being edited shows the editor, which finds for itself.
        let edited = self.editing_file();
        let files: Vec<(FileId, Arc<FileData>)> = self
            .files
            .iter_mut()
            .filter_map(|state| {
                state.found = None;
                state.data.clone().filter(|_| Some(state.id) != edited).map(|data| (state.id, data))
            })
            .collect();
        self.search(files, true, cx);
        cx.notify();
    }

    /// Search `files` for the text in the bar, off the UI thread. `fresh`:
    /// this is the first search for the text, which then goes to its first
    /// match at or below the top of the viewport.
    fn search(&mut self, files: Vec<(FileId, Arc<FileData>)>, fresh: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        if find.needle.is_empty() || files.is_empty() {
            return;
        }
        let (needle, generation) = (find.needle.clone(), find.generation);
        let work = cx.background_executor().spawn(async move {
            files
                .into_iter()
                .map(|(id, data)| {
                    let found = find_matches(&data.diff, &data.old, &data.new, &needle);
                    (id, data.revision, found)
                })
                .collect::<Vec<_>>()
        });
        find.running += 1;
        let task = cx.spawn(async move |this, cx| {
            let results = work.await;
            let _ = this.update(cx, |this, cx| this.searched(generation, results, fresh, cx));
        });
        if fresh {
            find.searching = Some(task);
        } else {
            task.detach();
        }
    }

    fn searched(&mut self, generation: u64, results: Vec<(FileId, u64, Vec<Match>)>, fresh: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        if find.generation != generation {
            return;
        }
        find.running = find.running.saturating_sub(1);
        let edited = self.editing_file();
        for (id, revision, found) in results {
            if let Some(place) = self.place(id)
                && Some(id) != edited
                && self.files[place].data.as_ref().is_some_and(|data| data.revision == revision)
            {
                self.files[place].found = Some(Arc::new(found));
            }
        }
        if fresh && let Some((place, index)) = self.match_from_view(true) {
            self.go_to_match(place, index, cx);
        }
        cx.notify();
    }

    /// A file's rows came in or changed: search it too.
    pub(crate) fn search_file(&mut self, place: usize, cx: &mut Context<Self>) {
        let state = &mut self.files[place];
        state.found = None;
        let id = state.id;
        if let Some(find) = &mut self.find
            && find.current.is_some_and(|(file, _)| file == id)
        {
            find.current = None;
        }
        if let Some(data) = state.data.clone() {
            self.search(vec![(id, data)], false, cx);
        }
    }

    /// The first match at or below the top of the viewport (`forward`), or
    /// the last one above it; around the ends when there is none.
    fn match_from_view(&self, forward: bool) -> Option<(usize, usize)> {
        let top = self.scroll_top() + f64::from(HEADER_HEIGHT);
        let files = self.files.len();
        // Whether a match of file `place` is at or below the top. One that
        // is folded away is where its fold row is.
        let below = |place: usize, found: &Match| {
            let state = &self.files[place];
            let row = self.match_row(place, found);
            let at = state.sheet.row_top(row, state.wrapped.as_deref()).unwrap_or_else(|| {
                let item = state.sheet.items.partition_point(|item| item.row <= row).saturating_sub(1);
                state.sheet.items.get(item).map_or(0., |item| item.top)
            });
            self.file_top(place) + at + f64::from(LINE_HEIGHT) > top
        };
        let matches = |place: usize| self.files[place].found.as_deref().filter(|found| !found.is_empty());
        // A file's matches are in row order: the first one below is found
        // by halving, however many there are.
        let first_below = |place: usize, found: &[Match]| found.partition_point(|found| !below(place, found));
        if forward {
            let ahead = (0..files).find_map(|place| {
                let found = matches(place)?;
                let index = first_below(place, found);
                (index < found.len()).then_some((place, index))
            });
            ahead.or_else(|| (0..files).find_map(|place| matches(place).map(|_| (place, 0))))
        } else {
            let behind = (0..files).rev().find_map(|place| {
                let found = matches(place)?;
                first_below(place, found).checked_sub(1).map(|index| (place, index))
            });
            behind.or_else(|| (0..files).rev().find_map(|place| matches(place).map(|found| (place, found.len() - 1))))
        }
    }

    /// The row a match is on, in the mode's numbering.
    fn match_row(&self, place: usize, found: &Match) -> usize {
        match (self.mode, &self.files[place].data) {
            (Mode::Split, Some(data)) => data.diff.side_row_of(found.side, found.line),
            _ => found.row,
        }
    }

    /// Go to the match after the one the search is at (or before it),
    /// around the ends.
    pub fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = &self.find else {
            return;
        };
        let count = |place: usize| self.files[place].found.as_ref().map_or(0, |found| found.len());
        let at = find.current.and_then(|(file, index)| self.place(file).filter(|&place| index < count(place)).map(|place| (place, index)));
        let files = self.files.len();
        let next = match at {
            None => self.match_from_view(forward),
            Some((place, index)) if forward => {
                if index + 1 < count(place) {
                    Some((place, index + 1))
                } else {
                    (1..=files).map(|step| (place + step) % files).find(|&place| count(place) > 0).map(|place| (place, 0))
                }
            }
            Some((place, index)) => {
                if index > 0 {
                    Some((place, index - 1))
                } else {
                    (1..=files)
                        .map(|step| (place + files - step) % files)
                        .find(|&place| count(place) > 0)
                        .map(|place| (place, count(place) - 1))
                }
            }
        };
        if let Some((place, index)) = next {
            self.go_to_match(place, index, cx);
        }
    }

    /// Make match `index` of file `place` the one the search is at, and
    /// show it: its file when that is collapsed, its fold when it is folded
    /// away, and the scroll when it is off screen.
    fn go_to_match(&mut self, place: usize, index: usize, cx: &mut Context<Self>) {
        let Some(found) = self.files[place].found.as_ref().and_then(|found| found.get(index)).cloned() else {
            return;
        };
        let id = self.files[place].id;
        if self.files[place].body != BodyKind::Rows {
            self.anchored(|this| {
                let state = &mut this.files[place];
                state.collapsed = false;
                state.viewed = false;
                this.lay_out(place, cx);
            });
        }
        let row = self.match_row(place, &found);
        let state = &self.files[place];
        if let Some(data) = &state.data
            && let Some(region) = fold_hiding(&data.regions, &state.open, self.mode, row)
        {
            let fold = &data.regions[region];
            let mut open = state.open[region];
            open.reveal(row - fold.start(self.mode), fold.len());
            self.set_fold(place, region, open, cx);
        }
        if let Some(find) = &mut self.find {
            find.current = Some((id, index));
        }
        let state = &self.files[place];
        if let Some(row_top) = state.sheet.row_top(row, state.wrapped.as_deref()) {
            let top = self.file_top(place) + row_top;
            let height = f64::from(self.geometry.height);
            let y = top - self.scroll.target;
            // Under the pinned header and the bar, and above the bottom.
            if y < f64::from(BAR_TOP + 2. * LINE_HEIGHT) || y > height - f64::from(2. * LINE_HEIGHT) {
                self.scroll_to(top - height / 3., true, cx);
            }
        }
        // Sideways, when lines do not wrap.
        if !self.wrap
            && let Some(data) = &self.files[place].data
        {
            let line = data.line(found.side, found.line);
            let advance = self.geometry.advance;
            let (start, end) =
                (display_columns(&line[..found.range.start]) as f32 * advance, display_columns(&line[..found.range.end]) as f32 * advance);
            let room = self.geometry.code_width() - CODE_PAD;
            if start < self.scroll_x || end > self.scroll_x + room {
                self.scroll_x = (start - MATCH_LEAD).max(0.);
            }
        }
        cx.notify();
    }

    /// How many matches there are, and which one (from 1) the search is at.
    fn find_counts(&self) -> (usize, Option<usize>) {
        let current = self.find.as_ref().and_then(|find| find.current);
        let (mut total, mut at) = (0, None);
        for state in &self.files {
            let count = state.found.as_ref().map_or(0, |found| found.len());
            if let Some((file, index)) = current
                && file == state.id
                && index < count
            {
                at = Some(total + index + 1);
            }
            total += count;
        }
        (total, at)
    }

    /// The find bar, over the top right corner of the rows.
    pub(crate) fn find_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let t = tokens(cx);
        let (total, at) = self.find_counts();
        let unread = self.files.iter().filter(|state| state.data.is_none() && matches!(state.body, BodyKind::Skeleton)).count();
        let count = match (find.needle.is_empty(), total, at) {
            (true, ..) => String::new(),
            (false, 0, _) if find.running > 0 || unread > 0 => "Searching".to_string(),
            (false, 0, _) => "No matches".to_string(),
            (false, total, Some(at)) => format!("{} of {}", count_label(at), count_label(total)),
            (false, 1, None) => "1 match".to_string(),
            (false, total, None) => format!("{} matches", count_label(total)),
        };
        let missed = total == 0 && !find.needle.is_empty() && find.running == 0 && unread == 0;
        Some(
            h_flex()
                .id("diff-find")
                .key_context(FIND_CONTEXT)
                .occlude()
                .absolute()
                .top(px(BAR_TOP))
                .right(px(BAR_RIGHT))
                .h(px(34.))
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(4.))
                .rounded(px(9.))
                .bg(t.popover_bg)
                .border_1()
                .border_color(t.glass_border)
                .shadow(t.popover_shadows())
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                    "escape" => {
                        this.close_find(window, cx);
                        cx.stop_propagation();
                    }
                    "f3" => {
                        this.find_step(!event.keystroke.modifiers.shift, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }))
                .child(Icon::new(IconName::Search).size(px(13.)).text_color(t.text_muted).flex_none())
                .child(div().w(px(220.)).child(Input::new(&find.input).small().appearance(false).px_0().text_size(px(12.5))))
                .child(
                    div()
                        .flex_none()
                        .min_w(px(72.))
                        .px(px(4.))
                        .text_size(px(11.5))
                        .text_color(if missed { t.warning } else { t.text_muted })
                        .child(count),
                )
                .child(
                    icon_button("diff-find-previous", IconName::ChevronUp, "Previous match (Shift Enter)", &t)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_step(false, cx))),
                )
                .child(
                    icon_button("diff-find-next", IconName::ChevronDown, "Next match (Enter)", &t)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_step(true, cx))),
                )
                .child(
                    icon_button("diff-find-close", IconName::X, "Close (Esc)", &t)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(window, cx))),
                )
                .into_any_element(),
        )
    }
}
