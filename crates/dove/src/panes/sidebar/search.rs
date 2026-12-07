//! The sidebar's Search tab ("Sidebar · Search"): the project's files
//! searched for the query as typed, or ignoring case (Aa), whole words (W)
//! or as a regular expression (.*), off the UI thread, results showing as
//! they are found ("Searching · 1,204 of 12,431 files", with Stop). Results
//! are grouped by file with each line's matches lit; a file shows its first
//! lines and "4 more in gutter.rs". A click opens the file at the match.
//! Replace changes every match (All), a file's or a line's, in open editors
//! as one undo step and on disk for the rest. The search covers the whole
//! project or a folder (the folder menu's Search in folder), narrowed by
//! include and exclude globs under Filters; `.gitignore`d files are left
//! out unless asked for. By meaning turns a description into searches with
//! AI, runs them and lists what they find, most relevant files first.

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
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::component::{h_flex, v_flex};
use regex::Regex;

use super::{
    find::{self, Batch, FileHits, Options, Scope},
    outline::short_dir,
    parts::{ai_button, ask_footer, centred_state, progress_bar, skeleton_row, spinner, state_button, thousands},
};
use crate::{
    chrome::confirm::Confirm,
    kit::{Role, role_icon},
    panes::{
        PaneDeps,
        agents_panel,
        file_icon,
    },
    project::{NoticeLevel, ProjectEvent},
    tasks,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// The Search tab's key context.
const CONTEXT: &str = "DoveSearch";

actions!(search, [
    /// Ask AI about the results (the footer's button).
    AskAboutResults
]);

pub fn register(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-i", AskAboutResults, Some(CONTEXT))]);
}

/// Lines a file shows before "N more in it".
const SHOWN_HITS: usize = 4;
/// How long typing rests before the search starts.
const DEBOUNCE: Duration = Duration::from_millis(200);
/// Results listed for AI at most.
const ASK_HITS: usize = 60;

/// What the results list is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    File(usize),
    Hit(usize, usize),
    More(usize),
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
    /// The folder searched, relative; `None` for the whole project.
    folder: Option<String>,
    results: Vec<FileHits>,
    /// Files folded closed, and files showing all their lines.
    folded: HashSet<usize>,
    unfolded_all: HashSet<usize>,
    items: Vec<Item>,
    list: ListState,
    run: Option<Run>,
    /// Why the query or a glob can't be used.
    error: Option<SharedString>,
    /// The hit opened last.
    selected: Option<(usize, usize)>,
    hovered: Option<usize>,
    /// The regular expression the results are for (to replace with).
    matcher: Option<Regex>,
    debounce: Option<Task<()>>,
    /// By meaning's searches, or AI still making them.
    meaning: Option<Meaning>,
    /// The agent in each file (its role), for result rows' marks.
    marks: HashMap<PathBuf, Role>,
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
        let include = cx.new(|cx| InputState::new(window, cx).placeholder("Files to include: src, *.rs"));
        let exclude = cx.new(|cx| InputState::new(window, cx).placeholder("Files to exclude: tests"));
        let mut subscriptions = vec![
            cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => match this.mode {
                    Mode::Exact => this.search_soon(cx),
                    // A new description: the old searches are for something else.
                    Mode::Meaning => {
                        if this.meaning.take().is_some() {
                            this.search(cx);
                        }
                    }
                },
                InputEvent::PressEnter { .. } => match this.mode {
                    Mode::Exact => this.search(cx),
                    Mode::Meaning => this.ask_by_meaning(cx),
                },
                _ => {}
            }),
            cx.subscribe_in(&replace, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.replace_all(window, cx);
                } else {
                    cx.notify();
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
            cx.subscribe(&deps.project, |this, _, event: &ProjectEvent, cx| match event {
                ProjectEvent::FilesChanged if this.run.as_ref().is_some_and(|run| run.partial_index) => this.search(cx),
                ProjectEvent::RootChanged => {
                    this.folder = None;
                    this.search(cx);
                }
                // Agents' files change without the store saying so: look
                // again on the project's tick, as the tree does.
                ProjectEvent::Tick => this.refresh_marks(cx),
                _ => {}
            }),
        ];
        let store = crate::agents::AgentStore::global(cx);
        subscriptions.push(cx.observe(&store, |this, _, cx| this.refresh_marks(cx)));
        let marks = agent_marks(cx);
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
            folder: None,
            results: Vec::new(),
            folded: HashSet::new(),
            unfolded_all: HashSet::new(),
            items: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            run: None,
            error: None,
            selected: None,
            hovered: None,
            matcher: None,
            debounce: None,
            meaning: None,
            marks,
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

    /// Search only `folder` (absolute; the project folder means all of it).
    pub fn set_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        self.folder = self.deps.project.read(cx).relative(folder).filter(|relative| !relative.is_empty());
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
        self.folded.clear();
        self.unfolded_all.clear();
        self.selected = None;
        self.error = None;
        self.matcher = None;
        let matcher = match self.mode {
            Mode::Meaning => match &self.meaning {
                Some(Meaning::Searches(patterns, _)) => find::any_of(patterns).map(Some),
                _ => Ok(None),
            },
            Mode::Exact => find::matcher(&self.query.read(cx).value(), self.options),
        };
        let matcher = match matcher {
            Ok(Some(matcher)) => matcher,
            Ok(None) => {
                self.rebuild(cx);
                return;
            }
            Err(reason) => {
                self.error = Some(reason.into());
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
        let project = self.deps.project.read(cx);
        let root = project.root().to_path_buf();
        let hidden = if self.include_ignored { None } else { crate::pages::settings::general::hidden(Some(&root)) };
        let scope = Scope { folder: self.folder.clone(), include, exclude, hidden };
        let indexed = (!self.include_ignored).then(|| project.files().clone());
        let partial_index = indexed.is_some() && project.is_indexing();
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = smol::channel::unbounded::<Batch>();
        let work = {
            let cancel = cancel.clone();
            let matcher = matcher.clone();
            cx.background_executor().spawn(async move {
                let files = match indexed {
                    Some(files) => files,
                    None => Arc::new(find::all_files(&root, &cancel)),
                };
                find::search(&root, &files, &scope, &matcher, &cancel, |batch| sender.try_send(batch).is_ok());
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
        if !batch.found.is_empty() {
            self.results.extend(batch.found);
            if let Some(Meaning::Searches(_, ranking)) = &self.meaning {
                // Files move as better ones are found: what was folded or
                // picked by position no longer is.
                find::rank_by_meaning(&mut self.results, ranking);
                self.folded.clear();
                self.unfolded_all.clear();
                self.selected = None;
            }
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

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.items.clear();
        for (file_ix, file) in self.results.iter().enumerate() {
            self.items.push(Item::File(file_ix));
            if self.folded.contains(&file_ix) {
                continue;
            }
            let shown = if self.unfolded_all.contains(&file_ix) { file.hits.len() } else { file.hits.len().min(SHOWN_HITS) };
            self.items.extend((0..shown).map(|hit| Item::Hit(file_ix, hit)));
            if shown < file.hits.len() {
                self.items.push(Item::More(file_ix));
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

    fn open_hit(&mut self, file_ix: usize, hit_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.results.get(file_ix) else {
            return;
        };
        let Some(hit) = file.hits.get(hit_ix) else {
            return;
        };
        self.selected = Some((file_ix, hit_ix));
        let (path, line, column) = (file.path.clone(), hit.line, hit.column);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, column, window, cx));
        });
        cx.notify();
    }

    /// Replace every match in every file found, after asking.
    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.matcher.is_none() || self.results.is_empty() || self.run.as_ref().is_some_and(|run| !run.done) {
            return;
        }
        let (matches, files) = (self.matches(), self.results.len());
        let with = self.replace.read(cx).value().to_string();
        let answer = Confirm::new(format!(
            "Replace {} {} in {} {}?",
            thousands(matches),
            if matches == 1 { "match" } else { "matches" },
            files,
            if files == 1 { "file" } else { "files" }
        ))
        .detail(format!(
            "With \"{with}\". Open files change in their editor, where Undo takes it back; the others are written on disk."
        ))
        .danger("Replace")
        .cancel("Cancel")
        .ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Some(0) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                let paths: Vec<PathBuf> = this.results.iter().map(|file| file.path.clone()).collect();
                let replaced: usize = paths.iter().map(|path| this.replace_in(path, None, window, cx)).sum();
                notify(window, cx, NoticeLevel::Success, format!("Replaced {} in {files} files", thousands(replaced)));
                this.search(cx);
            });
        })
        .detach();
    }

    /// Replace the matches in `path` (only on 1-based `line` when given):
    /// in its editor when it is open, else on disk. How many were replaced.
    fn replace_in(&mut self, path: &Path, line: Option<u32>, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let Some(matcher) = self.matcher.clone() else {
            return 0;
        };
        let with = self.replace.read(cx).value().to_string();
        let expand = self.options.regex;
        let open = self.deps.workspace.upgrade().and_then(|workspace| {
            workspace.read(cx).file_panels_under(path, cx).into_iter().find(|panel| panel.read(cx).path() == path)
        });
        let replace = |text: &str| -> (String, usize) {
            match line {
                None => find::replace_in_text(text, &matcher, &with, expand),
                Some(line) => {
                    let range = line_range(text, line);
                    let (middle, count) = find::replace_in_text(&text[range.clone()], &matcher, &with, expand);
                    (format!("{}{middle}{}", &text[..range.start], &text[range.end..]), count)
                }
            }
        };
        match open {
            Some(panel) => {
                let editor = panel.read(cx).editor().clone();
                let rope = editor.read(cx).text().clone();
                let text = rope.to_string();
                let (new_text, count) = replace(&text);
                if count == 0 {
                    return 0;
                }
                // One edit spanning what changed: one undo step.
                let (start, old_end, new_end) = changed_span(&text, &new_text);
                let edit = lsp::TextEdit::new(
                    lsp::Range::new(rope.offset_to_position(start), rope.offset_to_position(old_end)),
                    new_text[start..new_end].to_string(),
                );
                editor.update(cx, |editor, cx| editor.apply_lsp_edits(&vec![edit], window, cx));
                count
            }
            None => {
                let Some(text) = find::read_text(path) else {
                    return 0;
                };
                let (new_text, count) = replace(&text);
                if count == 0 {
                    return 0;
                }
                if let Err(err) = std::fs::write(path, new_text) {
                    notify(window, cx, NoticeLevel::Error, format!("Couldn't write {}: {err}", path.display()));
                    return 0;
                }
                count
            }
        }
    }

    /// By meaning: AI turns the description into searches (off the UI
    /// thread), then they run as a search does.
    fn ask_by_meaning(&mut self, cx: &mut Context<Self>) {
        let description = self.query.read(cx).value().trim().to_string();
        if description.is_empty() {
            return;
        }
        let project = self.deps.project.read(cx);
        let files: Vec<String> = match &self.folder {
            Some(folder) => project.files().iter().filter(|file| file.starts_with(&format!("{folder}/"))).cloned().collect(),
            None => project.files().to_vec(),
        };
        let prompt = find::meaning_prompt(&description, self.folder.as_deref(), &files);
        let task = cx.spawn(async move |this, cx| {
            let answer = cx
                .background_executor()
                .spawn(async move {
                    dove_agents::native::complete("runner", find::MEANING_SYSTEM, &prompt).map_err(|err| format!("{err:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !matches!(this.meaning, Some(Meaning::Asking { .. })) || this.mode != Mode::Meaning {
                    return;
                }
                let searches = answer.and_then(|answer| find::meaning_patterns(&answer)).and_then(|patterns| {
                    let ranking = patterns.iter().map(|pattern| find::any_of(std::slice::from_ref(pattern))).collect::<Result<Vec<_>, _>>()?;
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

    /// Stop asking AI for searches.
    fn stop_asking(&mut self, cx: &mut Context<Self>) {
        if matches!(self.meaning, Some(Meaning::Asking { .. })) {
            self.meaning = None;
            cx.notify();
        }
    }

    fn refresh_marks(&mut self, cx: &mut Context<Self>) {
        let marks = agent_marks(cx);
        if marks != self.marks {
            self.marks = marks;
            cx.notify();
        }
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
        serde_json::json!({
            "query": self.query.read(cx).value().to_string(),
            "options": { "case": self.options.case, "word": self.options.word, "regex": self.options.regex },
            "folder": self.folder,
            "error": self.error.as_deref(),
            "searching": self.run.as_ref().is_some_and(|run| !run.done),
            "files": self.results.iter().map(|file| serde_json::json!({
                "path": file.relative,
                "matches": file.matches(),
                "lines": file.hits.iter().map(|hit| hit.line).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }

    fn render_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(item) = self.items.get(ix).copied() else {
            return div().into_any_element();
        };
        let hovered = self.hovered == Some(ix);
        let hover = cx.listener(move |this, hovered: &bool, _, cx| {
            let next = if *hovered { Some(ix) } else if this.hovered == Some(ix) { None } else { this.hovered };
            if next != this.hovered {
                this.hovered = next;
                cx.notify();
            }
        });
        match item {
            Item::File(file_ix) => {
                let file = &self.results[file_ix];
                let open = !self.folded.contains(&file_ix);
                let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let mark = self.marks.get(&file.path).copied();
                let path = file.path.clone();
                let can_replace = self.matcher.is_some() && self.run.as_ref().is_some_and(|run| run.done);
                div()
                    .w_full()
                    .pb(px(1.))
                    .child(
                        h_flex()
                            .id(("search-file", ix))
                            .h(px(26.))
                            .pl(px(6.))
                            .pr(px(8.))
                            .gap(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(hovered, |this| this.bg(t.veil(0x0a)))
                            .on_hover(hover)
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
                            .child(file_icon(&file.path, t.text_muted, &t).size(px(14.)).flex_none())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex_shrink(1.)
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(t.text_muted)
                                    .child(short_dir(&file.relative)),
                            )
                            .child(div().flex_1())
                            .when(hovered && can_replace, |this| {
                                this.child(
                                    div()
                                        .id(("search-replace-file", ix))
                                        .flex_none()
                                        .p(px(2.))
                                        .rounded(px(4.))
                                        .hover(|this| this.bg(t.veil(0x14)))
                                        .child(Icon::new(IconName::ReplaceAll).size(px(13.)).text_color(t.text_secondary))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.replace_in(&path, None, window, cx);
                                            this.search(cx);
                                            cx.stop_propagation();
                                        })),
                                )
                            })
                            .when_some(mark, |this, role| {
                                this.child(role_icon(role, if role == Role::Worker { 13. } else { 15. }, &t))
                            })
                            .child(crate::kit::count(file.matches().to_string(), &t).font_weight(FontWeight::NORMAL)),
                    )
                    .into_any_element()
            }
            Item::Hit(file_ix, hit_ix) => {
                let file = &self.results[file_ix];
                let hit = &file.hits[hit_ix];
                let selected = self.selected == Some((file_ix, hit_ix));
                let (path, line) = (file.path.clone(), hit.line);
                let can_replace = self.matcher.is_some() && self.run.as_ref().is_some_and(|run| run.done);
                div()
                    .w_full()
                    .pb(px(1.))
                    .child(
                        h_flex()
                            .id(("search-hit", ix))
                            .h(px(22.))
                            .pl(px(30.))
                            .pr(px(8.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .overflow_hidden()
                            .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
                            .when(!selected && hovered, |this| this.bg(t.veil(0x0a)))
                            .on_hover(hover)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_hit(file_ix, hit_ix, window, cx)))
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .justify_end()
                                    .w(px(30.))
                                    .pr(px(8.))
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.))
                                    .text_color(t.text_faint)
                                    .child(hit.line.to_string()),
                            )
                            .child(highlighted(&hit.preview, &hit.ranges, &t))
                            .when(hovered && can_replace, |this| {
                                this.child(div().flex_1()).child(
                                    div()
                                        .id(("search-replace-line", ix))
                                        .flex_none()
                                        .p(px(2.))
                                        .rounded(px(4.))
                                        .bg(t.panel_bg)
                                        .hover(|this| this.bg(t.veil(0x14)))
                                        .child(Icon::new(IconName::Replace).size(px(13.)).text_color(t.text_secondary))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.replace_in(&path, Some(line), window, cx);
                                            this.search(cx);
                                            cx.stop_propagation();
                                        })),
                                )
                            }),
                    )
                    .into_any_element()
            }
            Item::More(file_ix) => {
                let file = &self.results[file_ix];
                let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let more = file.hits.len() - SHOWN_HITS.min(file.hits.len());
                div()
                    .w_full()
                    .pb(px(1.))
                    .child(
                        div()
                            .id(("search-more", ix))
                            .pt(px(2.))
                            .pb(px(4.))
                            .pl(px(60.))
                            .pr(px(8.))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .child(format!("{more} more in {name}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.unfolded_all.insert(file_ix);
                                this.rebuild(cx);
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    /// The field's option toggle (Aa, W, .*).
    fn option(&self, id: &'static str, label: &'static str, on: bool, tooltip: &'static str, t: &Tokens) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(22.))
            .h(px(20.))
            .rounded(px(4.))
            .cursor_pointer()
            .when(on, |this| this.bg(with_alpha(t.blue, 0x33)))
            .when(!on, |this| this.hover(|this| this.bg(t.veil(0x0d))))
            .font_family(t.mono_font.clone())
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(10.5))
            .text_color(if on { t.blue } else { t.text_muted })
            .child(label)
            .managed_tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx))
    }

    fn render_query(&self, window: &Window, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let focused = self.query.read(cx).focus_handle(cx).is_focused(window);
        let replace_ready = self.matcher.is_some() && !self.results.is_empty() && self.run.as_ref().is_some_and(|run| run.done);
        let meaning = self.mode == Mode::Meaning;
        let folder: SharedString = self.folder.clone().map_or_else(|| "whole project".into(), Into::into);
        let scoped = self.folder.is_some();
        v_flex()
            .flex_none()
            .gap(px(6.))
            .pt(px(4.))
            .px(px(10.))
            .pb(px(8.))
            .child(
                h_flex()
                    .h(px(30.))
                    .pl(px(9.))
                    .pr(px(4.))
                    .gap(px(6.))
                    .rounded(px(7.))
                    .bg(Tokens::drop_shadow(t, 0., 0., 0x40).color)
                    .border_1()
                    .border_color(if focused { with_alpha(t.blue, 0xcc) } else { t.veil(0x14) })
                    .child(Icon::new(if meaning { IconName::Sparkles } else { IconName::Search }).size(px(14.)).text_color(if meaning { t.purple } else { t.text_muted }))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.query).small().appearance(false).px_0().text_size(px(12.5)).placeholder_color(t.text_faint)))
                    .when(!meaning, |this| {
                        this.child(self.option("search-case", "Aa", self.options.case, "Match case", t).on_click(cx.listener(
                            |this, _, _, cx| this.toggle_option(|options| &mut options.case, cx),
                        )))
                        .child(self.option("search-word", "W", self.options.word, "Whole words", t).on_click(cx.listener(
                            |this, _, _, cx| this.toggle_option(|options| &mut options.word, cx),
                        )))
                        .child(self.option("search-regex", ".*", self.options.regex, "Regular expression", t).on_click(
                            cx.listener(|this, _, _, cx| this.toggle_option(|options| &mut options.regex, cx)),
                        ))
                    }),
            )
            .when(!meaning, |this| {
                this.child(
                    h_flex()
                        .h(px(28.))
                        .px(px(9.))
                        .gap(px(6.))
                        .rounded(px(7.))
                        .bg(t.veil(0x0a))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.replace).small().appearance(false).px_0().text_size(px(12.5)).placeholder_color(t.text_faint)))
                        .child(
                            div()
                                .id("search-replace-all")
                                .flex_none()
                                .text_size(px(11.5))
                                // Faint until there is something to put in
                                // (as drawn); an empty replacement still
                                // works, it deletes the matches.
                                .text_color(if replace_ready && !self.replace.read(cx).value().is_empty() { t.text_secondary } else { t.text_faint })
                                .when(replace_ready, |this| this.cursor_pointer().hover(|this| this.text_color(t.text)))
                                .child("All")
                                .on_click(cx.listener(|this, _, window, cx| this.replace_all(window, cx))),
                        ),
                )
            })
            .child(
                h_flex()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(7.))
                    .bg(t.veil(0x0d))
                    .child(mode_button("search-exact", "Exact text", None, !meaning, t).on_click(cx.listener(|this, _, window, cx| {
                        this.mode = Mode::Exact;
                        this.meaning = None;
                        this.query.update(cx, |query, cx| query.set_placeholder("Search", window, cx));
                        this.search(cx);
                    })))
                    .child(mode_button("search-meaning", "By meaning", Some(IconName::Sparkles), meaning, t).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.mode = Mode::Meaning;
                            this.meaning = None;
                            this.query.update(cx, |query, cx| query.set_placeholder("Describe what you're looking for", window, cx));
                            this.search(cx);
                        },
                    ))),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("In"))
                    .child(
                        h_flex()
                            .id("search-scope")
                            .flex_shrink(1.)
                            .min_w_0()
                            .gap(px(4.))
                            .py(px(1.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(t.veil(0x12))
                            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(folder))
                            .when(scoped, |this| {
                                this.cursor_pointer()
                                    .child(Icon::new(IconName::X).size(px(11.)).text_color(t.text_muted))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.folder = None;
                                        this.search(cx);
                                    }))
                            }),
                    )
                    .child(div().flex_1())
                    .when(!meaning, |this| {
                        this.child(
                            div()
                                .id("search-filters")
                                .flex_none()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(t.blue)
                                .child(if self.filters_open { "Hide filters" } else { "Filters" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.filters_open = !this.filters_open;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(self.filters_open && !meaning, |this| {
                let field = |input: &Entity<InputState>| {
                    h_flex()
                        .h(px(26.))
                        .px(px(9.))
                        .rounded(px(7.))
                        .bg(t.veil(0x0a))
                        .child(div().flex_1().min_w_0().child(Input::new(input).small().appearance(false).px_0().text_size(px(12.)).placeholder_color(t.text_faint)))
                };
                let ignored = self.include_ignored;
                this.child(field(&self.include)).child(field(&self.exclude)).child(
                    h_flex()
                        .id("search-include-ignored")
                        .gap(px(6.))
                        .cursor_pointer()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(13.))
                                .rounded(px(3.))
                                .border_1()
                                .border_color(if ignored { t.blue } else { t.veil(0x33) })
                                .when(ignored, |this| this.bg(t.blue).child(Icon::new(IconName::Check).size(px(10.)).text_color(t.chrome_bg))),
                        )
                        .child(div().text_size(px(11.5)).text_color(t.text_secondary).child("Include ignored files"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.include_ignored = !this.include_ignored;
                            this.search(cx);
                        })),
                )
            })
    }

    /// AI making searches, the count and Collapse all, or the search's
    /// progress and Stop.
    fn render_summary(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if matches!(self.meaning, Some(Meaning::Asking { .. })) {
            return Some(
                h_flex()
                    .flex_none()
                    .h(px(27.))
                    .px(px(12.))
                    .gap(px(6.))
                    .child(spinner("search-asking", 13., t.purple, cx))
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child("Turning it into searches"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("search-stop-asking")
                            .flex_none()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(t.red)
                            .child("Stop")
                            .on_click(cx.listener(|this, _, _, cx| this.stop_asking(cx))),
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
                        h_flex()
                            .h(px(27.))
                            .px(px(12.))
                            .gap(px(6.))
                            .child(spinner("search-running", 13., t.text_secondary, cx))
                            .child(
                                div()
                                    .flex_shrink(1.)
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(t.text_secondary)
                                    .child(format!("Searching · {} of {} files", thousands(run.searched), thousands(run.total))),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("search-stop")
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
        let (matches, files) = (self.matches(), self.results.len());
        let all_folded = self.folded.len() == files;
        let searches = match &self.meaning {
            Some(Meaning::Searches(patterns, _)) => Some(patterns.join("  ·  ")),
            _ => None,
        };
        Some(
            v_flex()
                .flex_none()
                .gap(px(3.))
                .py(px(6.))
                .px(px(12.))
                .border_b_1()
                .border_color(t.veil(0x0f))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!(
                            "{} {} in {files} {}",
                            thousands(matches),
                            if matches == 1 { "result" } else { "results" },
                            if files == 1 { "file" } else { "files" }
                        )))
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("search-collapse-all")
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .hover(|this| this.text_color(t.text_secondary))
                                .child(if all_folded { "Expand all" } else { "Collapse all" })
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                        ),
                )
                .when_some(searches, |this, searches| {
                    this.child(
                        h_flex()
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
            let listing: Vec<String> =
                crate::panes::explorer::read_dir(project.root()).into_iter().filter(|entry| entry.is_dir).map(|entry| entry.name.to_string()).collect();
            find::skipped_folders(&listing, project.files())
        };
        let body = match skipped.as_slice() {
            [] => match &self.folder {
                Some(folder) => format!("Nothing in {folder} has it."),
                None => "Nothing in the project has it.".into(),
            },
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
                    .child(state_button("search-include-ignored-files", None, "Include ignored files", t, cx.listener(
                        |this, _, _, cx| {
                            this.include_ignored = true;
                            this.search(cx);
                        },
                    )))
                    .into_any_element(),
            );
        }
        below.push(
            ai_button("search-by-meaning", "Search by meaning instead", t, cx.listener(|this, _, window, cx| {
                this.mode = Mode::Meaning;
                this.query.update(cx, |query, cx| query.set_placeholder("Describe what you're looking for", window, cx));
                this.ask_by_meaning(cx);
            }))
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
            "Describe what the code does. AI turns it into searches and lists what they find, best first.",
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
            .children(widths.into_iter().enumerate().map(|(ix, width)| {
                skeleton_row(("search-skeleton", ix), if ix % 3 == 0 { 6. } else { 30. }, width, 0x14, t, cx)
            }))
            .into_any_element()
    }
}

/// The agent shown on each file: the one working (then changing) there.
fn agent_marks(cx: &mut App) -> HashMap<PathBuf, Role> {
    let mut best: HashMap<PathBuf, (bool, bool, Role)> = HashMap::new();
    for mark in tasks::file_marks(cx) {
        let rank = (mark.working, mark.changed);
        let entry = best.entry(mark.path).or_insert((rank.0, rank.1, mark.role));
        if rank > (entry.0, entry.1) {
            *entry = (rank.0, rank.1, mark.role);
        }
    }
    best.into_iter().map(|(path, (_, _, role))| (path, role)).collect()
}

/// A segment of the Exact text / By meaning switch.
fn mode_button(id: &'static str, label: &'static str, icon: Option<IconName>, selected: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_1()
        .justify_center()
        .gap(px(5.))
        .py(px(3.))
        .px(px(8.))
        .rounded(px(5.))
        .cursor_pointer()
        .when(selected, |this| this.bg(t.veil(0x1a)))
        .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0d))))
        .when_some(icon, |this, icon| this.child(Icon::new(icon).size(px(13.)).text_color(t.purple)))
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
    let mut row = h_flex()
        .flex_shrink(1.)
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.text_secondary);
    let mut at = 0;
    for range in ranges {
        if range.start < at || range.end > preview.len() || !preview.is_char_boundary(range.start) || !preview.is_char_boundary(range.end) {
            continue;
        }
        if range.start > at {
            row = row.child(div().flex_none().child(preview[at..range.start].to_string()));
        }
        row = row.child(
            div()
                .flex_none()
                .px(px(1.))
                .rounded(px(3.))
                .bg(with_alpha(t.yellow, 0x47))
                .text_color(t.text)
                .child(preview[range.clone()].to_string()),
        );
        at = range.end;
    }
    if at < preview.len() {
        row = row.child(div().flex_none().child(preview[at..].to_string()));
    }
    row
}

/// The byte range of 1-based `line` in `text`, without its line break.
fn line_range(text: &str, line: u32) -> std::ops::Range<usize> {
    let mut start = 0;
    for _ in 1..line {
        match text[start..].find('\n') {
            Some(at) => start += at + 1,
            None => return text.len()..text.len(),
        }
    }
    let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    start..end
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
            list(self.list.clone(), cx.processor(|this, ix: usize, _, cx| this.render_item(ix, cx)))
                .size_full()
                .into_any_element()
        };
        let has_results = !self.results.is_empty();
        v_flex()
            .id("dove-search")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &AskAboutResults, window, cx| this.ask_about_results(window, cx)))
            .child(query_block)
            .children(summary)
            .child(div().flex_1().min_h_0().pt(px(4.)).px(px(6.)).pb(px(8.)).child(body))
            .when(has_results, |this| {
                this.child(ask_footer("search-ask", "Ask AI about these results", "Ctrl I", &t, cx.listener(
                    |this, _, window, cx| this.ask_about_results(window, cx),
                )))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn a_line_is_found_by_its_number() {
        let text = "one\ntwo\r\nthree";
        assert_eq!(&text[line_range(text, 1)], "one");
        assert_eq!(&text[line_range(text, 2)], "two\r");
        assert_eq!(&text[line_range(text, 3)], "three");
        assert_eq!(line_range(text, 9), text.len()..text.len());
    }

    #[test]
    fn the_changed_span_is_what_differs_between_the_texts() {
        assert_eq!(changed_span("let debounce = 1;", "let delay = 1;"), (6, 12, 9));
        assert_eq!(changed_span("same", "same"), (4, 4, 4));
        // Never inside a character.
        let (start, old_end, new_end) = changed_span("aé", "aè");
        assert_eq!((start, old_end, new_end), (1, 3, 3));
    }
}
