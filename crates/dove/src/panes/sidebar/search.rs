//! The sidebar's Search tab ("Sidebar · Search", "Dove IDE · Code view ·
//! find and replace across files", "Find and replace"): the project's files
//! searched for the query as typed, or ignoring case (Aa), whole words (W)
//! or as a pattern (.*, where `$1` in the replacement puts back what the
//! brackets matched), off the UI thread, results showing as they are found
//! ("Searching · 1,204 of 12,431 files", with Stop). Results are grouped by
//! file with each line's matches lit; a file shows its first lines and "4
//! more in gutter.rs"; a click opens the file at the match. Past 2,000 lines
//! it says so and suggests a filter; a pattern that doesn't parse says what
//! is wrong and where.
//!
//! With words in the replace field each line shows what it turns into, and
//! each file and line can be left out (the checkboxes, a line's hover).
//! "Replace 15 in 3 files" opens the Replace preview over the code; Replace
//! all writes it (open files in their editor, the rest on disk), files an
//! agent is changing once it is done with them, and one Undo (or Ctrl Z
//! here) takes all of it back. Replace with AI picks the matches from a
//! description. Only and Skip under Filters narrow the files (the tree's
//! Find in folder fills Only); `.gitignore`d files are left out unless
//! asked for. By meaning turns a description into searches with AI and
//! lists the places it is about, best first, each with what it does. The
//! Down arrow in the query brings back recent searches.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dove_lsp::lsp_types as lsp;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    input::{Input, InputEvent, InputState, RopeExt as _},
    tooltip::ManagedTooltipExt as _,
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use regex::Regex;

use super::{
    ai_replace::{self, AiReplace, AiReplaceEvent, Candidate, checkbox},
    find::{self, Batch, FileHits, Options, Scope},
    outline::short_dir,
    parts::{ai_button, ask_footer, centred_state, progress_bar, skeleton_row, state_button, thousands},
    replace::{self, AfterEvent, AfterReplace, PreviewEvent, PreviewFile, Recent, ReplacePreview},
};
use crate::{
    kit::{Control as _, Role, role_icon, spinner},
    panes::{PaneDeps, agents_panel, file_icon},
    project::{NoticeLevel, ProjectEvent},
    tasks,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// The Search tab's key context.
const CONTEXT: &str = "DoveSearch";

actions!(
    search,
    [
        /// Ask AI about the results (the footer's button).
        AskAboutResults,
        /// Take back the last replace, in every file (Ctrl Z in the tab).
        UndoReplace
    ]
);

pub fn register(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-i", AskAboutResults, Some(CONTEXT)), KeyBinding::new("ctrl-z", UndoReplace, Some(CONTEXT))]);
}

/// Lines a file shows before "N more in it".
const SHOWN_HITS: usize = 4;
/// How long typing rests before the search starts.
const DEBOUNCE: Duration = Duration::from_millis(200);
/// Results listed for AI at most.
const ASK_HITS: usize = 60;
/// Lines of results kept at most ("Showing the first 2,000").
const MAX_LINES: usize = 2_000;
/// Matches counted at most ("10,000+ matches"); the search stops there.
const MAX_MATCHES: usize = 10_000;
/// How long the after-replace card stays.
const AFTER_FOR: Duration = Duration::from_secs(12);

/// What the results list is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    /// "Showing the first 2,000."
    TooMany,
    File(usize),
    /// "Worker is changing this file; waits for it".
    Waits(usize),
    Hit(usize, usize),
    More(usize),
    /// By meaning: place `ix` of the places AI picked.
    Place(usize),
}

/// Whether the query is found as text or described for AI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Exact,
    Meaning,
}

/// A search under way or done.
struct Run {
    searched: usize,
    total: usize,
    done: bool,
    /// The index it read was still being built: search again when it is.
    partial_index: bool,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

/// By meaning, once a description is sent.
enum Meaning {
    /// AI is turning it into searches (the task, held so it keeps running).
    Asking { _task: Task<()> },
    /// Its searches, most telling first, and each compiled for ranking.
    Searches(Vec<String>, Vec<Regex>),
}

/// A place By meaning lists: a result line and what it does.
struct Place {
    file: usize,
    hit: usize,
    why: String,
}

/// A file an agent is changing: replaced once the agent is done with it.
struct Pending {
    path: PathBuf,
    role: Role,
    matcher: Regex,
    with: String,
    expand: bool,
    skip: HashSet<u32>,
    picks: Option<HashMap<u32, String>>,
    /// The text, when Replace all was pressed, of the lines `skip` and
    /// `picks` name: if the agent moves them the replace is not made.
    anchors: Vec<(u32, String)>,
}

pub struct SearchView {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    query: Entity<InputState>,
    replace: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    options: Options,
    mode: Mode,
    include_ignored: bool,
    filters_open: bool,
    results: Vec<FileHits>,
    /// Result lines kept, and matches counted (the search stops at
    /// [`MAX_MATCHES`]).
    lines: usize,
    counted: usize,
    /// More lines than [`MAX_LINES`] were found; more matches than
    /// [`MAX_MATCHES`].
    capped: bool,
    over: bool,
    /// Files folded closed, and files showing all their lines.
    folded: HashSet<usize>,
    unfolded_all: HashSet<usize>,
    /// Files and lines (1-based) a replace leaves alone.
    skip_files: HashSet<PathBuf>,
    skip_lines: HashSet<(PathBuf, u32)>,
    items: Vec<Item>,
    list: ListState,
    run: Option<Run>,
    /// Why a glob can't be used.
    error: Option<SharedString>,
    /// Why the query's pattern doesn't parse ("Unclosed bracket after settled").
    pattern_error: Option<SharedString>,
    /// The hit opened last.
    selected: Option<(usize, usize)>,
    hovered: Option<usize>,
    /// The regular expression the results are for (to replace with).
    matcher: Option<Regex>,
    debounce: Option<Task<()>>,
    /// By meaning's searches, or AI still making them.
    meaning: Option<Meaning>,
    /// The description `meaning` is for.
    meaning_for: String,
    /// By meaning's places, best first, once AI picked them.
    places: Option<Vec<Place>>,
    places_task: Option<Task<()>>,
    /// The agent in each file (its role), for result rows' marks; and the
    /// files an agent is changing right now.
    marks: HashMap<PathBuf, Role>,
    working: HashMap<PathBuf, Role>,
    recent: Vec<Recent>,
    /// The recent searches under the query, and the one picked by arrow.
    recent_open: bool,
    recent_ix: Option<usize>,
    preview: Option<(Entity<ReplacePreview>, Subscription)>,
    /// The preview being worked out again (see [`Self::refresh_preview`]).
    preview_task: Option<Task<()>>,
    ai: Option<(Entity<AiReplace>, Subscription)>,
    /// Replace with AI's picks: by file, each picked line's new text.
    picks: Option<HashMap<PathBuf, HashMap<u32, String>>>,
    after: Option<(Entity<AfterReplace>, Subscription, Task<()>)>,
    /// The last replace, to undo: each file's text before and after.
    undo: Vec<(PathBuf, String, String)>,
    pending: Vec<Pending>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SearchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SearchView {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace"));
        let include = cx.new(|cx| InputState::new(window, cx).placeholder("src/**, *.rs"));
        let exclude = cx.new(|cx| InputState::new(window, cx).placeholder("**/tests/**, *.md"));
        let mut subscriptions = vec![
            cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    this.recent_open = false;
                    this.picks = None;
                    match this.mode {
                        Mode::Exact => this.search_soon(cx),
                        // A new description: the old searches are for something else.
                        // (Enter also sends a Change with the text as it was.)
                        Mode::Meaning => {
                            let changed = this.query.read(cx).value().trim() != this.meaning_for;
                            if changed && this.meaning.take().is_some() {
                                this.search(cx);
                            }
                        }
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.remember(cx);
                    match this.mode {
                        Mode::Exact => this.search(cx),
                        Mode::Meaning => this.ask_by_meaning(cx),
                    }
                }
                InputEvent::Blur => {
                    this.recent_open = false;
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&replace, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.open_preview(window, cx);
                } else if matches!(event, InputEvent::Change) {
                    this.picks = None;
                    this.rebuild(cx);
                    this.refresh_preview(DEBOUNCE, cx);
                }
            }),
            cx.subscribe(&include, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search_soon(cx);
                }
            }),
            cx.subscribe(&exclude, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search_soon(cx);
                }
            }),
            cx.subscribe_in(&deps.project, window, |this, _, event: &ProjectEvent, window, cx| match event {
                ProjectEvent::FilesChanged if this.run.as_ref().is_some_and(|run| run.partial_index) => this.search(cx),
                ProjectEvent::RootChanged => this.search(cx),
                // Agents' files change without the store saying so: look
                // again on the project's tick, as the tree does; a replace
                // waiting for an agent goes on once it is done.
                ProjectEvent::Tick => {
                    this.refresh_marks(cx);
                    this.run_pending(window, cx);
                }
                _ => {}
            }),
        ];
        let store = crate::agents::AgentStore::global(cx);
        subscriptions.push(cx.observe(&store, |this, _, cx| this.refresh_marks(cx)));
        let (marks, working) = agent_marks(cx);
        Self {
            deps,
            focus_handle: cx.focus_handle(),
            query,
            replace,
            include,
            exclude,
            options: Options::default(),
            mode: Mode::Exact,
            include_ignored: false,
            filters_open: false,
            results: Vec::new(),
            lines: 0,
            counted: 0,
            capped: false,
            over: false,
            folded: HashSet::new(),
            unfolded_all: HashSet::new(),
            skip_files: HashSet::new(),
            skip_lines: HashSet::new(),
            items: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            run: None,
            error: None,
            pattern_error: None,
            selected: None,
            hovered: None,
            matcher: None,
            debounce: None,
            meaning: None,
            meaning_for: String::new(),
            places: None,
            places_task: None,
            marks,
            working,
            recent: replace::load_recent(),
            recent_open: false,
            recent_ix: None,
            preview: None,
            preview_task: None,
            ai: None,
            picks: None,
            after: None,
            undo: Vec::new(),
            pending: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Put the keys in the query field, its text selected.
    pub fn focus_query(&self, window: &mut Window, cx: &mut App) {
        self.query.update(cx, |query, cx| {
            query.focus(window, cx);
            let len = query.value().len();
            query.set_selected_range(0..len, cx);
        });
    }

    /// The query as typed.
    #[cfg(test)]
    pub(super) fn query_text(&self, cx: &App) -> String {
        self.query.read(cx).value().to_string()
    }

    /// Search for `text` as typed (exact text), the query focused.
    pub fn search_for(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Exact;
        self.meaning = None;
        self.query.update(cx, |query, cx| {
            query.set_placeholder("Search", window, cx);
            query.set_value(text.to_owned(), window, cx);
            query.focus(window, cx);
        });
        self.remember(cx);
        self.search(cx);
    }

    /// Find in folder: `folder` (absolute) fills Only, the filters show.
    pub fn set_folder(&mut self, folder: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let relative = self.deps.project.read(cx).relative(folder).filter(|relative| !relative.is_empty());
        let only = relative.map(|relative| format!("{relative}/**")).unwrap_or_default();
        self.include.update(cx, |include, cx| include.set_value(only, window, cx));
        self.filters_open = true;
        self.search(cx);
    }

    fn search_soon(&mut self, cx: &mut Context<Self>) {
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.debounce = None;
                this.search(cx);
            });
        }));
    }

    /// Start the search again with what the fields say.
    fn search(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.run.take() {
            run.cancel.store(true, Ordering::Relaxed);
        }
        self.results.clear();
        self.lines = 0;
        self.counted = 0;
        self.capped = false;
        self.over = false;
        self.folded.clear();
        self.unfolded_all.clear();
        self.skip_files.clear();
        self.skip_lines.clear();
        self.selected = None;
        self.error = None;
        self.pattern_error = None;
        self.matcher = None;
        self.places = None;
        self.places_task = None;
        let query = self.query.read(cx).value().to_string();
        let plan = match self.mode {
            Mode::Meaning => match &self.meaning {
                Some(Meaning::Searches(patterns, _)) => find::SearchPlan::for_any_of(patterns).map(Some),
                _ => Ok(None),
            },
            Mode::Exact => find::SearchPlan::for_query(&query, self.options),
        };
        let plan = match plan {
            Ok(Some(plan)) => plan,
            Ok(None) => {
                self.rebuild(cx);
                return;
            }
            Err(reason) => {
                let full = regex::Regex::new(&query).err().map(|err| err.to_string());
                self.pattern_error = Some(full.map_or(reason, |full| replace::pattern_error(&query, &full)).into());
                self.rebuild(cx);
                return;
            }
        };
        let globs = (find::globs(&self.include.read(cx).value()), find::globs(&self.exclude.read(cx).value()));
        let (include, exclude) = match globs {
            (Ok(include), Ok(exclude)) => (include, exclude),
            (Err(reason), _) | (_, Err(reason)) => {
                self.error = Some(reason.into());
                self.rebuild(cx);
                return;
            }
        };
        let root = self.deps.project.read(cx).root().to_path_buf();
        let buffers = self.unsaved_buffers(&root, cx);
        let project = self.deps.project.read(cx);
        let hidden = if self.include_ignored { None } else { crate::pages::settings::general::hidden(Some(&root)) };
        let scope = Scope { folder: None, include, exclude, hidden };
        let indexed = (!self.include_ignored).then(|| project.files().clone());
        let trigrams = (!self.include_ignored).then(|| project.trigrams()).flatten();
        let partial_index = indexed.is_some() && project.is_indexing();
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = smol::channel::unbounded::<Batch>();
        let matcher = plan.text.clone();
        let work = {
            let cancel = cancel.clone();
            cx.background_executor().spawn(async move {
                let files = match indexed {
                    Some(files) => files,
                    None => Arc::new(find::all_files(&root, &cancel)),
                };
                // A file with unsaved edits is searched as its editor has it
                // (a replace changes open files there), not as on disk.
                let found: Vec<FileHits> = buffers
                    .iter()
                    .filter(|(relative, ..)| scope.takes(relative) && files.binary_search(relative).is_ok())
                    .filter_map(|(relative, path, text)| {
                        let hits = find::find_in_text(text, &plan.text);
                        (!hits.is_empty()).then(|| FileHits { path: path.clone(), relative: relative.clone(), hits })
                    })
                    .collect();
                if !found.is_empty() {
                    let _ = sender.try_send(Batch { found, searched: 0, total: files.len(), done: false });
                }
                find::search_indexed(&root, &files, &scope, &plan, trigrams.as_ref(), &cancel, |mut batch| {
                    batch.found.retain(|file| !buffers.iter().any(|(relative, ..)| *relative == file.relative));
                    sender.try_send(batch).is_ok()
                });
            })
        };
        let task = cx.spawn(async move |this, cx| {
            while let Ok(batch) = receiver.recv().await {
                let alive = this.update(cx, |this, cx| this.take_batch(batch, cx));
                if alive.is_err() {
                    break;
                }
            }
            work.await;
        });
        self.matcher = Some(matcher);
        self.run = Some(Run { searched: 0, total: 0, done: false, partial_index, cancel, _task: task });
        self.rebuild(cx);
    }

    fn take_batch(&mut self, batch: Batch, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        run.searched = batch.searched;
        run.total = batch.total;
        run.done = batch.done;
        let mut found = false;
        for mut file in batch.found {
            self.counted += file.matches();
            if self.lines >= MAX_LINES {
                self.capped = true;
            } else {
                if self.lines + file.hits.len() > MAX_LINES {
                    file.hits.truncate(MAX_LINES - self.lines);
                    self.capped = true;
                }
                self.lines += file.hits.len();
                self.results.push(file);
                found = true;
            }
            if self.counted >= MAX_MATCHES {
                // Enough to say "10,000+": the rest would only cost time.
                self.over = true;
                run.cancel.store(true, Ordering::Relaxed);
                run.done = true;
                break;
            }
        }
        if found && let Some(Meaning::Searches(_, ranking)) = &self.meaning {
            // Files move as better ones are found: what was folded or
            // picked by position no longer is.
            find::rank_by_meaning(&mut self.results, ranking);
            self.folded.clear();
            self.unfolded_all.clear();
            self.selected = None;
        }
        if self.run.as_ref().is_some_and(|run| run.done) && self.mode == Mode::Meaning && !self.results.is_empty() {
            self.pick_places(cx);
        }
        if found {
            self.rebuild(cx);
        } else {
            cx.notify();
        }
    }

    /// Stop the running search; what it found stays.
    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = &mut self.run {
            run.cancel.store(true, Ordering::Relaxed);
            run.done = true;
        }
        cx.notify();
    }

    /// Whether the results show what a replace makes of them.
    fn replacing(&self, cx: &App) -> bool {
        self.mode == Mode::Exact && (self.picks.is_some() || !self.replace.read(cx).value().is_empty())
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.items.clear();
        if let Some(places) = &self.places {
            self.items.extend((0..places.len()).map(Item::Place));
        } else {
            let replacing = self.replacing(cx);
            if self.capped {
                self.items.push(Item::TooMany);
            }
            for (file_ix, file) in self.results.iter().enumerate() {
                self.items.push(Item::File(file_ix));
                if self.folded.contains(&file_ix) {
                    continue;
                }
                if replacing && self.working.contains_key(&file.path) && !self.skip_files.contains(&file.path) {
                    self.items.push(Item::Waits(file_ix));
                }
                let shown = if self.unfolded_all.contains(&file_ix) { file.hits.len() } else { file.hits.len().min(SHOWN_HITS) };
                self.items.extend((0..shown).map(|hit| Item::Hit(file_ix, hit)));
                if shown < file.hits.len() {
                    self.items.push(Item::More(file_ix));
                }
            }
        }
        self.hovered = None;
        let top = self.list.logical_scroll_top();
        self.list.reset(self.items.len());
        if top.item_ix < self.items.len() {
            self.list.scroll_to(top);
        }
        cx.notify();
    }

    fn matches(&self) -> usize {
        self.results.iter().map(FileHits::matches).sum()
    }

    /// Whether line `line` of `file` changes in a replace.
    fn line_changes(&self, file: &FileHits, line: u32) -> bool {
        if self.skip_files.contains(&file.path) || self.skip_lines.contains(&(file.path.clone(), line)) {
            return false;
        }
        match &self.picks {
            Some(picks) => picks.get(&file.path).is_some_and(|lines| lines.contains_key(&line)),
            None => true,
        }
    }

    /// Matches a replace changes, and the files it changes.
    fn will_change(&self) -> (usize, usize) {
        let mut changes = 0;
        let mut files = 0;
        for file in &self.results {
            let count: usize = file.hits.iter().filter(|hit| self.line_changes(file, hit.line)).map(|hit| hit.matches).sum();
            if count > 0 {
                changes += count;
                files += 1;
            }
        }
        (changes, files)
    }

    fn toggle_option(&mut self, pick: impl Fn(&mut Options) -> &mut bool, cx: &mut Context<Self>) {
        let option = pick(&mut self.options);
        *option = !*option;
        self.search(cx);
    }

    /// Collapse every file, or open them all again.
    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.folded.len() == self.results.len() {
            self.folded.clear();
        } else {
            self.folded = (0..self.results.len()).collect();
        }
        self.rebuild(cx);
    }

    /// A file's checkbox: a file left out (or partly) comes back whole; a
    /// whole one is left out.
    fn toggle_file(&mut self, file_ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.results.get(file_ix).map(|file| file.path.clone()) else {
            return;
        };
        let partly = self.skip_lines.iter().any(|(skipped, _)| *skipped == path);
        if self.skip_files.remove(&path) || partly {
            self.skip_lines.retain(|(skipped, _)| *skipped != path);
        } else {
            self.skip_files.insert(path);
        }
        self.rebuild(cx);
        self.refresh_preview(Duration::ZERO, cx);
    }

    /// A line's Skip: left out of the replace, or back in.
    fn toggle_line(&mut self, file_ix: usize, line: u32, cx: &mut Context<Self>) {
        let Some(path) = self.results.get(file_ix).map(|file| file.path.clone()) else {
            return;
        };
        if self.skip_files.remove(&path) {
            // Taking one line of a left-out file brings it back alone.
            for hit in &self.results[file_ix].hits {
                if hit.line != line {
                    self.skip_lines.insert((path.clone(), hit.line));
                }
            }
        } else if !self.skip_lines.remove(&(path.clone(), line)) {
            self.skip_lines.insert((path, line));
        }
        self.rebuild(cx);
        self.refresh_preview(Duration::ZERO, cx);
    }

    fn open_hit(&mut self, file_ix: usize, hit_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.results.get(file_ix) else {
            return;
        };
        let Some(hit) = file.hits.get(hit_ix) else {
            return;
        };
        self.selected = Some((file_ix, hit_ix));
        let (path, line, column) = (file.path.clone(), hit.line, hit.column);
        self.remember(cx);
        self.open_at(path, line, column, window, cx);
        cx.notify();
    }

    fn open_at(&self, path: PathBuf, line: u32, column: u32, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, column, window, cx));
        });
    }

    /// The open files under `root` with unsaved edits: each one's path
    /// relative to `root` (`/` separated, as the search lists them), its
    /// path and its editor's text.
    fn unsaved_buffers(&self, root: &Path, cx: &App) -> Vec<(String, PathBuf, String)> {
        let Some(workspace) = self.deps.workspace.upgrade() else {
            return Vec::new();
        };
        let mut buffers: Vec<(String, PathBuf, String)> = Vec::new();
        for panel in workspace.read(cx).file_panels_under(root, cx) {
            let panel = panel.read(cx);
            let Ok(relative) = panel.path().strip_prefix(root) else {
                continue;
            };
            let relative: Vec<String> = relative.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
            let relative = relative.join("/");
            if buffers.iter().any(|(held, ..)| *held == relative) {
                continue;
            }
            if let Some(text) = panel.unsaved_text(cx) {
                buffers.push((relative, panel.path().to_path_buf(), text));
            }
        }
        buffers
    }

    /// Search again after a replace (or its undo): the files and lines the
    /// user left out stay out.
    fn search_again(&mut self, cx: &mut Context<Self>) {
        let (files, lines) = (self.skip_files.clone(), self.skip_lines.clone());
        self.search(cx);
        self.skip_files = files;
        self.skip_lines = lines;
        self.rebuild(cx);
    }

    /// The text of `path`: its editor's when it is open, else on disk.
    fn text_of(&self, path: &Path, cx: &App) -> Option<String> {
        match self.open_editor(path, cx) {
            Some(editor) => Some(editor.read(cx).text().to_string()),
            None => find::read_text(path),
        }
    }

    fn open_editor(&self, path: &Path, cx: &App) -> Option<Entity<gpui_kit::component::input::EditorState>> {
        let workspace = self.deps.workspace.upgrade()?;
        let panel = workspace
            .read(cx)
            .file_panels_under(path, cx)
            .into_iter()
            .find(|panel| !panel.read(cx).is_dormant() && dove_os::paths::same_path(panel.read(cx).path(), path))?;
        Some(panel.read(cx).editor().clone())
    }

    /// What a replace does to `path` now: its matches to change.
    fn edits_for(&self, path: &Path, text: &str, cx: &App) -> Vec<replace::Edit> {
        let Some(matcher) = &self.matcher else {
            return Vec::new();
        };
        let with = self.replace.read(cx).value().to_string();
        let skip: HashSet<u32> = self.skip_lines.iter().filter(|(skipped, _)| skipped == path).map(|(_, line)| *line).collect();
        let picks = self.picks.as_ref().map(|picks| picks.get(path).cloned().unwrap_or_default());
        replace::edits(text, matcher, &with, self.options.regex, &skip, picks.as_ref())
    }

    /// The preview's files, worked out from what is in them now.
    fn preview_files(&self, cx: &App) -> Vec<PreviewFile> {
        self.results
            .iter()
            .filter(|file| !self.skip_files.contains(&file.path))
            .filter_map(|file| {
                let text = self.text_of(&file.path, cx)?;
                let changes = replace::line_changes(&text, &self.edits_for(&file.path, &text, cx));
                (!changes.is_empty()).then(|| PreviewFile {
                    path: file.path.clone(),
                    relative: file.relative.clone(),
                    changes,
                    matches: file.matches(),
                    waits: self.working.get(&file.path).copied(),
                })
            })
            .collect()
    }

    /// The Replace preview over the code (Replace N in M files, Enter in
    /// the replace field). With no file open, the first result opens under it.
    fn open_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.matcher.is_none() || self.results.is_empty() || !self.replacing(cx) || self.run.as_ref().is_some_and(|run| !run.done) {
            return;
        }
        self.remember(cx);
        let files = self.preview_files(cx);
        let from: SharedString = self.query.read(cx).value().to_string().into();
        let to: SharedString = if self.picks.is_some() { "AI's picks".into() } else { self.replace.read(cx).value().to_string().into() };
        let preview = cx.new(|_| ReplacePreview::new(from, to, files));
        let subscription = cx.subscribe_in(&preview, window, |this, _, event: &PreviewEvent, window, cx| match event {
            PreviewEvent::Close => this.close_preview(cx),
            PreviewEvent::ReplaceAll => this.replace_all(window, cx),
            PreviewEvent::SkipFile(path) => {
                this.skip_files.insert(path.clone());
                this.rebuild(cx);
                this.refresh_preview(Duration::ZERO, cx);
            }
            PreviewEvent::Open(path, line) => this.open_at(path.clone(), *line, 1, window, cx),
        });
        replace::show_preview(self.deps.workspace.entity_id(), Some(preview.clone()), cx);
        self.preview = Some((preview, subscription));
        self.ensure_front_file(window, cx);
        self.notify_front(cx);
    }

    /// The overlays need a file in front: open the first result when none is.
    fn ensure_front_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        let none = self.deps.workspace.upgrade().is_none_or(|workspace| workspace.read(cx).active_file().is_none());
        if none && let Some(file) = self.results.first() {
            let hit = file.hits.first().map_or((1, 1), |hit| (hit.line, hit.column));
            self.open_at(file.path.clone(), hit.0, hit.1, window, cx);
        }
    }

    fn notify_front(&self, cx: &mut App) {
        if let Some(front) = self.deps.workspace.upgrade().and_then(|workspace| workspace.read(cx).active_file()) {
            front.update(cx, |_, cx| cx.notify());
        }
    }

    /// Work the preview out again after `delay` (typing rests), off the UI
    /// thread: it reads every result file. A newer one drops this one.
    fn refresh_preview(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some((preview, _)) = &self.preview else {
            return;
        };
        let preview = preview.downgrade();
        let matcher = self.matcher.clone();
        let with = self.replace.read(cx).value().to_string();
        let expand = self.options.regex;
        // As `preview_files`, with the open files' texts read here and the
        // others on disk, there.
        let jobs = self
            .results
            .iter()
            .filter(|file| !self.skip_files.contains(&file.path))
            .map(|file| {
                let open = self.open_editor(&file.path, cx).map(|editor| editor.read(cx).text().to_string());
                let skip: HashSet<u32> =
                    self.skip_lines.iter().filter(|(skipped, _)| *skipped == file.path).map(|(_, line)| *line).collect();
                let picks = self.picks.as_ref().map(|picks| picks.get(&file.path).cloned().unwrap_or_default());
                let file = PreviewFile {
                    path: file.path.clone(),
                    relative: file.relative.clone(),
                    changes: Vec::new(),
                    matches: file.matches(),
                    waits: self.working.get(&file.path).copied(),
                };
                (file, open, skip, picks)
            })
            .collect::<Vec<_>>();
        self.preview_task = Some(cx.spawn(async move |_, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let files = cx
                .background_executor()
                .spawn(async move {
                    let Some(matcher) = matcher else { return Vec::new() };
                    jobs.into_iter()
                        .filter_map(|(mut file, open, skip, picks)| {
                            let text = open.or_else(|| find::read_text(&file.path))?;
                            file.changes =
                                replace::line_changes(&text, &replace::edits(&text, &matcher, &with, expand, &skip, picks.as_ref()));
                            (!file.changes.is_empty()).then_some(file)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = preview.update(cx, |preview, cx| preview.set_files(files, cx));
        }));
    }

    fn close_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview.take().is_some() {
            replace::show_preview(self.deps.workspace.entity_id(), None, cx);
            self.notify_front(cx);
            cx.notify();
        }
    }

    /// Replace all: every file left in, in its editor when it is open,
    /// else on disk; files an agent is changing wait for it. Then the card
    /// says what changed and offers Undo.
    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(matcher) = self.matcher.clone() else {
            return;
        };
        let with = self.replace.read(cx).value().to_string();
        let paths: Vec<PathBuf> =
            self.results.iter().map(|file| file.path.clone()).filter(|path| !self.skip_files.contains(path)).collect();
        let mut undo = Vec::new();
        let mut replaced = 0;
        let mut changed_names = Vec::new();
        let mut waiting: Vec<(String, usize, Role)> = Vec::new();
        self.pending.clear();
        for path in paths {
            let Some(text) = self.text_of(&path, cx) else {
                continue;
            };
            let edits = self.edits_for(&path, &text, cx);
            if edits.is_empty() {
                continue;
            }
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            if let Some(role) = self.working.get(&path).copied() {
                waiting.push((name, edits.len(), role));
                let skip: HashSet<u32> = self.skip_lines.iter().filter(|(skipped, _)| *skipped == path).map(|(_, line)| *line).collect();
                let picks = self.picks.as_ref().map(|picks| picks.get(&path).cloned().unwrap_or_default());
                let anchors = replace::line_texts(&text, skip.iter().chain(picks.iter().flat_map(|picks| picks.keys())).copied());
                self.pending.push(Pending {
                    path: path.clone(),
                    role,
                    matcher: matcher.clone(),
                    with: with.clone(),
                    expand: self.options.regex,
                    skip,
                    picks,
                    anchors,
                });
                continue;
            }
            let after = replace::apply(&text, &edits);
            if self.write(&path, &text, &after, window, cx) {
                replaced += edits.len();
                changed_names.push(name);
                undo.push((path, text, after));
            }
        }
        self.undo = undo;
        self.close_preview(cx);
        self.close_ai(cx);
        self.picks = None;
        let title = match changed_names.as_slice() {
            [] => "Nothing replaced yet".to_owned(),
            [one] => format!("Replaced {replaced} in {one}"),
            [one, two] => format!("Replaced {replaced} in {one} and {two}"),
            many => format!("Replaced {replaced} in {} files", many.len()),
        };
        let waits = match waiting.as_slice() {
            [] => None,
            [(name, count, role)] => Some(format!("{count} in {name} will be replaced when {} is done with it.", role.label())),
            many => {
                let count: usize = many.iter().map(|(_, count, _)| count).sum();
                Some(format!("{count} in {} files will be replaced when their agents are done with them.", many.len()))
            }
        };
        self.show_after(title, waits, window, cx);
        self.search_again(cx);
    }

    /// Put `after` in place of `before` in `path`: one edit in its editor
    /// (one undo step there), else written on disk.
    fn write(&self, path: &Path, before: &str, after: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.open_editor(path, cx) {
            Some(editor) => {
                let rope = editor.read(cx).text().clone();
                if rope != before {
                    return false;
                }
                let (start, old_end, new_end) = changed_span(before, after);
                let edit = lsp::TextEdit::new(
                    lsp::Range::new(rope.offset_to_position(start), rope.offset_to_position(old_end)),
                    after[start..new_end].to_string(),
                );
                editor.update(cx, |editor, cx| editor.apply_lsp_edits(&vec![edit], window, cx));
                true
            }
            None => match std::fs::write(path, after) {
                Ok(()) => true,
                Err(err) => {
                    notify(window, cx, NoticeLevel::Error, format!("Couldn't write {}: {err}", path.display()));
                    false
                }
            },
        }
    }

    /// Files whose agent is done: their waiting replace goes on.
    fn run_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_empty() {
            return;
        }
        let (ready, waiting): (Vec<Pending>, Vec<Pending>) =
            std::mem::take(&mut self.pending).into_iter().partition(|pending| !self.working.contains_key(&pending.path));
        self.pending = waiting;
        for pending in ready {
            let Some(text) = self.text_of(&pending.path, cx) else {
                continue;
            };
            let name = pending.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            if !replace::lines_in_place(&text, &pending.anchors) {
                let title = format!("Didn't replace in {name}: {} moved the lines you picked", pending.role.label());
                self.show_after(title, Some("Search again to replace there.".into()), window, cx);
                continue;
            }
            let edits = replace::edits(&text, &pending.matcher, &pending.with, pending.expand, &pending.skip, pending.picks.as_ref());
            if edits.is_empty() {
                continue;
            }
            let after = replace::apply(&text, &edits);
            if self.write(&pending.path, &text, &after, window, cx) {
                let waits = self.pending.first().map(|next| format!("{} more wait for {}.", self.pending.len(), next.role.label()));
                self.show_after(
                    format!("Replaced {} in {name}, now that {} is done", edits.len(), pending.role.label()),
                    waits,
                    window,
                    cx,
                );
                self.undo.push((pending.path, text, after));
            }
        }
    }

    /// The card over the code after a replace, for a while.
    fn show_after(&mut self, title: String, waiting: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let card = cx.new(|_| AfterReplace { title: title.into(), waiting: waiting.map(Into::into) });
        let subscription = cx.subscribe_in(&card, window, |this, _, event: &AfterEvent, window, cx| match event {
            AfterEvent::Undo => this.undo_replace(window, cx),
        });
        let hide = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AFTER_FOR).await;
            let _ = this.update(cx, |this, cx| this.hide_after(cx));
        });
        replace::show_after(self.deps.workspace.entity_id(), Some(card.clone()), cx);
        self.after = Some((card, subscription, hide));
        self.notify_front(cx);
    }

    fn hide_after(&mut self, cx: &mut Context<Self>) {
        if self.after.take().is_some() {
            replace::show_after(self.deps.workspace.entity_id(), None, cx);
            self.notify_front(cx);
        }
    }

    /// Undo the last replace in every file it changed (those changed since
    /// stay as they are); what still waited for an agent won't happen.
    fn undo_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let undo = std::mem::take(&mut self.undo);
        let cancelled = std::mem::take(&mut self.pending).len();
        if undo.is_empty() && cancelled == 0 {
            return;
        }
        let mut back = 0;
        let mut moved = 0;
        for (path, before, after) in undo {
            let now = self.text_of(&path, cx);
            if now.as_deref() == Some(after.as_str()) && self.write(&path, &after, &before, window, cx) {
                back += 1;
            } else {
                moved += 1;
            }
        }
        self.hide_after(cx);
        let mut text = format!("Undid the replace in {back} {}", if back == 1 { "file" } else { "files" });
        if moved > 0 {
            text.push_str(&format!("; {moved} changed since and stayed as they are"));
        }
        notify(window, cx, NoticeLevel::Success, text);
        self.search_again(cx);
    }

    /// Replace with AI: the card over the code with the lines found.
    fn open_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.matcher.is_none() || self.results.is_empty() || self.mode != Mode::Exact {
            return;
        }
        let Some(matcher) = self.matcher.clone() else {
            return;
        };
        let mut candidates = Vec::new();
        'files: for file in &self.results {
            let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            for hit in &file.hits {
                if candidates.len() == ai_replace::MAX_CANDIDATES {
                    break 'files;
                }
                let found = matcher.find(&hit.preview).map(|found| found.as_str().to_owned()).unwrap_or_default();
                candidates.push(Candidate {
                    path: file.path.clone(),
                    place: format!("{name}:{}", hit.line),
                    line: hit.line,
                    text: hit.preview.trim().to_owned(),
                    found,
                    pick: false,
                    with: String::new(),
                    why: String::new(),
                });
            }
        }
        let (query, with) = (self.query.read(cx).value().to_string(), self.replace.read(cx).value().to_string());
        let description = if with.is_empty() { String::new() } else { format!("rename {query} to {with}") };
        let total = self.matches();
        let card = cx.new(|cx| AiReplace::new(description, candidates, total, window, cx));
        let subscription = cx.subscribe_in(&card, window, |this, card, event: &AiReplaceEvent, window, cx| match event {
            AiReplaceEvent::Close => {
                this.picks = None;
                this.close_ai(cx);
                this.rebuild(cx);
            }
            AiReplaceEvent::Preview => {
                this.picks = Some(ai_replace::picks(&card.read(cx).candidates));
                this.rebuild(cx);
                this.close_ai(cx);
                this.open_preview(window, cx);
            }
            AiReplaceEvent::Replace => {
                this.picks = Some(ai_replace::picks(&card.read(cx).candidates));
                this.replace_all(window, cx);
            }
        });
        replace::show_card(self.deps.workspace.entity_id(), Some(card.clone().into()), cx);
        self.ai = Some((card, subscription));
        self.ensure_front_file(window, cx);
        self.notify_front(cx);
    }

    fn close_ai(&mut self, cx: &mut Context<Self>) {
        if self.ai.take().is_some() {
            replace::show_card(self.deps.workspace.entity_id(), None, cx);
            self.notify_front(cx);
        }
    }

    /// By meaning: AI turns the description into searches (off the UI
    /// thread), then they run as a search does.
    fn ask_by_meaning(&mut self, cx: &mut Context<Self>) {
        let description = self.query.read(cx).value().trim().to_string();
        self.meaning_for.clone_from(&description);
        if description.is_empty() {
            return;
        }
        let scope = find::globs(&self.include.read(cx).value()).ok().flatten();
        let project = self.deps.project.read(cx);
        let files: Vec<String> =
            project.files().iter().filter(|file| scope.as_ref().is_none_or(|scope| scope.is_match(file.as_str()))).cloned().collect();
        let prompt = find::meaning_prompt(&description, None, &files);
        let task = cx.spawn(async move |this, cx| {
            let answer = cx
                .background_executor()
                .spawn(
                    async move { dove_agents::native::complete("runner", find::MEANING_SYSTEM, &prompt).map_err(|err| format!("{err:#}")) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                if !matches!(this.meaning, Some(Meaning::Asking { .. })) || this.mode != Mode::Meaning {
                    return;
                }
                let searches = answer.and_then(|answer| find::meaning_patterns(&answer)).and_then(|patterns| {
                    let ranking =
                        patterns.iter().map(|pattern| find::any_of(std::slice::from_ref(pattern))).collect::<Result<Vec<_>, _>>()?;
                    Ok((patterns, ranking))
                });
                match searches {
                    Ok((patterns, ranking)) => {
                        this.meaning = Some(Meaning::Searches(patterns, ranking));
                        this.search(cx);
                    }
                    Err(reason) => {
                        this.meaning = None;
                        this.search(cx);
                        this.error = Some(reason.into());
                        cx.notify();
                    }
                }
            });
        });
        self.meaning = Some(Meaning::Asking { _task: task });
        self.search(cx);
    }

    /// By meaning found lines: AI picks the places the description is
    /// about, best first, and says what each does.
    fn pick_places(&mut self, cx: &mut Context<Self>) {
        if self.places_task.is_some() || self.places.is_some() {
            return;
        }
        let description = self.query.read(cx).value().trim().to_string();
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut asked: Vec<(String, String)> = Vec::new();
        'files: for (file_ix, file) in self.results.iter().enumerate() {
            if crate::ai::never_send(None, &file.path) {
                continue;
            }
            let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            for (hit_ix, hit) in file.hits.iter().enumerate() {
                if asked.len() == find::PLACES_HITS {
                    break 'files;
                }
                lines.push((file_ix, hit_ix));
                asked.push((format!("{name}:{}", hit.line), hit.preview.clone()));
            }
        }
        let prompt = find::places_prompt(&description, &asked);
        let count = asked.len();
        self.places_task = Some(cx.spawn(async move |this, cx| {
            let answer =
                cx.background_executor().spawn(async move { dove_agents::native::complete("runner", find::PLACES_SYSTEM, &prompt) }).await;
            let _ = this.update(cx, |this, cx| {
                this.places_task = None;
                // Without AI's picks the grouped results stay.
                if let Ok(answer) = answer {
                    let places: Vec<Place> = find::parse_places(&answer, count)
                        .into_iter()
                        .map(|(id, why)| Place { file: lines[id].0, hit: lines[id].1, why })
                        .collect();
                    if !places.is_empty() {
                        this.places = Some(places);
                    }
                }
                this.rebuild(cx);
            });
        }));
    }

    /// Stop asking AI for searches.
    fn stop_asking(&mut self, cx: &mut Context<Self>) {
        if matches!(self.meaning, Some(Meaning::Asking { .. })) {
            self.meaning = None;
            cx.notify();
        }
    }

    fn refresh_marks(&mut self, cx: &mut Context<Self>) {
        let (marks, working) = agent_marks(cx);
        if marks != self.marks || working != self.working {
            self.marks = marks;
            self.working = working;
            self.rebuild(cx);
        }
    }

    /// Keep the search for the Down arrow.
    fn remember(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().to_string();
        let with = self.replace.read(cx).value().to_string();
        let kind = match (self.mode, self.options.regex) {
            (Mode::Meaning, _) => "meaning",
            (Mode::Exact, true) => "pattern",
            (Mode::Exact, false) => "",
        };
        let before = self.recent.clone();
        replace::remember(
            &mut self.recent,
            Recent { query, replace: (!with.is_empty() && self.mode == Mode::Exact).then_some(with), kind: kind.into() },
        );
        if self.recent != before {
            replace::save_recent(&self.recent);
        }
    }

    /// Bring back recent search `ix`.
    fn use_recent(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recent) = self.recent.get(ix).cloned() else {
            return;
        };
        self.recent_open = false;
        self.mode = if recent.kind == "meaning" { Mode::Meaning } else { Mode::Exact };
        self.options.regex = recent.kind == "pattern";
        self.meaning = None;
        self.query.update(cx, |query, cx| query.set_value(recent.query.clone(), window, cx));
        self.replace.update(cx, |replace, cx| replace.set_value(recent.replace.clone().unwrap_or_default(), window, cx));
        match self.mode {
            Mode::Exact => self.search(cx),
            Mode::Meaning => self.ask_by_meaning(cx),
        }
    }

    fn clear_recent(&mut self, cx: &mut Context<Self>) {
        self.recent.clear();
        self.recent_open = false;
        replace::save_recent(&self.recent);
        cx.notify();
    }

    /// Down, Up, Enter and Escape in the query while recent searches show.
    fn recent_keys(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if !self.recent_open {
            if key == "down" && !self.recent.is_empty() {
                self.recent_open = true;
                self.recent_ix = Some(0);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        match key {
            "down" => self.recent_ix = Some(self.recent_ix.map_or(0, |ix| (ix + 1).min(self.recent.len().saturating_sub(1)))),
            "up" => self.recent_ix = Some(self.recent_ix.map_or(0, |ix| ix.saturating_sub(1))),
            "escape" => self.recent_open = false,
            "enter" => {
                if let Some(ix) = self.recent_ix {
                    self.use_recent(ix, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// AI gets the query and the lines found.
    fn ask_about_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().to_string();
        if self.results.is_empty() {
            return;
        }
        let mut prompt = format!(
            "I searched the project for `{query}` and found {} matches in {} files. Explain what these places have in common and how they relate:\n",
            self.matches(),
            self.results.len()
        );
        for (file, hit) in self.results.iter().flat_map(|file| file.hits.iter().map(move |hit| (file, hit))).take(ASK_HITS) {
            prompt.push_str(&format!("- {}:{}: {}\n", file.relative, hit.line, hit.preview.trim()));
        }
        agents_panel::ask(prompt, None, window, cx);
    }

    /// The query, its options and results, for the automation's `state`.
    #[cfg(automation)]
    pub(crate) fn automation_state(&self, cx: &App) -> serde_json::Value {
        let (changes, changed_files) = self.will_change();
        serde_json::json!({
            "query": self.query.read(cx).value().to_string(),
            "replace": self.replace.read(cx).value().to_string(),
            "options": { "case": self.options.case, "word": self.options.word, "regex": self.options.regex },
            "only": self.include.read(cx).value().to_string(),
            "error": self.error.as_deref().or(self.pattern_error.as_deref()),
            "searching": self.run.as_ref().is_some_and(|run| !run.done),
            "capped": self.capped,
            "will_change": changes,
            "will_change_files": changed_files,
            "preview": self.preview.is_some(),
            "pending": self.pending.len(),
            "places": self.places.as_ref().map(|places| places.iter().map(|place| place.why.clone()).collect::<Vec<_>>()),
            "files": self.results.iter().map(|file| serde_json::json!({
                "path": file.relative,
                "matches": file.matches(),
                "lines": file.hits.iter().map(|hit| hit.line).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }

    fn hover_listener(&self, ix: usize, cx: &mut Context<Self>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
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
        })
    }

    fn render_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(item) = self.items.get(ix).copied() else {
            return div().into_any_element();
        };
        let hovered = self.hovered == Some(ix);
        let replacing = self.replacing(cx);
        match item {
            Item::TooMany => h_flex()
                .w_full()
                .items_start()
                .gap(px(7.))
                .py(px(8.))
                .px(px(10.))
                .bg(with_alpha(t.yellow, 0x12))
                .child(div().pt(px(2.)).child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow)))
                .child(
                    v_flex()
                        .flex_1()
                        .gap(px(3.))
                        .child(div().text_size(px(12.)).text_color(t.text).child(format!("Showing the first {}.", thousands(MAX_LINES))))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(t.text_muted)
                                .child("Turn on W for whole words, or add a folder under Filters."),
                        ),
                )
                .into_any_element(),
            Item::File(file_ix) => {
                let file = &self.results[file_ix];
                let open = !self.folded.contains(&file_ix);
                let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let mark = self.marks.get(&file.path).copied();
                let skipped = self.skip_files.contains(&file.path);
                let partly = !skipped && file.hits.iter().any(|hit| !self.line_changes(file, hit.line));
                h_flex()
                    .id(("search-file", ix))
                    .control(
                        accesskit::Role::TreeItem,
                        match file.matches() {
                            1 => format!("{name}, 1 match"),
                            count => format!("{name}, {count} matches"),
                        },
                        &t,
                    )
                    .w_full()
                    .h(px(24.))
                    .pl(px(6.))
                    .pr(px(8.))
                    .gap(px(6.))
                    .cursor_pointer()
                    .when(hovered, |this| this.bg(t.surface_subtle))
                    .on_hover(self.hover_listener(ix, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.folded.remove(&file_ix) {
                            this.folded.insert(file_ix);
                        }
                        this.rebuild(cx);
                    }))
                    .child(
                        div().flex().flex_none().items_center().justify_center().w(px(14.)).child(
                            Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(px(if open { 14. } else { 12. }))
                                .text_color(t.text_muted),
                        ),
                    )
                    .when(replacing, |this| {
                        let check = if partly {
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(px(14.))
                                .rounded(px(4.))
                                .bg(t.blue)
                                .child(div().w(px(8.)).h(px(2.)).rounded(px(1.)).bg(t.text))
                        } else {
                            checkbox(!skipped, &t)
                        };
                        this.child(
                            div()
                                .id(("search-file-check", ix))
                                .control(accesskit::Role::CheckBox, "Replace in this file", &t)
                                .aria_toggled(if skipped {
                                    accesskit::Toggled::False
                                } else if partly {
                                    accesskit::Toggled::Mixed
                                } else {
                                    accesskit::Toggled::True
                                })
                                .flex_none()
                                .child(check)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_file(file_ix, cx);
                                })),
                        )
                    })
                    .child(file_icon(&file.path, t.text_muted, &t).size(px(14.)).flex_none())
                    .child(div().flex_shrink_0().text_size(px(12.5)).text_color(t.text).child(name))
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(short_dir(&file.relative)),
                    )
                    .child(div().flex_1())
                    .when_some(mark, |this, role| this.child(role_icon(role, 13., &t)))
                    .child(crate::kit::count(file.matches().to_string(), &t).font_weight(FontWeight::NORMAL))
                    .into_any_element()
            }
            Item::Waits(file_ix) => {
                let role = self.results.get(file_ix).and_then(|file| self.working.get(&file.path)).copied().unwrap_or(Role::Worker);
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .pt(px(3.))
                    .pb(px(4.))
                    .pl(px(28.))
                    .pr(px(8.))
                    .child(role_icon(role, 13., &t))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(role.color(&t))
                            .child(format!("{} is changing this file; waits for it", role.label())),
                    )
                    .into_any_element()
            }
            Item::Hit(file_ix, hit_ix) => {
                let file = &self.results[file_ix];
                let hit = &file.hits[hit_ix];
                let selected = self.selected == Some((file_ix, hit_ix));
                let line = hit.line;
                let changes = replacing && self.line_changes(file, line);
                let left_out = replacing && !changes;
                let with = self.replace.read(cx).value().to_string();
                let new_for = |found: &str| -> Option<String> {
                    if !changes {
                        return None;
                    }
                    if let Some(picks) = &self.picks {
                        return picks.get(&file.path).and_then(|lines| lines.get(&line)).cloned();
                    }
                    if self.options.regex
                        && let Some(matcher) = &self.matcher
                        && let Some(caps) = matcher.captures(found)
                    {
                        let mut expanded = String::new();
                        caps.expand(&with, &mut expanded);
                        return Some(expanded);
                    }
                    Some(with.clone())
                };
                let preview = if replacing {
                    replaced_line(&hit.preview, &hit.ranges, new_for, &t)
                } else {
                    highlighted(&hit.preview, &hit.ranges, &t)
                };
                h_flex()
                    .id(("search-hit", ix))
                    .control(accesskit::Role::TreeItem, format!("Line {line}: {}", hit.preview.trim()), &t)
                    .aria_selected(selected)
                    .w_full()
                    .h(px(22.))
                    .pl(px(22.))
                    .pr(px(8.))
                    .cursor_pointer()
                    .overflow_hidden()
                    .when(left_out, |this| this.opacity(0.45))
                    .when(selected || hovered, |this| this.bg(t.surface_subtle))
                    .on_hover(self.hover_listener(ix, cx))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_hit(file_ix, hit_ix, window, cx)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(24.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_faint)
                            .child(hit.line.to_string()),
                    )
                    .child(preview)
                    .when(hovered && replacing, |this| {
                        this.child(div().flex_1()).child(
                            div()
                                .id(("search-skip-line", ix))
                                .control(accesskit::Role::Button, if left_out { "Replace this line" } else { "Leave this line" }, &t)
                                .flex_none()
                                .p(px(2.))
                                .rounded(px(4.))
                                .bg(t.chrome_bg)
                                .hover(|this| this.bg(t.surface_hover))
                                .child(
                                    Icon::new(if left_out { IconName::Plus } else { IconName::Minus })
                                        .size(px(13.))
                                        .text_color(t.text_secondary),
                                )
                                .managed_tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(if left_out {
                                        "Replace this line"
                                    } else {
                                        "Leave this line"
                                    })
                                    .build(window, cx)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_line(file_ix, line, cx);
                                })),
                        )
                    })
                    .into_any_element()
            }
            Item::More(file_ix) => {
                let file = &self.results[file_ix];
                let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let more = file.hits.len() - SHOWN_HITS.min(file.hits.len());
                h_flex()
                    .id(("search-more", ix))
                    .control(accesskit::Role::Button, format!("{more} more in {name}"), &t)
                    .w_full()
                    .h(px(20.))
                    .pl(px(46.))
                    .pr(px(8.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(t.blue)
                    .child(format!("{more} more in {name}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.unfolded_all.insert(file_ix);
                        this.rebuild(cx);
                    }))
                    .into_any_element()
            }
            Item::Place(place_ix) => {
                let Some(place) = self.places.as_ref().and_then(|places| places.get(place_ix)) else {
                    return div().into_any_element();
                };
                let (file_ix, hit_ix) = (place.file, place.hit);
                let Some((file, hit)) = self.results.get(file_ix).and_then(|file| Some((file, file.hits.get(hit_ix)?))) else {
                    return div().into_any_element();
                };
                let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                v_flex()
                    .id(("search-place", ix))
                    .control(accesskit::Role::Button, format!("{name}: {}", place.why), &t)
                    .w_full()
                    .gap(px(3.))
                    .py(px(6.))
                    .px(px(10.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .cursor_pointer()
                    .when(hovered || self.selected == Some((file_ix, hit_ix)), |this| this.bg(t.surface_subtle))
                    .on_hover(self.hover_listener(ix, cx))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_hit(file_ix, hit_ix, window, cx)))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(file_icon(&file.path, t.text_muted, &t).size(px(14.)).flex_none())
                            .child(div().text_size(px(12.)).text_color(t.text).child(name))
                            .child(
                                div()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .child(format!(":{}", hit.line)),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(hit.preview.trim().to_string()),
                    )
                    .child(div().text_size(px(11.)).line_height(px(15.)).text_color(t.text_muted).child(place.why.clone()))
                    .into_any_element()
            }
        }
    }

    /// The field's option toggle (Aa, W, .*).
    fn option(&self, id: &'static str, label: &'static str, on: bool, tooltip: &'static str, t: &Tokens) -> Stateful<Div> {
        div()
            .id(id)
            .control(accesskit::Role::CheckBox, tooltip, t)
            .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(22.))
            .h(px(20.))
            .rounded(px(4.))
            .cursor_pointer()
            .when(on, |this| this.bg(with_alpha(t.blue, 0x4d)))
            .when(!on, |this| this.hover(|this| this.bg(t.surface_hover)))
            .font_family(t.mono_font.clone())
            .text_size(px(10.5))
            .text_color(if on { t.text } else { t.text_muted })
            .child(label)
            .managed_tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx))
    }

    /// A 28px field: the sidebar's inputs.
    fn field(&self, input: &Entity<InputState>, mono: bool, border: Hsla, focused_width: bool, t: &Tokens) -> Div {
        h_flex()
            .w_full()
            .h(px(28.))
            .pl(px(8.))
            .pr(px(4.))
            .gap(px(4.))
            .rounded(px(6.))
            .bg(t.input_bg)
            .border(px(if focused_width { 1.5 } else { 1. }))
            .border_color(border)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(input)
                        .small()
                        .appearance(false)
                        .px_0()
                        .text_size(px(12.5))
                        .placeholder_color(t.text_faint)
                        .when(mono, |input| input.font_family(t.mono_font.clone())),
                ),
            )
    }

    fn render_query(&self, window: &Window, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let meaning = self.mode == Mode::Meaning;
        let query_focused = self.query.read(cx).focus_handle(cx).is_focused(window);
        let replace_focused = self.replace.read(cx).focus_handle(cx).is_focused(window);
        let query_border = match (&self.pattern_error, query_focused) {
            (Some(_), _) => (t.red, true),
            (None, true) => (t.blue, true),
            (None, false) => (t.border_default, false),
        };
        let can_ai = !meaning && self.matcher.is_some() && !self.results.is_empty() && self.run.as_ref().is_some_and(|run| run.done);
        v_flex()
            .flex_none()
            .gap(px(6.))
            .pt(px(10.))
            .px(px(10.))
            .pb(px(8.))
            .child(
                div()
                    .relative()
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.recent_keys(event, window, cx)))
                    .child(
                        self.field(&self.query, self.options.regex && !meaning, query_border.0, query_border.1, t)
                            .when(meaning, |this| this.child(Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.purple)))
                            .when(!meaning, |this| {
                                this.child(
                                    self.option("search-case", "Aa", self.options.case, "Match case", t)
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_option(|options| &mut options.case, cx))),
                                )
                                .child(
                                    self.option("search-word", "W", self.options.word, "Whole words", t)
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_option(|options| &mut options.word, cx))),
                                )
                                .child(
                                    self.option(
                                        "search-regex",
                                        ".*",
                                        self.options.regex,
                                        "Pattern ($1 puts back what brackets matched)",
                                        t,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_option(|options| &mut options.regex, cx))),
                                )
                            }),
                    ),
            )
            .when_some(self.pattern_error.clone(), |this, error| {
                this.child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.red).child(error))
            })
            .when(!meaning, |this| {
                this.child(
                    self.field(&self.replace, false, if replace_focused { t.blue } else { t.border_default }, replace_focused, t)
                        .child(
                            div()
                                .id("search-replace-ai")
                                .control(accesskit::Role::Button, "Replace with AI", t)
                                .aria_disabled(!can_ai)
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .w(px(22.))
                                .h(px(20.))
                                .rounded(px(4.))
                                .when(can_ai, |this| this.cursor_pointer().hover(|this| this.bg(t.surface_hover)))
                                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(if can_ai { t.purple } else { t.text_faint }))
                                .managed_tooltip(|window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new("Replace with AI").build(window, cx)
                                })
                                .on_click(cx.listener(|this, _, window, cx| this.open_ai(window, cx))),
                        )
                        .child(
                            div()
                                .id("search-replace-preview")
                                .control(accesskit::Role::Button, "Replace preview", t)
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .w(px(22.))
                                .h(px(20.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|this| this.bg(t.surface_hover))
                                .child(Icon::new(IconName::Replace).size(px(13.)).text_color(t.text_secondary))
                                .managed_tooltip(|window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new("Replace preview").build(window, cx)
                                })
                                .on_click(cx.listener(|this, _, window, cx| this.open_preview(window, cx))),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .flex_none()
                            .p(px(2.))
                            .gap(px(2.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .child(mode_button("search-exact", "Exact text", !meaning, t).on_click(cx.listener(|this, _, window, cx| {
                                this.mode = Mode::Exact;
                                this.meaning = None;
                                this.query.update(cx, |query, cx| query.set_placeholder("Search", window, cx));
                                this.search(cx);
                            })))
                            .child(mode_button("search-meaning", "By meaning", meaning, t).on_click(cx.listener(|this, _, window, cx| {
                                this.mode = Mode::Meaning;
                                this.meaning = None;
                                this.close_preview(cx);
                                this.query.update(cx, |query, cx| query.set_placeholder("Describe what you're looking for", window, cx));
                                this.search(cx);
                            }))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("search-filters")
                            .control(accesskit::Role::Button, if self.filters_open { "Hide filters" } else { "Filters" }, t)
                            .aria_expanded(self.filters_open)
                            .flex_none()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .child(if self.filters_open { "Hide filters" } else { "Filters" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filters_open = !this.filters_open;
                                cx.notify();
                            })),
                    ),
            )
            .when(self.filters_open, |this| {
                let labelled = |label: &'static str, input: &Entity<InputState>| {
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .child(div().flex_none().w(px(25.)).text_size(px(11.5)).text_color(t.text_muted).child(label))
                        .child(self.field(input, false, t.border_default, false, t))
                };
                let ignored = self.include_ignored;
                this.child(
                    v_flex()
                        .w_full()
                        .gap(px(5.))
                        .pt(px(6.))
                        .child(labelled("Only", &self.include))
                        .child(labelled("Skip", &self.exclude))
                        .child(
                            h_flex()
                                .id("search-include-ignored")
                                .control(accesskit::Role::CheckBox, "Include ignored files", t)
                                .aria_toggled(if ignored { accesskit::Toggled::True } else { accesskit::Toggled::False })
                                .gap(px(6.))
                                .pt(px(2.))
                                .cursor_pointer()
                                .child(checkbox(ignored, t))
                                .child(div().text_size(px(11.5)).text_color(t.text_secondary).child("Include ignored files"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.include_ignored = !this.include_ignored;
                                    this.search(cx);
                                })),
                        ),
                )
            })
    }

    /// The recent searches under the query field.
    fn render_recent(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.recent_open || self.recent.is_empty() {
            return None;
        }
        let rows = self.recent.iter().enumerate().map(|(ix, recent)| {
            let (text, mono, kind) = match (&recent.replace, recent.kind.as_str()) {
                (Some(with), _) => (format!("{} → {with}", recent.query), false, "replace"),
                (None, "pattern") => (recent.query.clone(), true, "pattern"),
                (None, "meaning") => (recent.query.clone(), false, "meaning"),
                _ => (recent.query.clone(), false, ""),
            };
            h_flex()
                .id(("search-recent", ix))
                .w_full()
                .gap(px(7.))
                .py(px(6.))
                .px(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(self.recent_ix == Some(ix), |this| this.bg(t.surface_active))
                .hover(|this| this.bg(t.surface_hover))
                .child(svg().path("icons/lucide/history.svg").flex_none().size(px(15.)).text_color(t.text_muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .when(mono, |this| this.font_family(t.mono_font.clone()))
                        .child(text),
                )
                .when(!kind.is_empty(), |this| this.child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(kind)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.use_recent(ix, window, cx);
                    }),
                )
        });
        Some(
            deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    v_flex()
                        .id("search-recent-list")
                        .mt(px(4.))
                        .w(px(244.))
                        .p(px(5.))
                        .gap(px(1.))
                        .rounded(px(10.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border_default)
                        .shadow(vec![Tokens::drop_shadow(t, 14., 36., 0xb0)])
                        .occlude()
                        .child(
                            div()
                                .pt(px(8.))
                                .px(px(9.))
                                .pb(px(3.))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text_muted)
                                .child("RECENT"),
                        )
                        .children(rows)
                        .child(
                            div()
                                .id("search-recent-clear")
                                .pt(px(6.))
                                .px(px(8.))
                                .pb(px(4.))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .hover(|this| this.text_color(t.text_secondary))
                                .child("Clear recent searches")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.clear_recent(cx);
                                    }),
                                ),
                        ),
                ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// AI making searches, the count and Collapse, the search's progress
    /// and Stop, or why there is no search.
    fn render_summary(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = |text: String| {
            h_flex()
                .flex_none()
                .w_full()
                .gap(px(6.))
                .py(px(6.))
                .px(px(10.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(div().flex_shrink(1.).min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(text))
                .child(div().flex_1())
        };
        let collapse = |all_folded: bool| {
            div()
                .id("search-collapse-all")
                .flex_none()
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .hover(|this| this.text_color(t.text_secondary))
                .child(if all_folded { "Expand" } else { "Collapse" })
        };
        if self.pattern_error.is_some() {
            return Some(row("No search until the pattern works".into()).child(collapse(false)).into_any_element());
        }
        if matches!(self.meaning, Some(Meaning::Asking { .. })) || self.places_task.is_some() {
            let text = if self.places_task.is_some() { "Picking the places" } else { "Turning it into searches" };
            return Some(
                row(String::new())
                    .child(spinner(13., t.purple))
                    .child(div().flex_shrink(1.).min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(text))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("search-stop-asking")
                            .control(accesskit::Role::Button, "Stop", t)
                            .flex_none()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(t.red)
                            .child("Stop")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.places_task = None;
                                this.stop_asking(cx);
                                this.rebuild(cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        let run = self.run.as_ref()?;
        if !run.done {
            let done = if run.total == 0 { 0. } else { run.searched as f32 / run.total as f32 };
            return Some(
                v_flex()
                    .flex_none()
                    .child(
                        row(format!("Searching · {} of {} files", thousands(run.searched), thousands(run.total)))
                            .child(spinner(13., t.text_secondary))
                            .child(
                                div()
                                    .id("search-stop")
                                    .control(accesskit::Role::Button, "Stop searching", t)
                                    .flex_none()
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(t.red)
                                    .child("Stop")
                                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                            ),
                    )
                    .child(progress_bar(done, 2., false, t))
                    .into_any_element(),
            );
        }
        if self.results.is_empty() {
            return None;
        }
        let files = self.results.len();
        let all_folded = self.folded.len() == files;
        let text = if let Some(places) = &self.places {
            format!("{} {}, best first", places.len(), if places.len() == 1 { "place" } else { "places" })
        } else if self.over {
            format!("{}+ matches", thousands(MAX_MATCHES))
        } else if self.replacing(cx) {
            let (changes, changed_files) = self.will_change();
            format!(
                "{} of {} will change · {changed_files} {}",
                thousands(changes),
                thousands(self.matches()),
                if changed_files == 1 { "file" } else { "files" }
            )
        } else {
            let matches = self.matches();
            format!(
                "{} {} · {files} {}",
                thousands(matches),
                if matches == 1 { "match" } else { "matches" },
                if files == 1 { "file" } else { "files" }
            )
        };
        let searches = match &self.meaning {
            Some(Meaning::Searches(patterns, _)) if self.places.is_none() => Some(patterns.join("  ·  ")),
            _ => None,
        };
        Some(
            v_flex()
                .flex_none()
                .child(row(text).when(self.places.is_none(), |this| {
                    this.child(collapse(all_folded).on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))))
                }))
                .when_some(searches, |this, searches| {
                    this.child(
                        h_flex()
                            .px(px(10.))
                            .pb(px(6.))
                            .gap(px(5.))
                            .child(Icon::new(IconName::Sparkles).size(px(11.)).text_color(t.purple).flex_none())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(10.5))
                                    .text_color(t.text_muted)
                                    .child(searches),
                            ),
                    )
                })
                .into_any_element(),
        )
    }

    /// Nothing found: where it looked, what it skipped, how to widen it.
    fn render_no_matches(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let searched = self.run.as_ref().map_or(0, |run| run.total);
        let project = self.deps.project.read(cx);
        let skipped = if self.include_ignored {
            Vec::new()
        } else {
            let listing: Vec<String> = crate::panes::explorer::read_dir(project.root())
                .into_iter()
                .filter(|entry| entry.is_dir)
                .map(|entry| entry.name.to_string())
                .collect();
            find::skipped_folders(&listing, project.files())
        };
        let only = self.include.read(cx).value().to_string();
        let body = match skipped.as_slice() {
            [] if !only.is_empty() => format!("Nothing in {only} has it."),
            [] => "Nothing in the project has it.".into(),
            [one] => format!("Ignored files were skipped: {one}/."),
            many => {
                let (last, rest) = many.split_last().expect("two or more");
                let rest: Vec<String> = rest.iter().map(|name| format!("{name}/")).collect();
                format!("Ignored files were skipped: {} and {last}/.", rest.join(", "))
            }
        };
        let mut below = Vec::new();
        if !skipped.is_empty() {
            below.push(
                div()
                    .pt(px(4.))
                    .child(state_button(
                        "search-include-ignored-files",
                        None,
                        "Include ignored files",
                        t,
                        cx.listener(|this, _, _, cx| {
                            this.include_ignored = true;
                            this.search(cx);
                        }),
                    ))
                    .into_any_element(),
            );
        }
        below.push(
            ai_button(
                "search-by-meaning",
                "Search by meaning instead",
                t,
                cx.listener(|this, _, window, cx| {
                    this.mode = Mode::Meaning;
                    this.query.update(cx, |query, cx| query.set_placeholder("Describe what you're looking for", window, cx));
                    this.ask_by_meaning(cx);
                }),
            )
            .into_any_element(),
        );
        centred_state(
            Icon::new(IconName::Search).size(px(14.)).text_color(t.text_secondary).into_any_element(),
            format!("No matches in {} files", thousands(searched)),
            body,
            below,
            t,
        )
        .into_any_element()
    }

    /// By meaning: what it does, and its button.
    fn render_meaning(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let ready = !self.query.read(cx).value().trim().is_empty();
        centred_state(
            Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.purple).into_any_element(),
            "Search by meaning",
            "Describe what the code does. AI finds the places it is about, best first. Replace is off here: use Replace with AI.",
            vec![
                ai_button("search-meaning-go", "Find it", t, cx.listener(|this, _, _, cx| this.ask_by_meaning(cx)))
                    .when(!ready, |this| this.opacity(0.5))
                    .into_any_element(),
            ],
            t,
        )
        .into_any_element()
    }

    /// By meaning found nothing: what it searched for.
    fn render_meaning_empty(&self, patterns: &[String], t: &Tokens) -> AnyElement {
        centred_state(
            Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.purple).into_any_element(),
            "Nothing found",
            format!("AI searched for {}. Try describing it in other words.", patterns.join(", ")),
            Vec::new(),
            t,
        )
        .into_any_element()
    }

    /// While AI makes the searches: skeleton result rows.
    fn render_meaning_skeleton(&self, t: &Tokens, cx: &App) -> AnyElement {
        let widths = [120., 170., 150., 90., 160., 130.];
        v_flex()
            .pt(px(4.))
            .children(
                widths
                    .into_iter()
                    .enumerate()
                    .map(|(ix, width)| skeleton_row(("search-skeleton", ix), if ix % 3 == 0 { 6. } else { 30. }, width, 0x14, t, cx)),
            )
            .into_any_element()
    }

    /// "Replace 15 in 3 files", and that one Ctrl Z undoes it.
    fn render_replace_footer(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let (changes, files) = self.will_change();
        let ready = changes > 0 && self.run.as_ref().is_some_and(|run| run.done);
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(8.))
            .pt(px(10.))
            .px(px(10.))
            .pb(px(12.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .id("search-replace-files")
                    .control(accesskit::Role::Button, "Replace in files: preview", t)
                    .aria_disabled(!ready)
                    .w_full()
                    .justify_center()
                    .gap(px(6.))
                    .py(px(5.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(t.primary)
                    .when(!ready, |this| this.opacity(0.5))
                    .when(ready, |this| this.cursor_pointer().hover(|this| this.opacity(0.9)))
                    .child(Icon::new(IconName::Replace).size(px(13.)).text_color(t.on_primary))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_primary).child(format!(
                        "Replace {} in {files} {}",
                        thousands(changes),
                        if files == 1 { "file" } else { "files" }
                    )))
                    .on_click(cx.listener(|this, _, window, cx| this.open_preview(window, cx))),
            )
            .child(div().text_size(px(11.)).text_color(t.text_muted).child("One Ctrl Z undoes all of it, across files."))
    }
}

/// The agent shown on each file: the one working (then changing) there;
/// and the files an agent is changing right now.
fn agent_marks(cx: &mut App) -> (HashMap<PathBuf, Role>, HashMap<PathBuf, Role>) {
    let mut best: HashMap<PathBuf, (bool, bool, Role)> = HashMap::new();
    let mut working = HashMap::new();
    for mark in tasks::file_marks(cx) {
        if mark.working && mark.changed {
            working.insert(mark.path.clone(), mark.role);
        }
        let rank = (mark.working, mark.changed);
        let entry = best.entry(mark.path).or_insert((rank.0, rank.1, mark.role));
        if rank > (entry.0, entry.1) {
            *entry = (rank.0, rank.1, mark.role);
        }
    }
    (best.into_iter().map(|(path, (_, _, role))| (path, role)).collect(), working)
}

/// A segment of the Exact text / By meaning switch.
fn mode_button(id: &'static str, label: &'static str, selected: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .control(accesskit::Role::RadioButton, label, t)
        .aria_toggled(if selected { accesskit::Toggled::True } else { accesskit::Toggled::False })
        .flex_none()
        .py(px(3.))
        .px(px(10.))
        .rounded(px(5.))
        .cursor_pointer()
        .when(selected, |this| this.bg(t.surface_active))
        .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(15.))
                .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(if selected { t.text } else { t.text_secondary })
                .child(label),
        )
}

/// A result line in mono with its matches lit.
fn highlighted(preview: &str, ranges: &[std::ops::Range<usize>], t: &Tokens) -> Div {
    let mut row = line_row(t);
    let mut at = 0;
    for range in ranges {
        if range.start < at || range.end > preview.len() || !preview.is_char_boundary(range.start) || !preview.is_char_boundary(range.end) {
            continue;
        }
        if range.start > at {
            row = row.child(div().flex_none().child(preview[at..range.start].to_string()));
        }
        row = row.child(chip(&preview[range.clone()], with_alpha(t.yellow, 0x38), t.yellow));
        at = range.end;
    }
    if at < preview.len() {
        row = row.child(div().flex_none().child(preview[at..].to_string()));
    }
    row
}

/// A result line as a replace makes it: each match on red, what replaces
/// it on green after it (none on a line left out).
fn replaced_line(preview: &str, ranges: &[std::ops::Range<usize>], new_for: impl Fn(&str) -> Option<String>, t: &Tokens) -> Div {
    let mut row = line_row(t);
    let mut at = 0;
    for range in ranges {
        if range.start < at || range.end > preview.len() || !preview.is_char_boundary(range.start) || !preview.is_char_boundary(range.end) {
            continue;
        }
        if range.start > at {
            row = row.child(div().flex_none().child(preview[at..range.start].to_string()));
        }
        let found = &preview[range.clone()];
        row = row.child(chip(found, with_alpha(t.red, 0x38), t.error_text));
        if let Some(new) = new_for(found) {
            row = row.child(chip(&new, with_alpha(t.green, 0x38), t.added_ink));
        }
        at = range.end;
    }
    if at < preview.len() {
        row = row.child(div().flex_none().child(preview[at..].to_string()));
    }
    row
}

fn line_row(t: &Tokens) -> Div {
    h_flex()
        .flex_shrink(1.)
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.text_secondary)
}

/// A lit piece of a result line.
fn chip(text: &str, fill: Hsla, ink: Hsla) -> Div {
    div().flex_none().px(px(2.)).rounded(px(3.)).bg(fill).text_color(ink).child(text.to_string())
}

/// Where `old` and `new` differ: the start, and the end in each.
fn changed_span(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let mut tail = old[start..].bytes().rev().zip(new[start..].bytes().rev()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(old.len() - tail) || !new.is_char_boundary(new.len() - tail) {
        tail -= 1;
    }
    (start, old.len() - tail, new.len() - tail)
}

impl Render for SearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let query_block = self.render_query(window, &t, cx);
        let recent = self.render_recent(&t, cx);
        let summary = self.render_summary(&t, cx);
        let meaning = self.mode == Mode::Meaning;
        let done_empty = self.run.as_ref().is_some_and(|run| run.done) && self.results.is_empty();
        let body: AnyElement = if let Some(error) = self.error.clone() {
            div()
                .px(px(12.))
                .py(px(10.))
                .flex()
                .gap(px(6.))
                .child(Icon::new(IconName::CircleAlert).size(px(13.)).text_color(t.red))
                .child(div().flex_1().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(error))
                .into_any_element()
        } else if self.pattern_error.is_some() {
            div().into_any_element()
        } else if meaning && matches!(self.meaning, Some(Meaning::Asking { .. })) {
            self.render_meaning_skeleton(&t, cx)
        } else if meaning && self.meaning.is_none() {
            self.render_meaning(&t, cx)
        } else if done_empty {
            match &self.meaning {
                Some(Meaning::Searches(patterns, _)) => self.render_meaning_empty(patterns, &t),
                _ => self.render_no_matches(&t, cx),
            }
        } else {
            list(self.list.clone(), cx.processor(|this, ix: usize, _, cx| this.render_item(ix, cx))).size_full().into_any_element()
        };
        let has_results = !self.results.is_empty();
        let replacing = has_results && self.replacing(cx);
        v_flex()
            .id("dove-search")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &AskAboutResults, window, cx| this.ask_about_results(window, cx)))
            .on_action(cx.listener(|this, _: &UndoReplace, window, cx| this.undo_replace(window, cx)))
            .child(div().relative().child(query_block).children(recent))
            .children(summary)
            .child(div().flex_1().min_h_0().pt(px(2.)).pb(px(6.)).child(body))
            .when(replacing, |this| this.child(self.render_replace_footer(&t, cx)))
            .when(has_results && !replacing, |this| {
                this.child(ask_footer(
                    "search-ask",
                    "Ask AI about these results",
                    crate::palette::keys_for(&AskAboutResults, cx).unwrap_or_default(),
                    &t,
                    cx.listener(|this, _, window, cx| this.ask_about_results(window, cx)),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn the_changed_span_is_what_differs_between_the_texts() {
        assert_eq!(changed_span("let debounce = 1;", "let delay = 1;"), (6, 12, 9));
        assert_eq!(changed_span("same", "same"), (4, 4, 4));
        // Never inside a character.
        let (start, old_end, new_end) = changed_span("aé", "aè");
        assert_eq!((start, old_end, new_end), (1, 3, 3));
    }
}
