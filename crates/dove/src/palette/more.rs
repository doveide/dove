//! What Ctrl K does beyond finding (sheet "Ctrl K · more of what it can
//! do"): `?` lists the first characters that narrow it down, `:` goes to a
//! line (showing it first), `@` lists symbols in this file or the whole
//! project, `#` lists tasks, flows and runs, Tab asks AI and the short
//! answer stays in the box with links to the code, a name that matches
//! nothing says what to try instead, and while the project is still being
//! read the list says how far along it is.

use std::path::{Path, PathBuf};

use dove_flow::{
    BUILTIN_ID, FlowId,
    runs::{RunRecord, RunStore, StartedBy, Status},
};

use crate::pages::flows::data::{DEFAULT_TEAM, DEFAULT_TEAM_SUMMARY, FlowRef};

use super::*;
use crate::theme::with_alpha;
use gpui_kit::component::input::{Rope, RopeExt as _};

/// The first characters that narrow the list, shown as a chip in the box.
pub(super) const PREFIXES: [char; 6] = ['?', '>', '@', ':', '#', '\''];

/// The `?` list: each prefix, what it narrows to, an example.
pub(super) const HELP: [(char, &str, &str); 5] = [
    ('>', "Commands", "> keep"),
    ('@', "Symbols in code", "@ spawn"),
    (':', "Go to a line", ": 88"),
    ('#', "Tasks, flows and runs", "# gutter"),
    ('\'', "Bookmarks", "' main"),
];

/// Runs `#` lists at most.
const RUN_ROWS: usize = 5;

/// Past tasks a bare `#` lists (the latest), so its flows and runs show
/// under them; typing lists every past task that matches.
const RECENT_PAST_ROWS: usize = 3;

/// Where `:` goes: a line (1-based), maybe a column, maybe in another file
/// named before them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LineTarget {
    pub file: Option<String>,
    pub line: u32,
    pub col: Option<u32>,
}

/// What follows `:`: "88", "88:12", "settings.rs:44", "settings.rs:44:3".
pub(super) fn parse_line(text: &str) -> Option<LineTarget> {
    let parts: Vec<&str> = text.trim().split(':').map(str::trim).collect();
    let number = |part: &str| part.parse::<u32>().ok().filter(|n| *n > 0);
    match parts.as_slice() {
        [line] => Some(LineTarget { file: None, line: number(line)?, col: None }),
        [line, col] if number(line).is_some() => Some(LineTarget { file: None, line: number(line)?, col: Some(number(col)?) }),
        [file, line] => Some(LineTarget { file: Some(file.to_string()), line: number(line)?, col: None }),
        [file, line, col] => Some(LineTarget { file: Some(file.to_string()), line: number(line)?, col: Some(number(col)?) }),
        _ => None,
    }
}

/// The `path:line` places an answer names ("gutter.rs:41",
/// "crates/dove/src/settings.rs:44"), in order, each once.
pub(super) fn code_refs(answer: &str) -> Vec<(String, u32)> {
    let mut refs: Vec<(String, u32)> = Vec::new();
    for word in answer.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '`' | ',' | ';' | '[' | ']')) {
        let word = word.trim_end_matches(['.', ':']);
        let Some((path, line)) = word.rsplit_once(':') else { continue };
        let (path, line) = match path.rsplit_once(':') {
            // "file.rs:44:3": the line is the middle number.
            Some((file, middle)) if middle.parse::<u32>().is_ok() => (file, middle),
            _ => (path, line),
        };
        let Ok(line) = line.parse::<u32>() else { continue };
        let named = path.rsplit('/').next().unwrap_or(path);
        if line == 0 || !named.contains('.') || named.starts_with('.') && named.matches('.').count() == 1 {
            continue;
        }
        if !refs.iter().any(|(known, at)| known == path && *at == line) {
            refs.push((path.to_string(), line));
        }
    }
    refs
}

/// How many single-character edits turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(ca != *cb)).min(row[j] + 1).min(above + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

/// The name among `names` that `query` most likely meant: at most two
/// edits away (one for short names), case aside, and not the query itself.
pub(super) fn did_you_mean<'a>(query: &str, names: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let query = query.trim().to_lowercase();
    if query.chars().count() < 3 {
        return None;
    }
    let most = if query.chars().count() < 6 { 1 } else { 2 };
    names
        .into_iter()
        .filter(|name| !name.is_empty() && name.to_lowercase() != query)
        .map(|name| (edit_distance(&query, &name.to_lowercase()), name))
        .filter(|(distance, _)| *distance <= most)
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(b.1)))
        .map(|(_, name)| name.to_string())
}

/// The names a file path offers to "did you mean": its stem and the words
/// of it ("gutter_watcher.rs" → "gutter_watcher", "gutter", "watcher").
pub(super) fn path_names(path: &str) -> Vec<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.split('.').next().unwrap_or(name);
    let mut names = vec![stem];
    names.extend(stem.split(['_', '-']).filter(|part| part.len() > 2 && *part != stem));
    names
}

/// "48,210".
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

/// How a symbol's kind shows as its badge: two letters, and the syntax
/// colour of its kind ("fn" a function's, "st" a type's, "fd" the rest).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Badge {
    Function,
    Type,
    Other,
}

/// The badge of a symbol by its kind's word ([`Symbol::kind_label`]).
pub(super) fn badge(kind: &str) -> (&'static str, Badge) {
    match kind {
        "function" | "method" | "constructor" | "operator" => ("fn", Badge::Function),
        "struct" => ("st", Badge::Type),
        "class" => ("cl", Badge::Type),
        "enum" => ("en", Badge::Type),
        "interface" => ("tr", Badge::Type),
        "type parameter" => ("ty", Badge::Type),
        "field" | "property" => ("fd", Badge::Other),
        "enum member" => ("vr", Badge::Other),
        "constant" => ("ct", Badge::Other),
        "variable" => ("va", Badge::Other),
        "module" | "namespace" | "package" => ("md", Badge::Other),
        _ => ("··", Badge::Other),
    }
}

/// "GutterWatcher · gutter.rs:87": what a symbol is in (the innermost),
/// and where.
pub(super) fn symbol_place(symbol: &Symbol) -> String {
    let file = symbol.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let place = format!("{file}:{}", symbol.line());
    match symbol.container.as_deref().and_then(|container| container.rsplit(" › ").next()) {
        Some(container) => format!("{container} · {place}"),
        None => place,
    }
}

/// A name found where the project's text declares it (`fn refresh`,
/// `struct RefreshQueue`, `def refresh`): what Whole project lists while
/// no language server finds names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Declared {
    pub name: String,
    /// As a symbol's kind reads ("function", "struct").
    pub kind: &'static str,
    pub path: PathBuf,
    /// 1-based.
    pub line: u32,
    /// 1-based, in characters: where the name starts.
    pub column: u32,
}

/// Declarations whose name holds `query`, case aside.
pub(super) fn declaration_plan(query: &str) -> Option<find::SearchPlan> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let keywords = "fn|struct|enum|trait|type|const|static|mod|union|class|def|function|interface|func";
    let pattern = format!(r"\b({keywords})\s+(\w*{}\w*)", regex::escape(query));
    let text = regex::RegexBuilder::new(&pattern).case_insensitive(true).build().ok()?;
    let byte = regex::bytes::RegexBuilder::new(&pattern).case_insensitive(true).unicode(true).build().ok()?;
    let trigrams = crate::project::trigram::TrigramQuery::from_literal(query, false);
    Some(find::SearchPlan::custom(text, byte, trigrams, false))
}

#[cfg(test)]
pub(super) fn declaration_matcher(query: &str) -> Option<regex::Regex> {
    declaration_plan(query).map(|plan| plan.text)
}

/// The kind a declaring keyword gives its name.
fn declared_kind(keyword: &str) -> &'static str {
    match keyword.to_ascii_lowercase().as_str() {
        "struct" | "union" => "struct",
        "enum" => "enum",
        "trait" | "interface" => "interface",
        "class" => "class",
        "type" => "type parameter",
        "const" | "static" => "constant",
        "mod" => "module",
        _ => "function",
    }
}

/// Up to `limit` declarations `plan` (from [`declaration_plan`]) finds in
/// `files`, the project's code before its prose.
pub(super) fn declarations_indexed(
    root: &Path,
    files: &[String],
    plan: &find::SearchPlan,
    trigrams: Option<&crate::project::trigram::TrigramSnapshot>,
    limit: usize,
    cancel: &Arc<AtomicBool>,
) -> Vec<Declared> {
    let mut found = Vec::new();
    find::search_indexed(root, files, &find::Scope::default(), plan, trigrams, cancel, |batch| {
        for file in batch.found.into_iter().filter(|file| !is_prose(&file.relative)) {
            for hit in &file.hits {
                let Some(range) = hit.ranges.first() else { continue };
                let Some(captures) = plan.text.captures(&hit.preview[range.start..]) else { continue };
                let (Some(keyword), Some(name)) = (captures.get(1), captures.get(2)) else { continue };
                let skipped = hit.preview[range.start..range.start + name.start()].chars().count() as u32;
                found.push(Declared {
                    name: name.as_str().to_owned(),
                    kind: declared_kind(keyword.as_str()),
                    path: file.path.clone(),
                    line: hit.line,
                    column: hit.column + skipped,
                });
            }
        }
        found.len() < limit
    });
    found.truncate(limit);
    found
}

#[cfg(test)]
pub(super) fn declarations(root: &Path, files: &[String], re: &regex::Regex, limit: usize, cancel: &Arc<AtomicBool>) -> Vec<Declared> {
    let mut found = Vec::new();
    find::search(root, files, &find::Scope::default(), re, cancel, |batch| {
        for file in batch.found.into_iter().filter(|file| !is_prose(&file.relative)) {
            for hit in &file.hits {
                let Some(range) = hit.ranges.first() else { continue };
                let Some(captures) = re.captures(&hit.preview[range.start..]) else { continue };
                let (Some(keyword), Some(name)) = (captures.get(1), captures.get(2)) else { continue };
                let skipped = hit.preview[range.start..range.start + name.start()].chars().count() as u32;
                found.push(Declared {
                    name: name.as_str().to_owned(),
                    kind: declared_kind(keyword.as_str()),
                    path: file.path.clone(),
                    line: hit.line,
                    column: hit.column + skipped,
                });
            }
        }
        found.len() < limit
    });
    found.truncate(limit);
    found
}

/// A flow, as `#` lists it.
pub(super) struct FlowLine {
    pub at: FlowRef,
    pub name: String,
    /// "used by 4 tasks", else the flow's summary.
    pub detail: String,
}

/// A past run, as `#` lists it.
pub(super) struct RunLine {
    pub flow: FlowId,
    pub id: String,
    /// "Run #21 · reverse crc_update".
    pub label: String,
    /// "failed at Run tests".
    pub detail: String,
    pub status: Status,
    started_at: i64,
}

/// The flows and their runs (latest first), read once per opening, and
/// the project's past tasks (newest first), read after.
pub(super) struct Lists {
    pub flows: Vec<FlowLine>,
    pub runs: Vec<RunLine>,
    pub past: Vec<crate::pages::agents::Past>,
}

/// "used by 4 tasks": the tasks a flow's runs ran in.
fn used_by(tasks: usize) -> Option<String> {
    match tasks {
        0 => None,
        1 => Some("used by 1 task".into()),
        n => Some(format!("used by {n} tasks")),
    }
}

/// How many tasks ran a flow's `records`.
fn tasks_in(records: &[RunRecord]) -> usize {
    records
        .iter()
        .filter(|record| record.head.by == StartedBy::Task)
        .filter_map(|record| record.head.session.as_deref())
        .collect::<HashSet<_>>()
        .len()
}

/// A run's line as it reads after a row's name: "Failed at Run tests" →
/// "failed at Run tests".
fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Read the flows (the Default team, the project's, yours) and the runs of
/// yours; `live` holds the runs going on.
pub(super) fn flows_and_runs(root: Option<&Path>, live: &HashSet<String>) -> Lists {
    let mut lists = Lists { flows: Vec::new(), runs: Vec::new(), past: Vec::new() };
    let dir = dove_agents::native::agent_dir();
    let runs = dir.as_deref().map(RunStore::open);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64);
    let records = |id: &FlowId| runs.as_ref().map(|runs| runs.list(id, now)).unwrap_or_default();
    let builtin = records(&FlowId::new(BUILTIN_ID));
    lists.flows.push(FlowLine {
        at: FlowRef::Builtin,
        name: DEFAULT_TEAM.into(),
        detail: used_by(tasks_in(&builtin)).unwrap_or_else(|| DEFAULT_TEAM_SUMMARY.into()),
    });
    for (path, flow) in root.map(dove_flow::project::list).unwrap_or_default() {
        let Ok(flow) = flow else { continue };
        let detail = used_by(tasks_in(&records(&flow.id))).unwrap_or_else(|| flow.summary.clone());
        lists.flows.push(FlowLine { at: FlowRef::Project(path), name: flow.name, detail });
    }
    let Some(dir) = dir else { return lists };
    for flow in dove_flow::FlowStore::open(&dir).list() {
        if flow.unavailable.is_some() {
            continue;
        }
        let flow_records = records(&flow.id);
        for record in &flow_records {
            let live = live.contains(&record.head.id);
            lists.runs.push(RunLine {
                flow: flow.id.clone(),
                id: record.head.id.clone(),
                label: format!("Run #{} · {}", record.head.number, dove_flow::runs::excerpt(&record.head.asked, 60)),
                detail: lower_first(&record.ended_text(live).0),
                status: record.status(live),
                started_at: record.head.started_at,
            });
        }
        lists.flows.push(FlowLine {
            at: FlowRef::User(flow.id.clone()),
            name: flow.name.clone(),
            detail: used_by(tasks_in(&flow_records)).unwrap_or_else(|| flow.summary.clone()),
        });
    }
    lists.runs.sort_by_key(|run| std::cmp::Reverse(run.started_at));
    lists
}

/// A past task's line after its name: how it ended and on which `day`,
/// "done yesterday", "kept 3 files today".
fn past_detail(outcome: crate::tasks::Outcome, day: chrono::NaiveDate, today: chrono::NaiveDate) -> String {
    let when = match (today - day).num_days() {
        ..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        days @ 2..=6 => format!("{days} days ago"),
        _ => format!("on {}", day.format("%-d %b")),
    };
    format!("{} {when}", lower_first(&outcome.label()))
}

/// The local day of `ms` (Unix milliseconds).
fn day_of(ms: i64, today: chrono::NaiveDate) -> chrono::NaiveDate {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(ms).single().map_or(today, |at| at.date_naive())
}

/// Whether `text` holds `query`'s words, case aside.
fn says(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query.split_whitespace().all(|word| text.contains(&word.to_lowercase()))
}

/// Filter declarative tasks from `tasks.jsonc` / `.dove/tasks.jsonc` matching
/// `query` across label, command, args, and tags.
pub(super) fn filter_declarative_tasks<'a>(tasks: &'a [dove_tasks::TaskDefinition], query: &str) -> Vec<&'a dove_tasks::TaskDefinition> {
    let query = query.trim();
    if query.is_empty() {
        return tasks.iter().collect();
    }
    tasks
        .iter()
        .filter(|task| {
            let mut haystack = format!("{} {}", task.label, task.command);
            for arg in &task.args {
                haystack.push(' ');
                haystack.push_str(arg);
            }
            for tag in &task.tags {
                haystack.push(' ');
                haystack.push_str(tag);
            }
            says(&haystack, query)
        })
        .collect()
}

/// Format a declarative task row for `Ctrl+K` / `#`.
fn declarative_task_row(task: &dove_tasks::TaskDefinition) -> Row {
    let mut detail = if task.args.is_empty() { task.command.clone() } else { format!("{} {}", task.command, task.args.join(" ")) };
    if !task.tags.is_empty() {
        detail.push_str(" \u{b7} ");
        detail.push_str(&task.tags.join(", "));
    }
    let mut row =
        Row::new(Glyph::Icon(IconName::SquareTerminal, 14., Ink::Accent), task.label.clone(), Run::DeclarativeTask(task.label.clone()));
    row.detail = Some(detail.into());
    row.tag = Some(if task.source.is_project() { "project" } else { "user" }.into());
    row
}

/// Matching declarative task rows for `project_root` and `query`, capped at `limit`.
pub(super) fn declarative_task_rows(project_root: Option<&Path>, query: &str, limit: usize) -> Vec<Row> {
    let all = crate::task_runner::tasks_for_project(project_root);
    filter_declarative_tasks(&all, query).into_iter().take(limit).map(declarative_task_row).collect()
}

/// A short answer from AI, kept in the box.
pub(super) struct Answer {
    /// The box's text it answers (typing something else drops it).
    pub query: String,
    pub model: Option<SharedString>,
    /// What it cost ("$0.002", "free"), once it is in.
    pub cost: Option<String>,
    pub text: String,
    pub error: Option<SharedString>,
    pub done: bool,
    pub _task: Task<()>,
}

/// What Tab sends: the question, with the project's name and the lines the
/// text search found for its words, so the answer can point at the code.
fn ask_prompt(question: &str, project: &str, found: &[(String, String)]) -> String {
    let mut prompt = format!("In the project \"{project}\": {question}");
    if !found.is_empty() {
        prompt.push_str("\n\nWhere its words appear:\n");
        for (file, word) in found {
            prompt.push_str(&format!("- {file}: {word}\n"));
        }
    }
    prompt
}

const ASK_SYSTEM: &str = "You answer a developer's quick question about their project in two or three plain sentences. When you name code, write where it is as path:line (for example gutter.rs:41). No headings, no lists, no code fences.";

/// After "Ask AI instead": what Enter will ask.
pub(super) fn asking_list(query: &str) -> Vec<Entry> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut ask = Row::new(Glyph::Icon(IconName::Sparkles, 13., Ink::Ai), format!("Ask AI “{query}”"), Run::AskAi);
    ask.keys = Some("Enter".into());
    vec![Entry::Row(ask)]
}

impl Palette {
    /// What the box's text asks for, `@` as the scope chosen. Words that
    /// name a file, or any words in the file finder, are a name to find.
    pub(super) fn kind(&self, query: &str) -> Kind {
        let files = self.context.as_ref().map_or(&[][..], |context| &context.files[..]);
        match kind_in(query, self.files, files) {
            Kind::FileSymbols if self.whole_project => Kind::ProjectSymbols,
            kind => kind,
        }
    }

    /// `?`: the prefixes, then searching everything.
    pub(super) fn help_list(&self) -> Vec<Entry> {
        let mut entries = vec![Entry::Section("Type first to narrow it down".into())];
        for (prefix, label, example) in HELP {
            let mut row = Row::new(Glyph::Key(prefix.to_string().into()), label, Run::Prefix(Some(prefix)));
            row.keys = Some(example.into());
            entries.push(Entry::Row(row));
        }
        let mut tab = Row::new(Glyph::Key("Tab".into()), "Ask AI instead", Run::AskAi);
        tab.keys = Some("after typing anything".into());
        entries.push(Entry::Row(tab));
        entries.push(Entry::Section("Otherwise".into()));
        entries.push(Entry::Row(Row::new(
            Glyph::Icon(IconName::Search, 14., Ink::Secondary),
            "Files, symbols, tasks, settings and AI, all at once",
            Run::Prefix(None),
        )));
        entries
    }

    /// The file `:` goes to a line in: the one named, else the one in front.
    fn line_file(&self, target: &LineTarget) -> Option<(PathBuf, String)> {
        let context = self.context.as_ref()?;
        match &target.file {
            Some(name) => {
                let hit = fuzzy::rank_scored(name, context.files.iter().map(String::as_str), true, 1).into_iter().next()?;
                let relative = context.files[hit.ix].clone();
                Some((context.root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR)), relative))
            }
            None => {
                let path = context.active.clone()?;
                let relative = relative(&context.root, &path).unwrap_or_else(|| path.to_string_lossy().into_owned());
                Some((path, relative))
            }
        }
    }

    /// `path`'s text as it is now: its open editor's, unsaved edits too,
    /// else the file on disk, read once while the palette is open.
    fn line_text(&self, path: &Path, cx: &App) -> Rope {
        if let Some(deps) = cx.try_global::<crate::panes::PaneDeps>()
            && let Some(workspace) = deps.workspace.upgrade()
            && let Some(panel) = workspace
                .read(cx)
                .file_panels_under(path, cx)
                .into_iter()
                .find(|panel| !panel.read(cx).is_dormant() && dove_os::paths::same_path(panel.read(cx).path(), path))
        {
            return panel.read(cx).editor().read(cx).text().clone();
        }
        let mut disk = self.line_disk.borrow_mut();
        if let Some((at, text)) = disk.as_ref()
            && at == path
        {
            return text.clone();
        }
        let text = Rope::from(std::fs::read_to_string(path).unwrap_or_default().as_str());
        *disk = Some((path.to_path_buf(), text.clone()));
        text
    }

    /// `:`: the line to go to, shown with the lines around it, and how to
    /// name another file or a column.
    pub(super) fn line_list(&self, text: &str, cx: &App) -> Vec<Entry> {
        let Some(target) = parse_line(text) else {
            return vec![Entry::Section("Type a line number".into()), Entry::LineTip];
        };
        let Some((path, relative)) = self.line_file(&target) else {
            return vec![Entry::Section("Open a file first, or name one".into()), Entry::LineTip];
        };
        let name = relative.rsplit('/').next().unwrap_or(&relative).to_string();
        let text = self.line_text(&path, cx);
        let count = line_count(&text);
        let line = target.line.min(count.max(1) as u32);
        let at = line as usize;
        let shown: Vec<(u32, String)> = (at.saturating_sub(1).max(1)..=(at + 1).min(count))
            .map(|n| (n as u32, text.slice_line(n - 1).to_string().trim_end_matches('\r').to_owned()))
            .collect();
        let mut row = Row::new(
            Glyph::Icon(IconName::ArrowRight, 13., Ink::Accent),
            format!("Go to line {line} in {name}"),
            Run::Line(path.clone(), line, target.col.unwrap_or(1)),
        );
        row.detail = Some(format!("of {count}").into());
        vec![Entry::Row(row), Entry::Preview(shown, line, crate::panes::language_for(&path)), Entry::LineTip]
    }

    /// `#`: declarative tasks (`tasks.jsonc`), agent tasks (going on, then past ones),
    /// the flows, then past runs, matching what follows.
    pub(super) fn tasks_list(&self, query: &str, cx: &App) -> Vec<Entry> {
        let mut entries = Vec::new();
        let project_root = self.context.as_ref().map(|context| context.root.as_path()).filter(|root| !root.as_os_str().is_empty());
        let declarative = declarative_task_rows(project_root, query, PREFIX_ROWS);
        if !declarative.is_empty() {
            entries.push(Entry::Section("Run tasks (tasks.jsonc)".into()));
            for row in declarative {
                entries.push(Entry::Row(row));
            }
        }
        let tasks: Vec<TaskSummary> =
            tasks::tasks(cx).into_iter().filter(|task| query.is_empty() || tasks::matches(task, query, cx)).take(PREFIX_ROWS).collect();
        // The past tasks no open task shows, as the board's Done column.
        let store = crate::agents::AgentStore::read_global(cx);
        let past: Vec<&crate::pages::agents::Past> = self
            .lists
            .iter()
            .flat_map(|lists| &lists.past)
            .filter(|past| (query.is_empty() || says(&past.title, query)) && store.session_of_chat(&past.id, cx).is_none())
            .take(if query.is_empty() { RECENT_PAST_ROWS } else { PREFIX_ROWS - tasks.len() })
            .collect();
        if !tasks.is_empty() || !past.is_empty() {
            entries.push(Entry::Section("Tasks".into()));
        }
        for task in &tasks {
            let mut row = Self::task_row(task, task_state(task));
            row.glyph = match task.column {
                Column::Done | Column::ReadyToReview => Glyph::Icon(IconName::Check, 14., Ink::Done),
                _ => Glyph::Icon(IconName::ListChecks, 15., Ink::Secondary),
            };
            // Held until a slot frees, as its card says.
            if crate::ai::queue::waiting_prompt(&task.session, cx).is_some() {
                row.detail = Some("waiting for a free slot".into());
            }
            if let Some(request) = &task.request {
                let role = task.agents.iter().find(|agent| agent.activity.as_ref() == "needs you").map_or(Role::Ai, |agent| agent.role);
                row.detail = Some(format!("needs you · {}", request_label(role, request)).into());
                row.dot = true;
            }
            entries.push(Entry::Row(row));
        }
        let today = chrono::Local::now().date_naive();
        for past in past {
            let mut row = Row::new(Glyph::Icon(IconName::Check, 14., Ink::Done), past.title.clone(), Run::Past(past.id.clone()));
            row.detail = Some(past_detail(past.outcome, day_of(past.updated_at, today), today).into());
            entries.push(Entry::Row(row));
        }
        let Some(lists) = &self.lists else { return entries };
        let flows: Vec<&FlowLine> =
            lists.flows.iter().filter(|flow| query.is_empty() || says(&flow.name, query)).take(PREFIX_ROWS).collect();
        if !flows.is_empty() {
            entries.push(Entry::Section("Flows".into()));
            for flow in flows {
                let mut row = Row::new(Glyph::Icon(IconName::GitFork, 13., Ink::Flow), flow.name.clone(), Run::Flow(flow.at.clone()));
                row.detail = Some(flow.detail.clone().into());
                entries.push(Entry::Row(row));
            }
        }
        let runs: Vec<&RunLine> = lists.runs.iter().filter(|run| query.is_empty() || says(&run.label, query)).take(RUN_ROWS).collect();
        if !runs.is_empty() {
            entries.push(Entry::Section("Runs".into()));
            for run in runs {
                let glyph = match run.status {
                    Status::Failed | Status::Paused => Glyph::Icon(IconName::TriangleAlert, 12., Ink::Bad),
                    Status::Waiting => Glyph::Icon(IconName::CircleAlert, 13., Ink::Needs),
                    Status::Running => Glyph::Icon(IconName::LoaderCircle, 13., Ink::Accent),
                    Status::Finished => Glyph::Icon(IconName::Check, 14., Ink::Done),
                    Status::Stopped => Glyph::Icon(IconName::CircleStop, 13., Ink::Secondary),
                };
                let mut row = Row::new(glyph, run.label.clone(), Run::Record(run.flow.clone(), run.id.clone()));
                row.detail = Some(run.detail.clone().into());
                entries.push(Entry::Row(row));
            }
        }
        entries
    }

    /// A name that found nothing: the closest name, and what to try.
    pub(super) fn nothing_list(&self, query: &str, cx: &App) -> Vec<Entry> {
        let suggestion = self.context.as_ref().and_then(|context| {
            let names =
                context.files.iter().flat_map(|file| path_names(file)).chain(self.symbols.iter().map(|symbol| symbol.name.as_str()));
            let meant = did_you_mean(query, names)?;
            let lower = meant.to_lowercase();
            let matches = context.files.iter().filter(|file| file.to_lowercase().contains(&lower)).count()
                + self.symbols.iter().filter(|symbol| symbol.name.to_lowercase().contains(&lower)).count();
            Some((SharedString::from(meant), matches))
        });
        let mut search = Row::new(
            Glyph::Icon(IconName::Search, 14., Ink::Secondary),
            format!("Search inside files for “{query}”"),
            Run::SearchText(query.to_string()),
        );
        search.keys = keys_for(&actions::FindInFiles, cx);
        let mut ask = Row::new(Glyph::Icon(IconName::Sparkles, 13., Ink::Ai), "Ask AI where something like it lives", Run::AskHere);
        ask.keys = Some("Tab".into());
        vec![
            Entry::Nothing(query.to_string().into(), suggestion),
            Entry::Section("Try instead".into()),
            Entry::Row(search),
            Entry::Row(ask),
            Entry::Row(Row::new(Glyph::Icon(IconName::Plus, 15., Ink::Secondary), format!("Start a task: “{query}”"), Run::Start)),
        ]
    }

    /// Tab: ask AI `question` (else the box's text); the answer streams
    /// into the box.
    pub(super) fn ask_here(&mut self, question: Option<String>, cx: &mut Context<Self>) {
        let query = self.query(cx).trim().to_string();
        if query.is_empty() {
            return;
        }
        let question = question.unwrap_or_else(|| query.clone());
        let project = self.context.as_ref().map(|context| context.project_name.to_string()).unwrap_or_default();
        let root = self.context.as_ref().map(|context| context.root.clone()).unwrap_or_default();
        let found: Vec<(String, String)> = if self.contents_query == query {
            self.contents.iter().filter(|(file, _)| !crate::ai::never_send(Some(&root), &root.join(file))).cloned().collect()
        } else {
            Vec::new()
        };
        let prompt = ask_prompt(&question, &project, &found);
        let (sender, receiver) = smol::channel::unbounded::<Result<(Option<String>, String), String>>();
        let work = cx.background_executor().spawn(async move {
            dove_agents::native::complete_priced(crate::pages::changes::ai::ROLE, ASK_SYSTEM, &prompt, |streamed| {
                let piece = match streamed {
                    dove_agents::native::Streamed::Model(model) => (Some(model.to_string()), String::new()),
                    dove_agents::native::Streamed::Text(text) => (None, text.to_string()),
                };
                sender.try_send(Ok(piece)).is_ok()
            })
        });
        let task = cx.spawn(async move |this, cx| {
            while let Ok(piece) = receiver.recv().await {
                let stop = this
                    .update(cx, |this, cx| {
                        let Some(answer) = this.answer.as_mut() else { return true };
                        match piece {
                            Ok((model, text)) => {
                                if model.is_some() {
                                    answer.model = model.map(SharedString::from);
                                }
                                answer.text.push_str(&text);
                            }
                            Err(error) => answer.error = Some(error.into()),
                        }
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if stop {
                    return;
                }
            }
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(answer) = this.answer.as_mut() {
                    answer.done = true;
                    match result {
                        Ok(priced) => {
                            answer.cost = crate::panes::file::cost_text(&priced.provider, priced.cost);
                            if answer.text.trim().is_empty() {
                                answer.text = priced.text;
                            }
                        }
                        Err(error) => answer.error = Some(format!("{error:#}").into()),
                    }
                }
                cx.notify();
            });
        });
        self.answer = Some(Answer { query, model: None, cost: None, text: String::new(), error: None, done: false, _task: task });
        self.rebuild(cx);
        cx.notify();
    }

    /// Whether the answer in the box answers what it says now.
    pub(super) fn answer_shown(&self, query: &str) -> bool {
        self.answer.as_ref().is_some_and(|answer| answer.query == query.trim())
    }

    /// The answer in the box: "Ask AI", the model, the text, the places it
    /// names, and where to take it.
    pub(super) fn render_answer(&self, answer: &Answer, t: &Tokens) -> AnyElement {
        let refs = code_refs(&answer.text);
        let root = self.context.as_ref().map(|context| context.root.clone()).unwrap_or_default();
        let files: &[String] = self.context.as_ref().map(|context| context.files.as_slice()).unwrap_or_default();
        let this = self.this.clone();
        let link = |id: &'static str, label: &'static str, run: Run| {
            let this = this.clone();
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .py(px(3.))
                .px(px(10.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border_strong)
                .text_size(px(12.))
                .text_color(t.text)
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .control(accesskit::Role::Button, label, t)
                .on_click(move |_, window, cx| {
                    let run = run.clone();
                    let _ = this.update(cx, |palette, cx| palette.run(run, false, window, cx));
                })
                .child(label)
        };
        div()
            .id("ctrl-k-answer")
            .flex()
            .flex_col()
            .flex_none()
            .role(accesskit::Role::Article)
            .aria_label(format!("Ask AI: {}", answer.text))
            .aria_live(accesskit::Live::Polite)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .py(px(8.))
                    .px(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.purple).child("Ask AI"))
                            .child(div().flex_1())
                            .children(answer.model.clone().map(|model| {
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(crate::panes::file::model_and_cost(&model, answer.cost.as_deref()))
                            })),
                    )
                    .child(div().text_size(px(12.5)).line_height(px(19.)).text_color(t.text).child(
                        match (&answer.error, answer.text.is_empty()) {
                            (Some(error), _) => SharedString::from(format!("AI couldn't answer: {error}")),
                            (None, true) => SharedString::new_static("Asking…"),
                            (None, false) => SharedString::from(answer.text.clone()),
                        },
                    ))
                    .when(!refs.is_empty(), |this| {
                        this.child(div().flex().flex_wrap().gap(px(6.)).children(refs.into_iter().enumerate().map(|(ix, (file, line))| {
                            // A short name ("gutter.rs") is the project file it ends.
                            let relative = files
                                .iter()
                                .find(|known| {
                                    known.ends_with(&file)
                                        && (known.len() == file.len() || known[..known.len() - file.len()].ends_with('/'))
                                })
                                .cloned();
                            let path = relative.map(|relative| root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR)));
                            let name = file.rsplit('/').next().unwrap_or(&file).to_string();
                            let palette = self.this.clone();
                            div()
                                .id(("ctrl-k-ref", ix))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .pt(px(1.))
                                .pb(px(1.))
                                .pl(px(5.))
                                .pr(px(6.))
                                .rounded(px(5.))
                                .bg(t.surface_active)
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text)
                                .when_some(path, |this, path| {
                                    this.cursor_pointer()
                                        .hover(|this| this.bg(t.surface_hover))
                                        .control(accesskit::Role::Link, format!("{name}:{line}"), t)
                                        .on_click(move |_, window, cx| {
                                            let run = Run::Line(path.clone(), line, 1);
                                            let _ = palette.update(cx, |palette, cx| palette.run(run, false, window, cx));
                                        })
                                })
                                .child(file_icon(Path::new(&name), t.text_secondary, t).size(px(14.)))
                                .child(SharedString::from(format!("{name}:{line}")))
                        })))
                    }),
            )
            .when(answer.done || answer.error.is_some(), |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pt(px(2.))
                        .pb(px(6.))
                        .px(px(10.))
                        .child(link("ctrl-k-answer-chat", "Continue in chat", Run::Ask))
                        .child(link("ctrl-k-answer-task", "Make it a task", Run::Start))
                        .child(div().flex_1())
                        .child({
                            let again = self.this.clone();
                            div()
                                .id("ctrl-k-answer-again")
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .cursor_pointer()
                                .hover(|this| this.text_color(t.text_secondary))
                                .control(accesskit::Role::Button, "Ask again", t)
                                .on_click(move |_, _, cx| {
                                    let _ = again.update(cx, |palette, cx| palette.ask_here(None, cx));
                                })
                                .child("Ask again")
                        }),
                )
            })
            .into_any_element()
    }

    /// "Still reading the project": files read, of how many (0: not known
    /// yet), while the project's files are being listed.
    pub(super) fn reading(&self, cx: &App) -> Option<(usize, usize)> {
        let project = cx.try_global::<crate::panes::PaneDeps>()?.project.read(cx);
        if !project.is_indexing() {
            return None;
        }
        let (read, total) = project.index_progress();
        Some((read, total.unwrap_or(0)))
    }

    /// While the project is read: the files found so far, then the symbols.
    pub(super) fn found_so_far(&self, query: &str, read: usize, total: usize) -> Vec<Entry> {
        let mut entries = vec![Entry::Reading(read, total), Entry::Section("Found so far".into())];
        if let Some(context) = &self.context {
            let rows = if self.files { PREFIX_ROWS } else { PER_GROUP };
            for hit in
                fuzzy::rank_scored(query, context.files.iter().map(String::as_str), true, rows).into_iter().filter(|hit| hit.score > 0)
            {
                let mut row = self.file_row(&context.files[hit.ix], None);
                row.glyph = Glyph::Icon(IconName::FileText, 13., Ink::Secondary);
                entries.push(Entry::Row(row));
            }
        }
        if self.symbols_query == query {
            for ix in (0..self.symbols.len()).take(PER_GROUP) {
                let mut row = self.symbol_row(ix);
                row.detail = Some(symbol_place(&self.symbols[ix]).into());
                entries.push(Entry::Row(row));
            }
        }
        entries.push(Entry::MoreComing);
        entries
    }

    /// `@`'s row: This file | Whole project, and how many were found.
    pub(super) fn render_scope(&self, found: usize, t: &Tokens) -> AnyElement {
        let option = |id: &'static str, label: &'static str, whole: bool| {
            let selected = self.whole_project == whole;
            let this = self.this.clone();
            div()
                .id(id)
                .py(px(3.))
                .px(px(10.))
                .rounded(px(5.))
                .text_size(px(12.))
                .when(selected, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!selected, |this| this.text_color(t.text_secondary).cursor_pointer().hover(|this| this.text_color(t.text)))
                .control(accesskit::Role::Tab, label, t)
                .aria_selected(selected)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |palette, cx| palette.set_scope(whole, cx));
                })
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pt(px(6.))
            .pb(px(4.))
            .px(px(10.))
            .child(
                div()
                    .id("ctrl-k-scope")
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(7.))
                    .bg(t.surface_subtle)
                    .role(accesskit::Role::TabList)
                    .child(option("ctrl-k-scope-file", "This file", false))
                    .child(option("ctrl-k-scope-project", "Whole project", true)),
            )
            .child(div().flex_1())
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{found} found")))
            .into_any_element()
    }

    /// `@`: This file or the whole project (Tab, or a click, switches).
    pub(super) fn set_scope(&mut self, whole: bool, cx: &mut Context<Self>) {
        if self.whole_project != whole {
            self.whole_project = whole;
            self.symbols.clear();
            self.declared.clear();
            self.symbols_query.clear();
            self.query_changed(cx);
            cx.notify();
        }
    }

    /// `:`'s lines: their numbers, the one it goes to marked.
    pub(super) fn render_preview(lines: &[(u32, String)], at: u32, language: &str, t: &Tokens, cx: &App) -> AnyElement {
        let texts: Vec<String> = lines.iter().map(|(_, text)| text.clone()).collect();
        let highlighted = crate::pages::changes::gitkit::highlighted(&texts, language, cx);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .pt(px(4.))
            .pb(px(6.))
            .children(lines.iter().zip(highlighted).map(|((number, _), (text, highlights))| {
                let here = *number == at;
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(20.))
                    .when(here, |this| this.bg(with_alpha(t.blue, 0x24)))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_end()
                            .w(px(44.))
                            .pr(px(12.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_faint)
                            .child(number.to_string()),
                    )
                    .child(div().flex_none().w(px(3.)).h_full().when(here, |this| this.bg(t.blue)))
                    .child(div().flex_none().w(px(10.)))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.5))
                            .text_color(t.code_text)
                            .child(StyledText::new(text).with_highlights(highlights)),
                    )
            }))
            .into_any_element()
    }

    /// Under `:`'s preview: how to name another file or a column.
    pub(super) fn render_line_tip(t: &Tokens) -> AnyElement {
        let words = |text: &'static str| div().text_size(px(12.)).text_color(t.text_muted).child(text);
        let code = |text: &'static str| div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text_secondary).child(text);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .pt(px(4.))
            .pb(px(6.))
            .px(px(10.))
            .child(words("Another file:"))
            .child(code("settings.rs:44"))
            .child(words("· a column:"))
            .child(code(":88:12"))
            .into_any_element()
    }

    /// "Nothing named debouncee", and the name it likely meant (a click
    /// puts it in the box), with how many match it.
    pub(super) fn render_nothing(&self, query: &SharedString, meant: Option<&(SharedString, usize)>, t: &Tokens) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(4.))
            .pt(px(10.))
            .pb(px(6.))
            .px(px(10.))
            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format!("Nothing named {query}")))
            .when_some(meant.cloned(), |this, (name, matches)| {
                let palette = self.this.clone();
                let label = name.clone();
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child("Did you mean"))
                        .child(
                            div()
                                .id("ctrl-k-meant")
                                .px(px(5.))
                                .rounded(px(4.))
                                .bg(with_alpha(t.blue, 0x29))
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.))
                                .text_color(t.blue)
                                .cursor_pointer()
                                .hover(|this| this.bg(with_alpha(t.blue, 0x3d)))
                                .control(accesskit::Role::Button, format!("Did you mean {name}"), t)
                                .on_click(move |_, window, cx| {
                                    let run = Run::Suggest(name.to_string());
                                    let _ = palette.update(cx, |palette, cx| palette.run(run, false, window, cx));
                                })
                                .child(label),
                        )
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(match matches {
                            1 => "? 1 match".to_string(),
                            n => format!("? {n} matches"),
                        })),
                )
            })
            .into_any_element()
    }

    /// "Still reading the project: 31% of 48,210 files", and its bar.
    pub(super) fn render_reading(read: usize, total: usize, t: &Tokens) -> AnyElement {
        let (words, part) = if total > 0 {
            let part = (read as f32 / total as f32).clamp(0., 1.);
            (format!("Still reading the project: {}% of {} files", (part * 100.) as u32, thousands(total)), part)
        } else {
            (format!("Still reading the project: {} files so far", thousands(read)), 0.)
        };
        div()
            .id("ctrl-k-reading")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pt(px(8.))
            .pb(px(6.))
            .px(px(10.))
            .role(accesskit::Role::ProgressIndicator)
            .aria_label(words.clone())
            .child(crate::kit::spinner(13., t.blue))
            .child(div().text_size(px(12.)).text_color(t.text_secondary).child(words))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .w(px(120.))
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(t.surface_active)
                    .child(div().h_full().w(px(120. * part)).rounded(px(2.)).bg(t.blue)),
            )
            .into_any_element()
    }

    /// Under what was found so far.
    pub(super) fn render_more_coming(t: &Tokens) -> AnyElement {
        div()
            .flex_none()
            .pt(px(4.))
            .pb(px(6.))
            .px(px(10.))
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child("More will appear as Dove reads. You can pick one now.")
            .into_any_element()
    }
}

/// How many lines `text` has, as an editor numbers them: a final line
/// break starts no line of its own.
fn line_count(text: &Rope) -> usize {
    let lines = text.lines_len();
    if text.len() > 0 && text.char_at(text.len() - 1) == Some('\n') { lines - 1 } else { lines }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn colon_reads_a_line_a_column_and_a_file() {
        assert_eq!(parse_line("88"), Some(LineTarget { file: None, line: 88, col: None }));
        assert_eq!(parse_line(" 88:12 "), Some(LineTarget { file: None, line: 88, col: Some(12) }));
        assert_eq!(parse_line("settings.rs:44"), Some(LineTarget { file: Some("settings.rs".into()), line: 44, col: None }));
        assert_eq!(parse_line("settings.rs:44:3"), Some(LineTarget { file: Some("settings.rs".into()), line: 44, col: Some(3) }));
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("0"), None, "lines start at 1");
        assert_eq!(parse_line("abc"), None);
    }

    #[test]
    fn an_answer_links_the_places_it_names() {
        let answer = "GutterWatcher::spawn calls settings.gutter.debounce() (gutter.rs:41), set in settings.rs:44 and settings.rs:70; settings.rs:44 again, src/lib.rs:3:9.";
        assert_eq!(
            code_refs(answer),
            [
                ("gutter.rs".to_string(), 41),
                ("settings.rs".to_string(), 44),
                ("settings.rs".to_string(), 70),
                ("src/lib.rs".to_string(), 3)
            ]
        );
        assert!(code_refs("at 10:30 the build ran; GutterWatcher::spawn").is_empty(), "a time or a path in Rust is no place");
    }

    #[test]
    fn a_typo_finds_the_name_it_meant() {
        let names = ["debounce", "debounce_ms", "gutter", "watcher"];
        assert_eq!(did_you_mean("debouncee", names).as_deref(), Some("debounce"));
        assert_eq!(did_you_mean("guter", names).as_deref(), Some("gutter"));
        assert_eq!(did_you_mean("debounce", names), None, "itself is no suggestion, and debounce_ms is three edits away");
        assert_eq!(did_you_mean("xyzzy", names), None, "too far from anything");
        assert_eq!(did_you_mean("ab", names), None);
        assert_eq!(path_names("crates/dove-git/src/gutter_watcher.rs"), ["gutter_watcher", "gutter", "watcher"]);
    }

    #[test]
    fn counts_read_with_thousands_marked() {
        assert_eq!(thousands(48_210), "48,210");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(0), "0");
    }

    #[test]
    fn a_symbol_shows_its_kind_and_where_it_is() {
        assert_eq!(badge("method"), ("fn", Badge::Function));
        assert_eq!(badge("struct"), ("st", Badge::Type));
        assert_eq!(badge("field"), ("fd", Badge::Other));
        assert_eq!(lower_first("Failed at Run tests"), "failed at Run tests");
        assert_eq!(used_by(0), None);
        assert_eq!(used_by(4).as_deref(), Some("used by 4 tasks"));
        assert!(says("Run #21 · reverse crc_update", "CRC reverse"));
        assert!(!says("Run #21 · reverse crc_update", "gutter"));
    }

    #[test]
    fn a_past_task_says_how_it_ended_and_when() {
        use crate::tasks::Outcome;
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let ago = |days| today - chrono::Days::new(days);
        assert_eq!(past_detail(Outcome::Done, ago(1), today), "done yesterday");
        assert_eq!(past_detail(Outcome::Answered, today, today), "answered today");
        assert_eq!(past_detail(Outcome::Done, ago(3), today), "done 3 days ago");
        assert_eq!(past_detail(Outcome::Done, ago(30), today), "done on 7 Nov");
    }

    #[test]
    fn whole_project_without_a_server_finds_names_where_they_are_declared() {
        let root = std::env::temp_dir().join(format!("dove-ctrl-k-declared-{}", std::process::id()));
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(
            root.join("gutter.rs"),
            "use x::refresh;\nimpl W {\n    pub fn refresh_all(&self) {}\n}\nstruct RefreshQueue;\n// refresh it here\n",
        )
        .unwrap();
        std::fs::write(root.join("docs/notes.md"), "fn refresh in prose\n").unwrap();
        let files: Vec<String> = ["gutter.rs", "docs/notes.md"].map(String::from).into();
        let re = declaration_matcher("refresh").unwrap();
        let found = declarations(&root, &files, &re, 10, &Arc::default());
        let names: Vec<(&str, &str, u32, u32)> =
            found.iter().map(|declared| (declared.name.as_str(), declared.kind, declared.line, declared.column)).collect();
        assert_eq!(names, [("refresh_all", "function", 3, 12), ("RefreshQueue", "struct", 5, 8)]);
        assert!(declaration_matcher("  ").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn go_to_line_counts_the_lines_an_editor_shows() {
        assert_eq!(line_count(&Rope::from("a\nb\n")), 2);
        assert_eq!(line_count(&Rope::from("a\nb")), 2);
        assert_eq!(line_count(&Rope::from("")), 1);
    }

    #[test]
    fn palette_hash_lists_and_filters_declarative_tasks_by_label_command_and_tags() {
        let user_src = dove_tasks::TaskSource::User(PathBuf::from("/cfg/tasks.jsonc"));
        let proj_src = dove_tasks::TaskSource::Project(PathBuf::from("/repo/.dove/tasks.jsonc"));
        let tasks = dove_tasks::merge_tasks(
            &dove_tasks::parse_tasks_jsonc(
                r#"[
                  { "label": "lazygit", "command": "lazygit", "tags": ["git"] },
                  { "label": "test", "command": "cargo", "args": ["test"], "tags": ["rust"] }
                ]"#,
                user_src,
            )
            .tasks,
            &dove_tasks::parse_tasks_jsonc(
                r#"[
                  { "label": "test", "command": "cargo", "args": ["nextest", "run"], "tags": ["rust", "ci"] }
                ]"#,
                proj_src,
            )
            .tasks,
        );

        let all = filter_declarative_tasks(&tasks, "");
        assert_eq!(all.len(), 2);

        let by_tag = filter_declarative_tasks(&tasks, "git");
        assert_eq!(by_tag.len(), 1);
        assert_eq!(by_tag[0].label, "lazygit");

        let by_arg = filter_declarative_tasks(&tasks, "nextest");
        assert_eq!(by_arg.len(), 1);
        assert_eq!(by_arg[0].label, "test");
        assert!(by_arg[0].source.is_project());

        let row = declarative_task_row(by_arg[0]);
        assert_eq!(row.label.as_ref(), "test");
        assert_eq!(row.tag.as_deref(), Some("project"));
        assert!(matches!(row.run, Run::DeclarativeTask(ref s) if s == "test"));
    }
}
