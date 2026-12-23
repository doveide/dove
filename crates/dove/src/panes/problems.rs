//! The problems pane, and [`Problems`], the store of every diagnostic it
//! lists (grouped by file) that file panes read their squiggles from.
//!
//! Build, check and test runs ([`super::build`]) fill the store under
//! [`BUILD_ORIGIN`]; a run clears what the previous one reported.

use std::{
    collections::{HashMap, HashSet},
    f32::consts::FRAC_PI_2,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

use dove_build::{Diagnostic, Job, Severity};
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{Diagnostic as EditorDiagnostic, DiagnosticSeverity, Position};
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelEvent, PanelState},
    h_flex,
    input::{EditorState, Input, InputEvent, InputState, RopeExt as _, TextDecoration, TextDecorationCollection},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::Btn,
    panes::{HOVER_EASE, PaneDeps, SELECT_EASE, build, ease, ease_id, file_icon, home_relative, mix},
    theme::{Tokens, tokens, with_alpha},
};

pub const PANEL_NAME: &str = "dove.problems";
/// Where build, check and test runs file their diagnostics.
pub const BUILD_ORIGIN: &str = "build";

/// Overdraw of the problem list, so wrapped rows scrolled in are measured.
const LIST_OVERDRAW: Pixels = px(200.);

/// One diagnostic, with what the pane draws for it. When several tools
/// report the same problem (clangd and the build), they share one, which
/// lists them all.
#[derive(Clone)]
pub struct Problem {
    pub diagnostic: Diagnostic,
    pub message: SharedString,
    /// "13:9  ·  clangd  ·  build".
    pub meta: SharedString,
    /// Every tool that reported it, the one whose report is shown first.
    pub sources: Vec<&'static str>,
    origin: &'static str,
    hash: u64,
    /// The message lowercased, for the search box.
    haystack: String,
    /// The message as reports of one problem are matched by (see [`same_key`]).
    same: String,
}

impl Problem {
    fn new(origin: &'static str, hash: u64, diagnostic: Diagnostic) -> Self {
        let sources = vec![diagnostic.source];
        Self {
            message: diagnostic.message.clone().into(),
            meta: meta(&diagnostic, &sources),
            haystack: diagnostic.message.to_lowercase(),
            same: same_key(&diagnostic.message),
            sources,
            origin,
            hash,
            diagnostic,
        }
    }

    /// Take in another tool's report of the same problem. A language
    /// server's report is the one shown: it is live and has fixes.
    fn absorb(&mut self, other: &Problem) {
        if is_live(other.origin) && !is_live(self.origin) {
            let mut sources = other.sources.clone();
            for &source in &self.sources {
                if !sources.contains(&source) {
                    sources.push(source);
                }
            }
            *self = Problem { sources, ..other.clone() };
        } else {
            for &source in &other.sources {
                if !self.sources.contains(&source) {
                    self.sources.push(source);
                }
            }
        }
        self.meta = meta(&self.diagnostic, &self.sources);
    }
}

/// Whether `origin` is a language server's (they file under `lsp:…`).
fn is_live(origin: &str) -> bool {
    origin.starts_with("lsp:")
}

/// What two tools' messages for one problem have in common: case,
/// trailing punctuation and clangd's " (fix available)" aside.
fn same_key(message: &str) -> String {
    let mut key = message.trim().to_lowercase();
    loop {
        let trimmed = key
            .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | ':' | ';' | '!'))
            .trim_end_matches(" (fix available)")
            .len();
        if trimmed == key.len() {
            return key;
        }
        key.truncate(trimmed);
    }
}

/// The problems of one file (or, with no path, of no file: a failed link,
/// a missing tool).
pub struct FileProblems {
    pub path: Option<PathBuf>,
    key: String,
    pub name: SharedString,
    /// The folder, relative to the project ("src/render").
    pub dir: SharedString,
    /// In line order, one per problem: reports of it by several tools are
    /// merged. Counts, squiggles, F8 and the pane read this.
    pub problems: Vec<Problem>,
    /// Every report, in line order.
    reports: Vec<Problem>,
    /// Changes whenever this file's problems do (never 0).
    revision: u64,
    haystack: String,
}

impl FileProblems {
    /// Rebuild [`FileProblems::problems`] from the reports: those at one
    /// line and column with the same message become one.
    fn merge(&mut self) {
        let mut merged: Vec<Problem> = Vec::with_capacity(self.reports.len());
        // Where the rows at the current line and column start.
        let mut block = 0;
        for report in &self.reports {
            let at = (report.diagnostic.line, report.diagnostic.col);
            if merged.last().is_none_or(|last| (last.diagnostic.line, last.diagnostic.col) != at) {
                block = merged.len();
            }
            match merged[block..].iter_mut().find(|row| row.same == report.same) {
                Some(row) => row.absorb(report),
                None => merged.push(report.clone()),
            }
        }
        self.problems = merged;
    }
}

/// Every diagnostic dove knows of, by file.
#[derive(Default)]
pub struct Problems {
    /// In the order files first reported something, so groups don't jump
    /// around while a build streams in.
    files: Vec<FileProblems>,
    index: HashMap<String, usize>,
    seen: HashSet<u64>,
    errors: usize,
    warnings: usize,
    /// The tools that reported, in order of their first report.
    sources: Vec<&'static str>,
    revision: u64,
}

struct ProblemsStore {
    by_root: HashMap<String, Entity<Problems>>,
    fallback: Entity<Problems>,
}

impl Global for ProblemsStore {}

fn registry_mut(cx: &mut App) -> &mut ProblemsStore {
    if !cx.has_global::<ProblemsStore>() {
        let fallback = cx.new(|_| Problems::default());
        cx.set_global(ProblemsStore { by_root: HashMap::new(), fallback });
    }
    cx.global_mut::<ProblemsStore>()
}

/// The active project's root, when a workspace is open.
fn current_root(cx: &App) -> Option<PathBuf> {
    cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf())
}

/// The problem store for `root` (created on first use), so diagnostics from
/// one project never leak into another after switching projects.
pub fn store_for(root: &Path, cx: &mut App) -> Entity<Problems> {
    let key = path_key(root);
    if let Some(existing) = cx.try_global::<ProblemsStore>().and_then(|stores| stores.by_root.get(&key).cloned()) {
        return existing;
    }
    let entity = cx.new(|_| Problems::default());
    registry_mut(cx).by_root.insert(key, entity.clone());
    entity
}

/// The active project's problem store (or a fallback store when no project is
/// open). Prefer [`store_for`] whenever a project root is in hand.
pub fn store(cx: &mut App) -> Entity<Problems> {
    match current_root(cx) {
        Some(root) => store_for(&root, cx),
        None => registry_mut(cx).fallback.clone(),
    }
}

/// How many errors and warnings `root`'s problem store holds.
pub fn counts_for(root: &Path, cx: &App) -> (usize, usize) {
    let key = path_key(root);
    cx.try_global::<ProblemsStore>().and_then(|stores| stores.by_root.get(&key)).map_or((0, 0), |store| {
        let store = store.read(cx);
        (store.errors(), store.warnings())
    })
}

/// How many errors and warnings the active project's store holds (for the
/// status bar and the bottom panel's Problems tab count).
pub fn counts(cx: &App) -> (usize, usize) {
    match current_root(cx) {
        Some(root) => counts_for(&root, cx),
        None => cx.try_global::<ProblemsStore>().map_or((0, 0), |stores| {
            let store = stores.fallback.read(cx);
            (store.errors(), store.warnings())
        }),
    }
}

/// How files are told apart: as the file system does ([`dove_os::paths::path_key`]).
fn path_key(path: &Path) -> String {
    dove_os::paths::path_key(path).to_string_lossy().into_owned()
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Note => 2,
        Severity::Help => 3,
    }
}

impl Problems {
    pub fn files(&self) -> &[FileProblems] {
        &self.files
    }

    pub fn errors(&self) -> usize {
        self.errors
    }

    pub fn warnings(&self) -> usize {
        self.warnings
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn sources(&self) -> &[&'static str] {
        &self.sources
    }

    /// The problems of `path`.
    pub fn file(&self, path: &Path) -> Option<&FileProblems> {
        self.index.get(&path_key(path)).map(|&ix| &self.files[ix])
    }

    /// A number that changes whenever `path`'s problems do (0: it has none).
    pub fn file_revision(&self, path: &Path) -> u64 {
        self.file(path).map_or(0, |file| file.revision)
    }

    /// Forget everything `origin` reported.
    pub fn clear(&mut self, origin: &'static str, cx: &mut Context<Self>) {
        if self.remove(origin, None) {
            self.files.retain(|file| !file.reports.is_empty());
            self.recount();
            cx.notify();
        }
    }

    /// Replace what `origin` reported for `path` with `diagnostics` (a
    /// language server publishes one file's full set at a time). The file
    /// keeps its place in the list while it still has problems.
    pub fn replace_file(&mut self, origin: &'static str, path: &Path, diagnostics: Vec<Diagnostic>, root: &Path, cx: &mut Context<Self>) {
        if self.replace(origin, path, diagnostics, root) {
            cx.notify();
        }
    }

    /// Add what `origin` reported; `root` is the project folder, for the
    /// folder shown beside each file name. The same problem reported twice
    /// (a header's warning in every file that includes it) is kept once.
    pub fn extend(&mut self, origin: &'static str, diagnostics: impl IntoIterator<Item = Diagnostic>, root: &Path, cx: &mut Context<Self>) {
        if self.add(origin, diagnostics, root) {
            cx.notify();
        }
    }

    /// [`Problems::replace_file`]; true when something changed.
    fn replace(&mut self, origin: &'static str, path: &Path, diagnostics: Vec<Diagnostic>, root: &Path) -> bool {
        let removed = self.remove(origin, Some(&path_key(path)));
        let added = !diagnostics.is_empty() && self.add(origin, diagnostics, root);
        if removed {
            self.files.retain(|file| !file.reports.is_empty());
            self.recount();
        }
        removed || added
    }

    /// [`Problems::extend`]; true when something was added.
    fn add(&mut self, origin: &'static str, diagnostics: impl IntoIterator<Item = Diagnostic>, root: &Path) -> bool {
        self.revision += 1;
        let revision = self.revision;
        let mut touched = HashSet::new();
        for diagnostic in diagnostics {
            let key = diagnostic.path.as_deref().map(path_key).unwrap_or_default();
            let mut hasher = DefaultHasher::new();
            (origin, &key, diagnostic.line, diagnostic.col, diagnostic.severity, &diagnostic.message).hash(&mut hasher);
            let hash = hasher.finish();
            if !self.seen.insert(hash) {
                continue;
            }
            if !self.sources.contains(&diagnostic.source) {
                self.sources.push(diagnostic.source);
            }
            let ix = match self.index.get(&key) {
                Some(&ix) => ix,
                None => {
                    let file = new_file(diagnostic.path.as_deref(), key.clone(), root);
                    self.files.push(file);
                    self.index.insert(key, self.files.len() - 1);
                    self.files.len() - 1
                }
            };
            let report = Problem::new(origin, hash, diagnostic);
            let file = &mut self.files[ix];
            let order = |p: &Problem| (p.diagnostic.line, p.diagnostic.col, severity_rank(p.diagnostic.severity));
            let at = file.reports.partition_point(|p| order(p) <= order(&report));
            file.reports.insert(at, report);
            file.revision = revision;
            touched.insert(ix);
        }
        if touched.is_empty() {
            return false;
        }
        for ix in touched {
            self.files[ix].merge();
        }
        self.recount();
        true
    }

    /// Drop `origin`'s reports (of the file with `key`, or of every file).
    /// Emptied files stay until the caller removes them.
    fn remove(&mut self, origin: &'static str, key: Option<&str>) -> bool {
        self.revision += 1;
        let revision = self.revision;
        let mut changed = false;
        for file in &mut self.files {
            if key.is_some_and(|key| key != file.key) {
                continue;
            }
            let before = file.reports.len();
            file.reports.retain(|report| report.origin != origin);
            if file.reports.len() != before {
                file.revision = revision;
                file.merge();
                changed = true;
            }
        }
        changed
    }

    /// Rebuild the index, counts, sources and seen set. Counts are of the
    /// merged problems; tools keep the order they first reported in.
    fn recount(&mut self) {
        self.index.clear();
        self.seen.clear();
        self.errors = 0;
        self.warnings = 0;
        let mut present: Vec<&'static str> = Vec::new();
        for (ix, file) in self.files.iter().enumerate() {
            self.index.insert(file.key.clone(), ix);
            for report in &file.reports {
                self.seen.insert(report.hash);
                if !present.contains(&report.diagnostic.source) {
                    present.push(report.diagnostic.source);
                }
            }
            for problem in &file.problems {
                match problem.diagnostic.severity {
                    Severity::Error => self.errors += 1,
                    Severity::Warning => self.warnings += 1,
                    Severity::Note | Severity::Help => {}
                }
            }
        }
        self.sources.retain(|source| present.contains(source));
        for source in present {
            if !self.sources.contains(&source) {
                self.sources.push(source);
            }
        }
    }

    /// The problem after (or before) `from` (a file and 1-based line and
    /// column), wrapping around: F8 and Shift+F8. Only problems with a file
    /// and line take part. `from` outside every file starts at the first
    /// (or last).
    pub fn next(&self, from: Option<(&Path, u32, u32)>, forward: bool) -> Option<(PathBuf, u32, u32)> {
        let at = from.and_then(|(path, line, col)| self.index.get(&path_key(path)).map(|&ix| (ix, line, col)));
        let located = self.files.iter().enumerate().filter(|(_, file)| file.path.is_some()).flat_map(|(ix, file)| {
            file.problems
                .iter()
                .filter(|problem| problem.diagnostic.line > 0)
                .map(move |problem| ((ix, problem.diagnostic.line, problem.diagnostic.col), file, problem))
        });
        let pick = |(_, file, problem): (_, &FileProblems, &Problem)| {
            file.path.clone().map(|path| (path, problem.diagnostic.line, problem.diagnostic.col))
        };
        match (at, forward) {
            (Some(at), true) => located.clone().find(|(key, ..)| *key > at).or_else(|| located.clone().next()).and_then(pick),
            (Some(at), false) => located.clone().rfind(|(key, ..)| *key < at).or_else(|| located.clone().last()).and_then(pick),
            (None, true) => located.clone().next().and_then(pick),
            (None, false) => located.clone().last().and_then(pick),
        }
    }
}

fn new_file(path: Option<&Path>, key: String, root: &Path) -> FileProblems {
    let (name, dir) = match path {
        Some(path) => {
            let name: SharedString = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned())
                .into();
            let dir = match path.parent() {
                Some(parent) => match parent.strip_prefix(root) {
                    Ok(relative) => relative.to_string_lossy().replace('\\', "/").into(),
                    Err(_) => home_relative(parent),
                },
                None => SharedString::default(),
            };
            (name, dir)
        }
        None => (SharedString::new_static("No file"), SharedString::default()),
    };
    FileProblems {
        path: path.map(Path::to_path_buf),
        haystack: name.to_lowercase(),
        key,
        name,
        dir,
        problems: Vec::new(),
        reports: Vec::new(),
        revision: 0,
    }
}

/// "13:9  ·  clangd  ·  build", "12  ·  cmake" or "rustc".
fn meta(diagnostic: &Diagnostic, sources: &[&'static str]) -> SharedString {
    let tools = sources.join("  ·  ");
    match (diagnostic.line, diagnostic.col) {
        (0, _) => tools.into(),
        (line, 0) => format!("{line}  ·  {tools}").into(),
        (line, col) => format!("{line}:{col}  ·  {tools}").into(),
    }
}

/// The icon for a severity, in its colour.
pub(crate) fn severity_icon(severity: Severity, t: &Tokens) -> Icon {
    match severity {
        Severity::Error => Icon::new(IconName::CircleX).text_color(t.danger),
        Severity::Warning => Icon::new(IconName::TriangleAlert).text_color(t.warning),
        Severity::Note => Icon::new(IconName::Info).text_color(t.link),
        Severity::Help => Icon::new(IconName::Lightbulb).text_color(t.link),
    }
}

/// A pane header's icon on its tinted tile.
pub(crate) fn tile(icon: IconName, color: Hsla) -> Div {
    div()
        .flex_none()
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(color.opacity(0.133))
        .child(Icon::new(icon).size(px(14.)).text_color(color))
}

/// A file pane's share of the store: squiggles under each problem, nothing
/// else in the code (13675, 16802 draw no line messages or ruler marks; the
/// message is the hover card's).
///
/// Squiggles are drawn twice over: as the editor's diagnostics, which the
/// hover card and quick fix read but are dropped on the first edit, and as a
/// text decoration, which follows edits, so a problem stays marked in the
/// right place while the file is being fixed (until the next build says
/// otherwise).
pub struct EditorProblems {
    store: Entity<Problems>,
    revision: u64,
    squiggles: TextDecorationCollection,
}

impl EditorProblems {
    pub fn new(store: Entity<Problems>, editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let squiggles = editor.update(cx, |editor, cx| editor.create_decorations_collection(Vec::new(), cx));
        Self { store, revision: 0, squiggles }
    }

    /// Show `path`'s problems in `editor` if they changed since last time.
    /// Cheap when nothing did.
    pub fn sync(&mut self, path: &Path, editor: &Entity<EditorState>, cx: &mut App) {
        let revision = self.store.read(cx).file_revision(path);
        if revision == self.revision {
            return;
        }
        self.revision = revision;
        self.apply(path, editor, cx);
    }

    fn apply(&self, path: &Path, editor: &Entity<EditorState>, cx: &mut App) {
        let t = tokens(cx);
        let store = self.store.clone();
        let rope = editor.read(cx).text().clone();
        let lines = rope.lines_len().max(1);
        let mut diagnostics = Vec::new();
        let mut squiggles = Vec::new();
        if let Some(file) = store.read(cx).file(path) {
            diagnostics.reserve(file.problems.len());
            for problem in &file.problems {
                let diagnostic = &problem.diagnostic;
                if diagnostic.line == 0 {
                    continue;
                }
                let row = (diagnostic.line as usize - 1).min(lines - 1);
                let line_start = rope.line_start_offset(row);
                let line_end = rope.line_end_offset(row);
                let start = if diagnostic.col == 0 {
                    // The line's text, without its indent.
                    let indent: usize = rope.slice_line(row).chars().take_while(|c| c.is_whitespace()).map(char::len_utf8).sum();
                    (line_start + indent).min(line_end)
                } else {
                    rope.position_to_offset(&Position::new(row as u32, diagnostic.col - 1))
                };
                let end = diagnostic
                    .end
                    .filter(|_| diagnostic.col > 0)
                    .map(|(line, col)| {
                        rope.position_to_offset(&Position::new((line.max(1) as usize - 1).min(lines - 1) as u32, col.saturating_sub(1)))
                    })
                    .filter(|&end| end > start)
                    .or_else(|| {
                        if diagnostic.col == 0 {
                            return Some(line_end);
                        }
                        rope.word_range(start).map(|word| word.end).filter(|&end| end > start)
                    })
                    .unwrap_or_else(|| (start + 1).min(line_end.max(start)));
                let color = match diagnostic.severity {
                    Severity::Error => t.danger,
                    Severity::Warning => t.warning,
                    Severity::Note | Severity::Help => t.link,
                };
                let severity = match diagnostic.severity {
                    Severity::Error => DiagnosticSeverity::Error,
                    Severity::Warning => DiagnosticSeverity::Warning,
                    Severity::Note => DiagnosticSeverity::Info,
                    Severity::Help => DiagnosticSeverity::Hint,
                };
                let editor_diagnostic =
                    EditorDiagnostic::new(rope.offset_to_position(start)..rope.offset_to_position(end), problem.message.clone())
                        .with_severity(severity)
                        .with_source(SharedString::new_static(diagnostic.source));
                diagnostics.push(match diagnostic.code.clone() {
                    Some(code) => editor_diagnostic.with_code(code),
                    None => editor_diagnostic,
                });
                if end > start {
                    squiggles.push(TextDecoration::new(
                        start..end,
                        HighlightStyle {
                            underline: Some(UnderlineStyle { color: Some(color), thickness: px(1.2), wavy: true }),
                            ..Default::default()
                        },
                    ));
                }
            }
        }
        editor.update(cx, |editor, cx| {
            if let Some(set) = editor.diagnostics_mut() {
                set.clear();
                set.extend(diagnostics);
            }
            cx.notify();
        });
        self.squiggles.set(squiggles, cx);
    }
}

/// What the pane is showing.
#[derive(Clone, Copy, Default)]
struct Filter {
    /// One tool's problems only.
    source: Option<&'static str>,
    hide_errors: bool,
    /// Warnings, notes and help.
    hide_warnings: bool,
}

impl Filter {
    fn shows(&self, problem: &Problem) -> bool {
        let severity_shown = match problem.diagnostic.severity {
            Severity::Error => !self.hide_errors,
            Severity::Warning | Severity::Note | Severity::Help => !self.hide_warnings,
        };
        severity_shown && self.source.is_none_or(|source| problem.sources.contains(&source))
    }
}

enum Row {
    /// A file's header, with how many of its problems are shown.
    File {
        file: usize,
        count: SharedString,
    },
    Problem {
        file: usize,
        problem: usize,
    },
}

pub struct ProblemsPanel {
    deps: PaneDeps,
    store: Entity<Problems>,
    focus_handle: FocusHandle,
    search: Entity<InputState>,
    /// The search box is open.
    searching: bool,
    filter: Filter,
    /// Keys of the files whose problems are folded away.
    collapsed: HashSet<String>,
    rows: Vec<Row>,
    list: ListState,
    hovered: Option<usize>,
    /// The problem last opened: file key, line, column.
    selected: Option<(String, u32, u32)>,
    /// The error and warning counts the header last drew, and their labels.
    count_labels: [(usize, SharedString); 2],
    _store_subscription: Subscription,
    _subscriptions: Vec<Subscription>,
}

impl ProblemsPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let root = deps.project.read(cx).root().to_path_buf();
        let store = store_for(&root, cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search problems…"));
        let store_subscription = cx.observe(&store, |this, _, cx| this.rebuild(cx));
        let project = deps.project.clone();
        let subscriptions = vec![
            cx.subscribe(&project, |this, project, event: &crate::project::ProjectEvent, cx| {
                if matches!(event, crate::project::ProjectEvent::RootChanged) {
                    let root = project.read(cx).root().to_path_buf();
                    let next = store_for(&root, cx);
                    if this.store != next {
                        this.store = next.clone();
                        this._store_subscription = cx.observe(&next, |this, _, cx| this.rebuild(cx));
                        this.collapsed.clear();
                        this.selected = None;
                        this.hovered = None;
                        this.rebuild(cx);
                    }
                }
            }),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.rebuild(cx);
                }
            }),
        ];
        let mut this = Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            search,
            searching: false,
            filter: Filter::default(),
            collapsed: HashSet::new(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, LIST_OVERDRAW),
            hovered: None,
            selected: None,
            count_labels: [(0, "0".into()), (0, "0".into())],
            _store_subscription: store_subscription,
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this
    }

    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = !self.searching;
        if self.searching {
            self.search.update(cx, |search, cx| search.focus(window, cx));
        } else {
            self.search.update(cx, |search, cx| search.set_value("", window, cx));
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let filter = self.filter;
        let store = self.store.read(cx);
        // A source chip whose tool reported nothing this time goes away.
        if let Some(source) = filter.source
            && !store.sources().contains(&source)
        {
            self.filter.source = None;
        }
        let filter = self.filter;
        self.rows.clear();
        for (file_ix, file) in store.files().iter().enumerate() {
            let header = self.rows.len();
            self.rows.push(Row::File { file: file_ix, count: SharedString::default() });
            let name_matches = !query.is_empty() && file.haystack.contains(&query);
            let collapsed = self.collapsed.contains(&file.key);
            let mut shown = 0usize;
            for (problem_ix, problem) in file.problems.iter().enumerate() {
                if !filter.shows(problem) || !(query.is_empty() || name_matches || problem.haystack.contains(&query)) {
                    continue;
                }
                shown += 1;
                if !collapsed {
                    self.rows.push(Row::Problem { file: file_ix, problem: problem_ix });
                }
            }
            if shown == 0 {
                self.rows.truncate(header);
            } else {
                self.rows[header] = Row::File { file: file_ix, count: shown.to_string().into() };
            }
        }
        let top = self.list.logical_scroll_top();
        self.list.reset(self.rows.len());
        if top.item_ix < self.rows.len() {
            self.list.scroll_to(top);
        }
        if self.hovered.is_some_and(|ix| ix >= self.rows.len()) {
            self.hovered = None;
        }
        cx.notify();
    }

    /// Select the first error shown (the first problem when no error is)
    /// and scroll to it, without opening its file: what a failed build
    /// points at.
    pub fn select_first_error(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let problem_at = |row: &Row| match *row {
            Row::Problem { file, problem } => store
                .files()
                .get(file)
                .and_then(|file_problems| file_problems.problems.get(problem).map(|problem| (file_problems, problem))),
            Row::File { .. } => None,
        };
        let first = self
            .rows
            .iter()
            .position(|row| problem_at(row).is_some_and(|(_, problem)| problem.diagnostic.severity == Severity::Error))
            .or_else(|| self.rows.iter().position(|row| problem_at(row).is_some()));
        let Some(ix) = first else {
            return;
        };
        let selected =
            problem_at(&self.rows[ix]).map(|(file, problem)| (file.key.clone(), problem.diagnostic.line, problem.diagnostic.col));
        self.selected = selected;
        self.list.scroll_to_reveal_item(ix);
        cx.notify();
    }

    fn toggle_file(&mut self, file_ix: usize, cx: &mut Context<Self>) {
        let Some(file) = self.store.read(cx).files().get(file_ix) else {
            return;
        };
        let key = file.key.clone();
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        self.rebuild(cx);
    }

    fn open(&mut self, file_ix: usize, problem_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(file) = store.files().get(file_ix) else {
            return;
        };
        let Some(problem) = file.problems.get(problem_ix) else {
            return;
        };
        let (line, col) = (problem.diagnostic.line, problem.diagnostic.col);
        self.selected = Some((file.key.clone(), line, col));
        let path = file.path.clone();
        cx.notify();
        let Some(path) = path else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, col, window, cx));
        });
    }

    fn set_hovered(&mut self, ix: usize, hovered: bool, cx: &mut Context<Self>) {
        let next = if hovered {
            Some(ix)
        } else if self.hovered == Some(ix) {
            None
        } else {
            self.hovered
        };
        if next != self.hovered {
            self.hovered = next;
            cx.notify();
        }
    }

    fn render_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        // What the row's eased states aim at, read before easing (which
        // needs the app mutably).
        let (folded_target, selected) = {
            let store = self.store.read(cx);
            match self.rows.get(ix) {
                Some(Row::File { file, .. }) => (store.files().get(*file).is_some_and(|file| self.collapsed.contains(&file.key)), false),
                Some(Row::Problem { file, problem }) => (
                    false,
                    store
                        .files()
                        .get(*file)
                        .and_then(|file| file.problems.get(*problem).map(|problem| (file, problem)))
                        .is_some_and(|(file, problem)| is_selected(&self.selected, file, problem)),
                ),
                None => return Empty.into_any_element(),
            }
        };
        let hover = ease(ease_id("problems-row-hover", ix as u64), if self.hovered == Some(ix) { 1. } else { 0. }, HOVER_EASE, window, cx);
        let eased = match self.rows[ix] {
            Row::File { file, .. } => {
                ease(ease_id("problems-file-folded", file as u64), if folded_target { 1. } else { 0. }, SELECT_EASE, window, cx)
            }
            Row::Problem { .. } => {
                ease(ease_id("problems-row-selected", ix as u64), if selected { 1. } else { 0. }, SELECT_EASE, window, cx)
            }
        };
        let store = self.store.read(cx);
        let body = match self.rows.get(ix) {
            Some(Row::File { file: file_ix, count }) => {
                let Some(file) = store.files().get(*file_ix) else {
                    return Empty.into_any_element();
                };
                let folded = eased;
                let file_ix = *file_ix;
                let icon = match &file.path {
                    Some(path) => file_icon(path, t.text_muted, &t),
                    None => Icon::new(IconName::Hammer).text_color(t.text_muted),
                };
                h_flex()
                    .id(("problems-file", ix))
                    .h(px(28.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(hover > 0.01, |this| this.bg(t.surface_subtle.opacity(hover)))
                    .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted).rotate(radians(-FRAC_PI_2 * folded)))
                    .child(icon.size(px(14.)).flex_none())
                    .child(
                        div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(file.name.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(file.dir.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .bg(t.surface_active)
                            .text_size(px(10.5))
                            .text_color(t.text_secondary)
                            .child(count.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_file(file_ix, cx)))
            }
            Some(Row::Problem { file: file_ix, problem: problem_ix }) => {
                let (file_ix, problem_ix) = (*file_ix, *problem_ix);
                let Some(file) = store.files().get(file_ix) else {
                    return Empty.into_any_element();
                };
                let Some(problem) = file.problems.get(problem_ix) else {
                    return Empty.into_any_element();
                };
                let picked = eased;
                let tooltip_store = self.store.clone();
                h_flex()
                    .id(("problems-row", ix))
                    .items_start()
                    .pl(px(30.))
                    .pr(px(8.))
                    .py(px(5.))
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(hover > 0.01 && !selected, |this| this.bg(t.surface_subtle.opacity(hover)))
                    .when(picked > 0.01, |this| this.bg(with_alpha(t.blue, 0x24).opacity(picked)))
                    .child(
                        div()
                            .flex_none()
                            .h(px(16.))
                            .flex()
                            .items_center()
                            .child(severity_icon(problem.diagnostic.severity, &t).size(px(14.))),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().text_size(px(12.5)).line_height(px(16.)).text_color(t.text).child(problem.message.clone()))
                            .child(
                                div()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(problem.meta.clone()),
                            ),
                    )
                    .managed_tooltip(move |window, cx| {
                        let text = tooltip_store
                            .read(cx)
                            .files()
                            .get(file_ix)
                            .and_then(|file| file.problems.get(problem_ix))
                            .map(details)
                            .unwrap_or_default();
                        Tooltip::new(text).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.open(file_ix, problem_ix, window, cx)))
            }
            None => return Empty.into_any_element(),
        };
        div()
            .w_full()
            .px(px(8.))
            .pb(px(1.))
            // The row's hover on a box of its own: a problem row's tooltip
            // already holds the row's one hover listener.
            .child(
                div()
                    .id(("problems-hover", ix))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.set_hovered(ix, *hovered, cx)))
                    .child(body),
            )
            .into_any_element()
    }

    /// "All" and a chip per tool that reported.
    fn render_sources(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.store.read(cx).sources().len();
        let current = self.filter.source;
        // The design's `srcs`: 2px × 4px × 8px inside the list's 6px × 8px.
        let mut row = h_flex().flex_none().flex_wrap().gap(px(6.)).px(px(12.)).pt(px(2.)).pb(px(8.));
        for ix in 0..=count {
            // "All" first. Read per chip: easing needs the app mutably.
            let source = match ix {
                0 => None,
                ix => self.store.read(cx).sources().get(ix - 1).copied(),
            };
            let on = ease(ease_id("problems-source", ix as u64), if current == source { 1. } else { 0. }, SELECT_EASE, window, cx);
            let label = SharedString::new_static(source.unwrap_or("All"));
            row = row.child(
                div()
                    .id(("problems-source", ix))
                    .flex_none()
                    // With the 1px border, the design's 3px × 10px padding.
                    .px(px(9.))
                    .py(px(2.))
                    .rounded(px(20.))
                    .border_1()
                    .border_color(t.border_strong.opacity(1. - on))
                    .bg(with_alpha(t.blue, 0x24).opacity(on))
                    .text_size(px(11.5))
                    .text_color(mix(t.text_secondary, t.blue, on))
                    .cursor_pointer()
                    .hover(|style| style.text_color(t.text))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let filter = Filter { source, ..this.filter };
                        this.set_filter(filter, cx);
                    })),
            );
        }
        row
    }

    /// An error or warning count in the header, which hides that severity
    /// when clicked.
    fn render_count(
        &self,
        severity: Severity,
        label: SharedString,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let errors = severity == Severity::Error;
        let shown = ease(ease_id("problems-count", errors as u64), if hidden { 0. } else { 1. }, SELECT_EASE, window, cx);
        let tip: &'static str = match (errors, hidden) {
            (true, false) => "Hide errors",
            (true, true) => "Show errors",
            (false, false) => "Hide warnings and notes",
            (false, true) => "Show warnings and notes",
        };
        h_flex()
            .id(if errors { "problems-errors" } else { "problems-warnings" })
            .gap(px(4.))
            .opacity(0.4 + 0.6 * shown)
            .cursor_pointer()
            .font_weight(FontWeight::NORMAL)
            .text_size(px(12.))
            .text_color(t.text_secondary)
            .child(severity_icon(severity, &t).size(px(12.)))
            .child(label)
            .managed_tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                let mut filter = this.filter;
                if errors {
                    filter.hide_errors = !filter.hide_errors;
                } else {
                    filter.hide_warnings = !filter.hide_warnings;
                }
                this.set_filter(filter, cx);
            }))
    }

    /// The pane's own bar: the error and warning counts (each hides its
    /// kind when clicked) and the search.
    fn render_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        for (slot, count) in self.count_labels.iter_mut().zip([store.errors(), store.warnings()]) {
            if slot.0 != count {
                *slot = (count, count.to_string().into());
            }
        }
        let [(_, errors), (_, warnings)] = self.count_labels.clone();
        let filter = self.filter;
        let searching = self.searching;
        h_flex()
            .flex_none()
            .gap(px(12.))
            .px(px(16.))
            .pt(px(4.))
            .pb(px(6.))
            .child(self.render_count(Severity::Error, errors, filter.hide_errors, window, cx))
            .child(self.render_count(Severity::Warning, warnings, filter.hide_warnings, window, cx))
            .child(div().flex_1())
            .child(
                div()
                    .id("problems-search-toggle")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(searching, |this| this.bg(t.surface_active))
                    .hover(|this| this.bg(t.surface_hover))
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_secondary))
                    .managed_tooltip(|window, cx| Tooltip::new("Search problems").build(window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_search(window, cx))),
            )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let running = build::is_running(cx);
        let (title, detail): (&'static str, &'static str) = if !store.is_empty() {
            ("No matching problems", "Change the filters or the search to see more.")
        } else if running {
            ("No problems so far", "The build is still running.")
        } else {
            ("No problems", "Build, check or test the project to collect them.")
        };
        let root = self.deps.project.read(cx).root().to_path_buf();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(16.))
            .child(Icon::new(IconName::CircleCheck).size(px(22.)).text_color(t.green))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(detail))
            .when(store.is_empty() && !running, |this| {
                this.child(h_flex().gap(px(6.)).pt(px(4.)).children([Job::Build, Job::Check, Job::Test].into_iter().map(|job| {
                    let root = root.clone();
                    Btn::new(job.label(), job.label()).on_click(move |_, _, cx| build::start(job, root.clone(), cx))
                })))
            })
    }
}

/// Whether `problem` of `file` is the one last opened.
fn is_selected(selected: &Option<(String, u32, u32)>, file: &FileProblems, problem: &Problem) -> bool {
    selected.as_ref().is_some_and(|(key, line, col)| *key == file.key && *line == problem.diagnostic.line && *col == problem.diagnostic.col)
}

/// The tooltip of a problem row: its code and tool, then its notes.
fn details(problem: &Problem) -> SharedString {
    let diagnostic = &problem.diagnostic;
    let tools = problem.sources.join(" · ");
    let mut text = match &diagnostic.code {
        Some(code) => format!("{} {code} · {tools}", diagnostic.severity.label()),
        None => format!("{} · {tools}", diagnostic.severity.label()),
    };
    for related in &diagnostic.related {
        text.push('\n');
        text.push_str(related.severity.label());
        text.push_str(": ");
        text.push_str(&related.message);
        if related.line > 0
            && let Some(name) = related.path.as_deref().and_then(Path::file_name)
        {
            text.push_str(&format!(" ({}:{})", name.to_string_lossy(), related.line));
        }
    }
    text.into()
}

impl EventEmitter<PanelEvent> for ProblemsPanel {}

impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProblemsPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ProblemsPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Problems".into())
    }

    /// The bottom panel's tab draws "Problems" and the count itself.
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Problems"
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ProblemsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store_empty = self.store.read(cx).is_empty();
        let query_empty = self.search.read(cx).value().is_empty();
        let show_search = self.searching || !query_empty;
        v_flex()
            .id("dove-problems")
            .track_focus(&self.focus_handle)
            .size_full()
            .pt(px(6.))
            .pb(px(6.))
            .when(show_search, |this| {
                this.child(
                    div().flex_none().px(px(8.)).pb(px(2.)).child(
                        h_flex()
                            .h(px(32.))
                            .px(px(8.))
                            .gap(px(8.))
                            .rounded(px(9.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(t.border_subtle)
                            .child(Icon::new(IconName::Search).small().text_color(t.text_muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.search).small().appearance(false).cleanable(true).px_0().text_size(t.row_size)),
                            ),
                    ),
                )
            })
            .child(self.render_bar(window, cx))
            .when(!store_empty, |this| this.child(self.render_sources(window, cx)))
            .map(|this| {
                if self.rows.is_empty() {
                    this.child(div().flex_1().min_h_0().child(self.render_empty(cx)))
                } else {
                    this.child(
                        list(self.list.clone(), cx.processor(|this, ix: usize, window, cx| this.render_row(ix, window, cx)))
                            .flex_1()
                            .min_h_0()
                            .w_full(),
                    )
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    fn report(line: u32, col: u32, severity: Severity, message: &str, source: &'static str) -> Diagnostic {
        Diagnostic {
            path: Some(PathBuf::from("/kestrel/src/render/queue.cpp")),
            line,
            col,
            end: None,
            severity,
            code: None,
            message: message.into(),
            source,
            related: Vec::new(),
        }
    }

    #[test]
    fn one_problem_reported_by_two_tools_is_one_row() {
        let root = Path::new("/kestrel");
        let path = Path::new("/kestrel/src/render/queue.cpp");
        let mut store = Problems::default();
        store.add(
            BUILD_ORIGIN,
            [
                report(10, 9, Severity::Error, "use of undeclared identifier 'flush'", "build"),
                report(18, 5, Severity::Warning, "ignoring return value of 'submit'", "build"),
            ],
            root,
        );
        store.replace(
            "lsp:c",
            path,
            vec![
                report(10, 9, Severity::Error, "Use of undeclared identifier 'flush' (fix available)", "clangd"),
                report(18, 5, Severity::Warning, "Ignoring return value of 'submit'.", "clangd"),
                // Another column: another problem.
                report(18, 9, Severity::Error, "use of undeclared identifier 'flush'", "clangd"),
            ],
            root,
        );

        let file = &store.files()[0];
        assert_eq!(file.problems.len(), 3);
        assert_eq!((store.errors(), store.warnings()), (2, 1));
        let first = &file.problems[0];
        // The language server's report is the one shown.
        assert_eq!(&*first.message, "Use of undeclared identifier 'flush' (fix available)");
        assert_eq!(first.sources, ["clangd", "build"]);
        assert_eq!(&*first.meta, "10:9  ·  clangd  ·  build");
        assert_eq!(store.sources(), ["build", "clangd"]);
        // The build chip still shows the merged row.
        let build_only = Filter { source: Some("build"), ..Filter::default() };
        assert_eq!(file.problems.iter().filter(|problem| build_only.shows(problem)).count(), 2);
        // F8 steps through rows, not reports.
        assert_eq!(store.next(Some((path, 10, 9)), true), Some((path.to_path_buf(), 18, 5)));

        // The server takes its reports back: the build's stand alone again.
        store.replace("lsp:c", path, Vec::new(), root);
        let file = &store.files()[0];
        assert_eq!(file.problems.len(), 2);
        assert_eq!(&*file.problems[0].meta, "10:9  ·  build");
        assert_eq!(&*file.problems[0].message, "use of undeclared identifier 'flush'");
        assert_eq!((store.errors(), store.warnings()), (1, 1));
        assert_eq!(store.sources(), ["build"]);
    }

    #[test]
    fn matching_messages() {
        assert_eq!(same_key("Use of undeclared identifier 'x' (fix available)"), "use of undeclared identifier 'x'");
        assert_eq!(same_key("unused variable 'x'.  "), "unused variable 'x'");
        assert_ne!(same_key("unused variable 'x'"), same_key("unused variable 'y'"));
    }

    #[test]
    fn projects_keep_separate_problem_stores() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let rust_root = Path::new("/tmp/feat-rust");
            let ts_root = Path::new("/tmp/feat-ts");
            let rust_file = rust_root.join("crates/calc/src/lib.rs");
            let rust_store = store_for(rust_root, cx);
            let ts_store = store_for(ts_root, cx);
            assert_ne!(rust_store, ts_store);

            let mut diag = report(331, 5, Severity::Error, "mismatched types", "rustc");
            diag.path = Some(rust_file.clone());
            rust_store.update(cx, |problems, cx| problems.replace_file("lsp:rust", &rust_file, vec![diag], rust_root, cx));

            assert_eq!(counts_for(rust_root, cx), (1, 0));
            assert_eq!(counts_for(ts_root, cx), (0, 0));
            assert!(ts_store.read(cx).is_empty(), "other project must not see feat-rust's diagnostics");
        });
    }
}
