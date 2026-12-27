//! `lsp`: ask the project's language server instead of guessing with a text search.
//! Definitions, references, hover, symbols, diagnostics, renames and code
//! actions, at positions given as a line and a symbol written on it
//! (models are bad at columns).
//!
//! The servers are dove's own when the tool runs inside dove (see
//! [`backend::install`]), else started by this process. Renames and code
//! actions are written the way `edit` writes: on disk, each file's diff in
//! the result, so the Changes card lists them.

mod backend;
mod text;

use std::{
    collections::HashMap,
    fmt::Write as _,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub use backend::{
    EditCapture, FileDiagnostics, FileReport, Language, LspBackend, OpenDoc, Published, Pushed, Ready, Server, install, installed, root_for,
};
use dove_agent_model::{CardDiagnostic, Diff, LspCard, Place, Reference, RenamedFile, Severity, ToolCard};
use dove_llm::{Json, ToolSpec};
use dove_lsp::lsp_types as lsp;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier, util};
pub(crate) use backend::backend;
use backend::no_server_for;
use dove_os::paths::same_path;
pub(crate) use text::shorten;
use text::{Located, line_of};

const DESCRIPTION: &str = "Ask the project's language server (rust-analyzer, clangd, gopls, typescript-language-server, pyright) \
about code, instead of guessing with `search`. A position is `path` + `line` + the `symbol` written on that line. Ops: \
definition, type_definition, implementations, references, hover (type and docs), symbols (outline of `path`), \
workspace_symbols (`query`), diagnostics (of `path`, or the whole workspace without it), rename (`new_name`, every file \
is edited), code_actions (lists the fixes and refactorings at the position; `apply` one by its number).";

/// How often a wait looks again.
const POLL: Duration = Duration::from_millis(200);
/// rust-analyzer takes a minute or two to load a workspace the first time.
const DEFAULT_TIMEOUT: u64 = 120;
const MAX_TIMEOUT: u64 = 600;
const DEFAULT_LIMIT: usize = 50;
/// References and diagnostics a card lists (its counts are whole).
const CARD_ROWS: usize = 8;
/// The most characters of a hover shown.
const HOVER_MAX: usize = 2500;
/// JSON-RPC's "content modified" and "request cancelled": the server wants
/// the request again.
const RETRY_CODES: [i64; 2] = [-32801, -32800];

pub struct LspTool;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Definition,
    TypeDefinition,
    Implementations,
    References,
    Hover,
    Symbols,
    WorkspaceSymbols,
    Diagnostics,
    Rename,
    CodeActions,
}

impl Op {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "definition" => Self::Definition,
            "type_definition" => Self::TypeDefinition,
            "implementations" | "implementation" => Self::Implementations,
            "references" => Self::References,
            "hover" => Self::Hover,
            "symbols" | "document_symbols" => Self::Symbols,
            "workspace_symbols" => Self::WorkspaceSymbols,
            "diagnostics" => Self::Diagnostics,
            "rename" => Self::Rename,
            "code_actions" | "code_action" => Self::CodeActions,
            _ => return None,
        })
    }
}

/// Whether the call changes files: a rename, or applying a code action.
fn edits(args: &Json) -> bool {
    match util::str_arg(args, "op").and_then(Op::parse) {
        Some(Op::Rename) => true,
        Some(Op::CodeActions) => args.get("apply").is_some_and(|apply| !apply.is_null()),
        _ => false,
    }
}

impl Tool for LspTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "lsp".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["definition", "type_definition", "implementations", "references", "hover", "symbols",
                            "workspace_symbols", "diagnostics", "rename", "code_actions"]
                    },
                    "path": { "type": "string", "description": "The file" },
                    "line": { "type": "integer", "description": "1-based line" },
                    "symbol": { "type": "string", "description": "The name on that line the position is at (lines near it are searched too)" },
                    "occurrence": { "type": "integer", "description": "Which one when the symbol is on the line more than once (1-based)" },
                    "column": { "type": "integer", "description": "1-based column, when there is no symbol to name" },
                    "query": { "type": "string", "description": "workspace_symbols: the name to look for" },
                    "new_name": { "type": "string", "description": "rename: the new name" },
                    "apply": { "type": "string", "description": "code_actions: the number of the action to apply (as listed)" },
                    "limit": { "type": "integer", "description": "Most results listed (default 50)" },
                    "timeout": { "type": "integer", "description": "Seconds to wait for the server to start, load or check (default 120)" }
                },
                "required": ["op"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        let tier = if edits(args) { Tier::Write } else { Tier::Read };
        ToolTier { tier, override_reason: None }
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        if edits(args) { Concurrency::Exclusive } else { Concurrency::Shared }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let Some(op) = util::str_arg(&args, "op").and_then(Op::parse) else {
            return util::err(
                "`op` must be one of definition, type_definition, implementations, references, hover, symbols, \
                 workspace_symbols, diagnostics, rename, code_actions.",
            );
        };
        let mut call = Call::new(&args, cx, backend());
        match call.run(op, &args) {
            Ok(mut output) => {
                if !call.notes.is_empty()
                    && let Some(dove_llm::Content::Text { text, .. }) = output.content.first_mut()
                {
                    *text = format!("{}\n{text}", call.notes.join("\n"));
                }
                output
            }
            Err(message) => util::err(if call.notes.is_empty() { message } else { format!("{}\n{message}", call.notes.join("\n")) }),
        }
    }
}

/// One call's settings and what it notes on the way.
struct Call<'a> {
    cx: &'a ToolCx<'a>,
    backend: &'a dyn LspBackend,
    root: PathBuf,
    started: Instant,
    deadline: Instant,
    timeout: u64,
    limit: usize,
    /// Said before the result: the server still loading, a symbol found on
    /// another line.
    notes: Vec<String>,
    /// What the op found, for its card.
    card: Option<LspCard>,
}

/// A file's text as read for an edit, with its new text.
struct Staged {
    file: util::TextFile,
    text: String,
    edits: usize,
    lines: Vec<u32>,
}

impl<'a> Call<'a> {
    fn new(args: &Json, cx: &'a ToolCx<'a>, backend: &'a dyn LspBackend) -> Self {
        let timeout = util::num_arg(args, "timeout").map_or(DEFAULT_TIMEOUT, |secs| (secs.max(1.0) as u64).min(MAX_TIMEOUT));
        let limit = util::num_arg(args, "limit").map_or(DEFAULT_LIMIT, |limit| (limit.max(1.0) as usize).min(1000));
        let started = Instant::now();
        let root = util::str_arg(args, "path")
            .map(|path| workspace_root(cx.cwd, &util::resolve_path(cx.cwd, path)))
            .unwrap_or_else(|| cx.cwd.to_path_buf());
        let deadline = started + Duration::from_secs(timeout);
        Self { cx, backend, root, started, deadline, timeout, limit, notes: Vec::new(), card: None }
    }

    /// Run `op`; its card (when it draws one) rides on the output.
    fn run(&mut self, op: Op, args: &Json) -> Result<ToolOutput, String> {
        let mut output = self.run_op(op, args)?;
        output.details.card = self.card.take().map(ToolCard::Lsp);
        Ok(output)
    }

    fn run_op(&mut self, op: Op, args: &Json) -> Result<ToolOutput, String> {
        match op {
            Op::WorkspaceSymbols => return self.workspace_symbols(args).map(util::ok),
            Op::Diagnostics if util::str_arg(args, "path").is_none() => return self.workspace_diagnostics().map(util::ok),
            _ => {}
        }
        let path = util::str_arg(args, "path").filter(|path| !path.trim().is_empty()).ok_or("`path` is required for this op.")?;
        let path = util::resolve_path(self.cx.cwd, path);
        if !path.is_file() {
            return Err(format!("File not found: {}", self.display(&path)));
        }
        let doc = self.open(&path)?;
        match op {
            Op::Diagnostics => return self.file_diagnostics(&doc).map(util::ok),
            Op::Symbols => return self.symbols(&doc).map(util::ok),
            _ => {}
        }
        let line = util::num_arg(args, "line").ok_or("`line` is required: the 1-based line the symbol is on.")? as usize;
        let symbol = util::str_arg(args, "symbol");
        let column = util::num_arg(args, "column").map(|column| column.max(1.0) as usize);
        let occurrence = util::num_arg(args, "occurrence").map(|nth| nth.max(1.0) as usize);
        let located = text::locate(&doc.text, line, symbol, column, occurrence)?;
        if let Some(note) = &located.note {
            self.notes.push(note.clone());
        }
        let name = symbol.map(str::to_owned).unwrap_or_else(|| {
            let line = line_of(&doc.text, located.line);
            line[located.start..located.end.max(located.start)].to_owned()
        });
        match op {
            Op::Definition | Op::TypeDefinition | Op::Implementations => self.goto(op, &doc, &located, &name).map(util::ok),
            Op::References => self.references(&doc, &located, &name).map(util::ok),
            Op::Hover => self.hover(&doc, &located, &name).map(util::ok),
            Op::Rename => {
                let new_name = util::str_arg(args, "new_name").map(str::trim).filter(|name| !name.is_empty());
                self.rename(&doc, &located, &name, new_name.ok_or("`new_name` is required for rename.")?)
            }
            Op::CodeActions => {
                let apply = args.get("apply").filter(|apply| !apply.is_null()).map(|apply| match apply {
                    Json::String(text) => text.trim().to_owned(),
                    other => other.to_string(),
                });
                self.code_actions(&doc, &located, apply.as_deref())
            }
            Op::Symbols | Op::WorkspaceSymbols | Op::Diagnostics => unreachable!("handled above"),
        }
    }

    // ------------------------------------------------------------ waiting

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn sleep(&self, duration: Duration) -> Result<(), String> {
        if self.cx.abort.is_aborted() {
            return Err("Cancelled.".into());
        }
        thread::sleep(duration);
        Ok(())
    }

    /// Ask `get` until it is ready, or the timeout passes.
    fn wait<T>(&self, mut get: impl FnMut() -> Result<Ready<T>, String>) -> Result<T, String> {
        loop {
            match get()? {
                Ready::Ready(value) => return Ok(value),
                Ready::Starting(status) if self.expired() => {
                    return Err(format!("{status} (waited {}s). Try again in a moment, or pass a longer `timeout`.", self.timeout));
                }
                Ready::Starting(_) => self.sleep(POLL)?,
            }
        }
    }

    /// Wait for rust-analyzer to load the workspace: until then it answers
    /// from part of it. Past the timeout the call goes on, with a note.
    fn loaded(&mut self, server: &Server) -> Result<(), String> {
        let rust = server.name.contains("rust-analyzer") || server.info.name.contains("rust-analyzer");
        loop {
            let loading = match server.client.quiescent() {
                Some(quiescent) => !quiescent,
                // It says so right after starting; give it a moment to.
                None => rust && self.started.elapsed() < Duration::from_secs(5),
            };
            if !loading {
                return Ok(());
            }
            if self.expired() {
                let work = server.client.progress();
                let doing = if work.is_empty() { String::new() } else { format!(" ({})", work.join(", ")) };
                self.notes.push(format!("{} is still loading the workspace{doing}; results may be incomplete.", server.name));
                return Ok(());
            }
            self.sleep(POLL)?;
        }
    }

    fn open(&mut self, path: &Path) -> Result<OpenDoc, String> {
        let root = self.root.clone();
        let backend = self.backend;
        let doc = self.wait(|| backend.open(path, &root))?;
        let server = doc.server.clone();
        self.loaded(&server)?;
        Ok(doc)
    }

    /// Send request `R` and wait for the answer; asked again when the
    /// server says its state changed under it.
    fn request<R>(&self, server: &Server, params: R::Params) -> Result<R::Result, String>
    where
        R: lsp::request::Request,
        R::Params: Serialize + Clone,
        R::Result: DeserializeOwned + Send + 'static,
    {
        loop {
            // A request after a long wait still gets a moment.
            let left = self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(15));
            let request = server.client.request::<R>(params.clone());
            let answer = smol::block_on(smol::future::or(async { Some(request.await) }, async {
                smol::Timer::after(left).await;
                None
            }));
            match answer {
                None => return Err(format!("{} didn't answer `{}` in time.", server.name, R::METHOD)),
                Some(Err(dove_lsp::Error::Server { code, .. })) if RETRY_CODES.contains(&code) && !self.expired() => {
                    self.sleep(Duration::from_millis(300))?
                }
                Some(Err(error)) => return Err(format!("{}: {error}", server.name)),
                Some(Ok(result)) => return Ok(result),
            }
        }
    }

    // ------------------------------------------------------------ display

    fn display(&self, path: &Path) -> String {
        util::display_path(self.cx.cwd, path)
    }

    /// `path:line: text` of a location; files are read once per call.
    fn location(&self, files: &mut HashMap<PathBuf, Option<String>>, doc: &OpenDoc, uri: &lsp::Uri, line: u32) -> Option<String> {
        let (path, text) = Self::line_text(files, doc, uri, line)?;
        let shown = self.display(&path);
        Some(match text {
            Some(text) => format!("{shown}:{}: {}", line + 1, shorten(&text)),
            None => format!("{shown}:{}", line + 1),
        })
    }

    /// The file of a location and its 0-based `line`, trimmed (`None` when
    /// the file can't be read); files are read once per call.
    fn line_text(
        files: &mut HashMap<PathBuf, Option<String>>,
        doc: &OpenDoc,
        uri: &lsp::Uri,
        line: u32,
    ) -> Option<(PathBuf, Option<String>)> {
        let path = uri_to_path(uri)?;
        let text = if same_path(&path, &doc.path) {
            Some(doc.text.as_str())
        } else {
            files.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).ok()).as_deref()
        };
        let line = text.map(|text| line_of(text, line as usize).trim().to_owned());
        Some((path, line))
    }

    fn position_params(doc: &OpenDoc, located: &Located) -> lsp::TextDocumentPositionParams {
        lsp::TextDocumentPositionParams::new(
            lsp::TextDocumentIdentifier::new(doc.uri.clone()),
            located.position(&doc.text, doc.server.info.encoding),
        )
    }

    // ------------------------------------------------------------ ops

    fn goto(&self, op: Op, doc: &OpenDoc, located: &Located, name: &str) -> Result<String, String> {
        let params = lsp::GotoDefinitionParams {
            text_document_position_params: Self::position_params(doc, located),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let server = &doc.server;
        let (response, what) = match op {
            Op::TypeDefinition => (self.request::<lsp::request::GotoTypeDefinition>(server, params)?, "type definition"),
            Op::Implementations => (self.request::<lsp::request::GotoImplementation>(server, params)?, "implementation"),
            _ => (self.request::<lsp::request::GotoDefinition>(server, params)?, "definition"),
        };
        let targets: Vec<(lsp::Uri, u32)> = match response {
            None => Vec::new(),
            Some(lsp::GotoDefinitionResponse::Scalar(location)) => vec![(location.uri, location.range.start.line)],
            Some(lsp::GotoDefinitionResponse::Array(locations)) => {
                locations.into_iter().map(|location| (location.uri, location.range.start.line)).collect()
            }
            Some(lsp::GotoDefinitionResponse::Link(links)) => {
                links.into_iter().map(|link| (link.target_uri, link.target_selection_range.start.line)).collect()
            }
        };
        if targets.is_empty() {
            return Ok(format!("No {what} found for `{name}` at {}:{}.", self.display(&doc.path), located.line + 1));
        }
        let mut files = HashMap::new();
        let mut out = String::new();
        let shown = targets.len().min(self.limit);
        let heading = if targets.len() == 1 { capitalize(what) } else { plural(what, targets.len()) };
        let _ = writeln!(out, "{heading} of `{name}`{}:", cut_note(shown, targets.len()));
        for (uri, line) in targets.iter().take(shown) {
            if let Some(location) = self.location(&mut files, doc, uri, *line) {
                let _ = writeln!(out, "{location}");
            }
        }
        Ok(out.trim_end().to_owned())
    }

    fn references(&mut self, doc: &OpenDoc, located: &Located, name: &str) -> Result<String, String> {
        let params = lsp::ReferenceParams {
            text_document_position: Self::position_params(doc, located),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: lsp::ReferenceContext { include_declaration: true },
        };
        let mut locations = self.request::<lsp::request::References>(&doc.server, params)?.unwrap_or_default();
        if locations.is_empty() {
            return Ok(format!("No references to `{name}` found at {}:{}.", self.display(&doc.path), located.line + 1));
        }
        let mut keyed: Vec<(String, u32, u32, lsp::Uri)> = locations
            .drain(..)
            .map(|location| {
                let shown = uri_to_path(&location.uri).map(|path| self.display(&path)).unwrap_or_else(|| location.uri.as_str().to_owned());
                (shown, location.range.start.line, location.range.start.character, location.uri)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        keyed.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1 && a.2 == b.2);
        let total = keyed.len();
        // One row per line, saying how many are on it.
        let mut rows: Vec<(&str, u32, &lsp::Uri, usize)> = Vec::new();
        for (shown, line, _, uri) in &keyed {
            match rows.last_mut() {
                Some(row) if row.0 == shown && row.1 == *line => row.3 += 1,
                _ => rows.push((shown, *line, uri, 1)),
            }
        }
        let files = {
            let mut names: Vec<&str> = rows.iter().map(|row| row.0).collect();
            names.dedup();
            names.len()
        };
        let shown = rows.len().min(self.limit);
        let mut out = format!(
            "{} to `{name}` in {} (the declaration included){}:\n",
            plural("reference", total),
            plural("file", files),
            cut_note(shown, rows.len())
        );
        let mut texts = HashMap::new();
        for (_, line, uri, count) in rows.iter().take(shown) {
            if let Some(location) = self.location(&mut texts, doc, uri, *line) {
                let times = if *count > 1 { format!("  ({count} on this line)") } else { String::new() };
                let _ = writeln!(out, "{location}{times}");
            }
        }
        let refs = rows
            .iter()
            .take(CARD_ROWS)
            .filter_map(|(_, line, uri, _)| {
                let (path, text) = Self::line_text(&mut texts, doc, uri, *line)?;
                Some(Reference { path, line: line + 1, text: shorten(&text.unwrap_or_default()) })
            })
            .collect();
        self.card = Some(LspCard::References {
            symbol: name.to_owned(),
            server: doc.server.name.clone(),
            total: total as u32,
            files: files as u32,
            refs,
        });
        Ok(out.trim_end().to_owned())
    }

    fn hover(&self, doc: &OpenDoc, located: &Located, name: &str) -> Result<String, String> {
        let params = lsp::HoverParams {
            text_document_position_params: Self::position_params(doc, located),
            work_done_progress_params: Default::default(),
        };
        match self.request::<lsp::request::HoverRequest>(&doc.server, params)? {
            Some(hover) => {
                let text = text::hover_text(&hover.contents, HOVER_MAX);
                Ok(if text.is_empty() { format!("{} has nothing to say about `{name}`.", doc.server.name) } else { text })
            }
            None => {
                Ok(format!("{} has nothing to say about `{name}` at {}:{}.", doc.server.name, self.display(&doc.path), located.line + 1))
            }
        }
    }

    fn symbols(&self, doc: &OpenDoc) -> Result<String, String> {
        let params = lsp::DocumentSymbolParams {
            text_document: lsp::TextDocumentIdentifier::new(doc.uri.clone()),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let limit = self.limit.max(200);
        let mut rows = Vec::new();
        match self.request::<lsp::request::DocumentSymbolRequest>(&doc.server, params)? {
            None => {}
            Some(lsp::DocumentSymbolResponse::Flat(symbols)) => {
                for symbol in symbols {
                    let container = symbol.container_name.map(|name| format!(" (in {name})")).unwrap_or_default();
                    rows.push(format!(
                        "{}: {} {}{container}",
                        symbol.location.range.start.line + 1,
                        text::symbol_kind(symbol.kind),
                        symbol.name
                    ));
                }
            }
            Some(lsp::DocumentSymbolResponse::Nested(symbols)) => {
                fn walk(symbols: &[lsp::DocumentSymbol], depth: usize, rows: &mut Vec<String>) {
                    for symbol in symbols {
                        let detail = symbol
                            .detail
                            .as_deref()
                            .map(str::trim)
                            .filter(|detail| !detail.is_empty() && detail.chars().count() <= 80)
                            .map(|detail| format!(" — {detail}"))
                            .unwrap_or_default();
                        rows.push(format!(
                            "{}{}: {} {}{detail}",
                            "  ".repeat(depth),
                            symbol.selection_range.start.line + 1,
                            text::symbol_kind(symbol.kind),
                            symbol.name
                        ));
                        if let Some(children) = &symbol.children {
                            walk(children, depth + 1, rows);
                        }
                    }
                }
                walk(&symbols, 0, &mut rows);
            }
        }
        if rows.is_empty() {
            return Ok(format!("{} lists no symbols in {}.", doc.server.name, self.display(&doc.path)));
        }
        let total = rows.len();
        rows.truncate(limit);
        let mut out = format!("Symbols of {} (line: kind name){}:\n", self.display(&doc.path), cut_note(rows.len(), total));
        out.push_str(&rows.join("\n"));
        Ok(out)
    }

    /// The server for the file named in `args`, else the project's language.
    fn project_server(&mut self, args: Option<&Json>) -> Result<Server, String> {
        let language = match args.and_then(|args| util::str_arg(args, "path")) {
            Some(path) => {
                let path = util::resolve_path(self.cx.cwd, path);
                Language::of(&path).ok_or_else(|| no_server_for(&path))?
            }
            None => Language::of_project(&self.root).ok_or_else(|| {
                format!(
                    "Can't tell the project's language at {} (no Cargo.toml, go.mod, package.json, pyproject.toml or CMakeLists.txt); pass a `path` of the language.",
                    self.display(&self.root)
                )
            })?,
        };
        let root = self.root.clone();
        let backend = self.backend;
        let server = self.wait(|| backend.server(language, &root))?;
        self.loaded(&server)?;
        Ok(server)
    }

    fn workspace_symbols(&mut self, args: &Json) -> Result<String, String> {
        let query = util::str_arg(args, "query")
            .map(str::trim)
            .filter(|query| !query.is_empty())
            .ok_or("`query` is required for workspace_symbols.")?;
        let server = self.project_server(Some(args).filter(|args| util::str_arg(args, "path").is_some()))?;
        // rust-analyzer looks for types only unless the query ends in `#`.
        let sent = if server.name.contains("rust-analyzer") && !query.contains('#') { format!("{query}#") } else { query.to_owned() };
        let params = lsp::WorkspaceSymbolParams {
            query: sent,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let rows: Vec<(String, String, Option<(lsp::Uri, u32)>, Option<String>)> =
            match self.request::<lsp::request::WorkspaceSymbolRequest>(&server, params)? {
                None => Vec::new(),
                Some(lsp::WorkspaceSymbolResponse::Flat(symbols)) => symbols
                    .into_iter()
                    .map(|symbol| {
                        let at = Some((symbol.location.uri, symbol.location.range.start.line));
                        (text::symbol_kind(symbol.kind).to_owned(), symbol.name, at, symbol.container_name)
                    })
                    .collect(),
                Some(lsp::WorkspaceSymbolResponse::Nested(symbols)) => symbols
                    .into_iter()
                    .map(|symbol| {
                        let at = match symbol.location {
                            lsp::OneOf::Left(location) => Some((location.uri, location.range.start.line)),
                            lsp::OneOf::Right(location) => Some((location.uri, 0)),
                        };
                        (text::symbol_kind(symbol.kind).to_owned(), symbol.name, at, symbol.container_name)
                    })
                    .collect(),
            };
        if rows.is_empty() {
            return Ok(format!("{} found no symbol matching `{query}`.", server.name));
        }
        let shown = rows.len().min(self.limit);
        let mut out = format!("{} matching `{query}`{}:\n", plural("symbol", rows.len()), cut_note(shown, rows.len()));
        for (kind, name, at, container) in rows.into_iter().take(shown) {
            let place = at
                .and_then(|(uri, line)| uri_to_path(&uri).map(|path| format!("{}:{}", self.display(&path), line + 1)))
                .unwrap_or_default();
            let container =
                container.filter(|container| !container.is_empty()).map(|container| format!(" (in {container})")).unwrap_or_default();
            let _ = writeln!(out, "{kind} {name}{container} — {place}");
        }
        Ok(out.trim_end().to_owned())
    }

    // ------------------------------------------------------------ diagnostics

    /// Wait for the checks a save started to finish and their results to
    /// stop changing. `Some(what)` when the timeout came first.
    fn checked(&self, server: &Server, from: u64) -> Result<Option<String>, String> {
        let begin = Instant::now();
        let (mut generation, mut changed) = (from, begin);
        loop {
            self.sleep(Duration::from_millis(250))?;
            let now = self.backend.published(&self.root).generation;
            if now != generation {
                generation = now;
                changed = Instant::now();
            }
            // Indexing runs on long after loading and doesn't change what
            // is reported.
            let work: Vec<String> = server.client.progress().into_iter().filter(|work| !work.to_lowercase().contains("index")).collect();
            let busy = !work.is_empty() || server.client.quiescent() == Some(false);
            if !busy && changed.elapsed() >= Duration::from_millis(1500) && begin.elapsed() >= Duration::from_millis(2500) {
                return Ok(None);
            }
            if self.expired() {
                return Ok(Some(if work.is_empty() { format!("{} is still loading", server.name) } else { work.join(", ") }));
            }
        }
    }

    fn file_diagnostics(&mut self, doc: &OpenDoc) -> Result<String, String> {
        let from = self.backend.published(&self.root).generation;
        // Checkers such as `cargo check` run on save.
        self.backend.saved(doc);
        let unfinished = self.checked(&doc.server, from)?;
        let published = self.backend.published(&self.root);
        let mut rows: Vec<(u8, String, u32, String)> = Vec::new();
        for file in published.files.iter().filter(|file| same_path(&file.path, &doc.path)) {
            for diagnostic in &file.diagnostics {
                rows.push(diagnostic_row(&self.display(&file.path), diagnostic));
            }
        }
        let mine = published.files.iter().filter(|file| same_path(&file.path, &doc.path));
        self.card = Some(diagnostics_card(&doc.server.name, Some(doc.path.clone()), mine));
        let shown = self.display(&doc.path);
        let checks = doc.server.client.trouble().is_none();
        let mut out = if rows.is_empty() {
            format!("{shown}: {} ({}).", if checks { "no problems" } else { "nothing reported" }, doc.server.name)
        } else {
            sort_rows(&mut rows);
            format!(
                "{shown}: {} ({}){}:\n{}",
                counts(&rows),
                doc.server.name,
                cut_note(rows.len().min(self.limit), rows.len()),
                render_rows(&rows, self.limit)
            )
        };
        // A build that stopped early (a dependency that doesn't compile)
        // checks nothing here: say where its errors are.
        let elsewhere = published
            .files
            .iter()
            .filter(|file| !same_path(&file.path, &doc.path))
            .flat_map(|file| file.diagnostics.iter().map(move |diagnostic| (file, diagnostic)))
            .filter(|(_, diagnostic)| text::severity(diagnostic.severity) == "error")
            .collect::<Vec<_>>();
        if let Some((file, diagnostic)) = elsewhere.first() {
            let _ = write!(
                out,
                "\n{} in other files, first {}:{} {} (`diagnostics` without a path lists them).",
                plural("error", elsewhere.len()),
                self.display(&file.path),
                diagnostic.range.start.line + 1,
                text::diagnostic_line(diagnostic)
            );
        }
        self.finish_diagnostics(&mut out, &doc.server, unfinished, rows.is_empty() && elsewhere.is_empty());
        Ok(out)
    }

    /// What is still running, and what the server says is wrong: with
    /// `nothing` reported, that its check most likely didn't run.
    fn finish_diagnostics(&self, out: &mut String, server: &Server, unfinished: Option<String>, nothing: bool) {
        if let Some(unfinished) = unfinished {
            let _ = write!(out, "\nStill running after {}s: {unfinished}. This is what was reported so far.", self.timeout);
        }
        if let Some(trouble) = server.client.trouble() {
            let trouble = shorten(trouble.lines().next().unwrap_or_default());
            if nothing {
                let _ = write!(
                    out,
                    "\nThat is not a clean bill: {} says \"{trouble}\", so its check most likely didn't run. Build the project \
                     (`cargo check` for Rust) to see its errors, and fix what stops the build (often the toolchain it runs with).",
                    server.name
                );
            } else {
                let _ = write!(out, "\n{} says: {trouble}", server.name);
            }
        }
    }

    fn workspace_diagnostics(&mut self) -> Result<String, String> {
        let server = self.project_server(None)?;
        let from = self.backend.published(&self.root).generation;
        if server.name.contains("rust-analyzer") {
            // Check the whole workspace, as a save would.
            let _ = server.client.notify::<RunFlycheck>(json!({ "textDocument": null }));
        }
        let unfinished = self.checked(&server, from)?;
        let published = self.backend.published(&self.root);
        let mut rows: Vec<(u8, String, u32, String)> = Vec::new();
        let mut files = 0;
        for file in &published.files {
            if file.diagnostics.is_empty() {
                continue;
            }
            files += 1;
            let shown = self.display(&file.path);
            rows.extend(file.diagnostics.iter().map(|diagnostic| diagnostic_row(&shown, diagnostic)));
        }
        self.card = Some(diagnostics_card(&server.name, None, published.files.iter()));
        let servers: Vec<&str> = {
            let mut names: Vec<&str> = published.files.iter().map(|file| file.server.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            names
        };
        let mut out = if rows.is_empty() {
            format!(
                "{} in the workspace ({}).",
                if server.client.trouble().is_none() { "No problems" } else { "Nothing reported" },
                server.name
            )
        } else {
            sort_rows(&mut rows);
            format!(
                "{} in {} ({}){}:\n{}",
                counts(&rows),
                plural("file", files),
                servers.join(", "),
                cut_note(rows.len().min(self.limit), rows.len()),
                render_rows(&rows, self.limit)
            )
        };
        self.finish_diagnostics(&mut out, &server, unfinished, rows.is_empty());
        Ok(out)
    }

    // ------------------------------------------------------------ edits

    fn rename(&mut self, doc: &OpenDoc, located: &Located, name: &str, new_name: &str) -> Result<ToolOutput, String> {
        let params = lsp::RenameParams {
            text_document_position: Self::position_params(doc, located),
            new_name: new_name.to_owned(),
            work_done_progress_params: Default::default(),
        };
        let edit = self
            .request::<lsp::request::Rename>(&doc.server, params)?
            .ok_or_else(|| format!("{} can't rename `{name}` at {}:{}.", doc.server.name, self.display(&doc.path), located.line + 1))?;
        let mut applied = Applied::default();
        self.apply_workspace_edit(&edit, doc, &mut applied)?;
        if applied.diffs.is_empty() && applied.notes.is_empty() {
            return Err(format!("{} returned no edits for renaming `{name}`.", doc.server.name));
        }
        self.card = Some(LspCard::Rename {
            from: name.to_owned(),
            to: new_name.to_owned(),
            server: doc.server.name.clone(),
            edits: applied.edits as u32,
            files: applied.files.clone(),
        });
        let head =
            format!("Renamed `{name}` to `{new_name}`: {} in {}.", plural("edit", applied.edits), plural("file", applied.diffs.len()));
        Ok(applied.output(head))
    }

    fn code_actions(&self, doc: &OpenDoc, located: &Located, apply: Option<&str>) -> Result<ToolOutput, String> {
        let server = &doc.server;
        let range = located.range(&doc.text, server.info.encoding);
        let diagnostics: Vec<lsp::Diagnostic> = self
            .backend
            .published(&self.root)
            .files
            .into_iter()
            .filter(|file| same_path(&file.path, &doc.path))
            .flat_map(|file| file.diagnostics)
            .filter(|diagnostic| diagnostic.range.start.line <= range.end.line && range.start.line <= diagnostic.range.end.line)
            .collect();
        let params = lsp::CodeActionParams {
            text_document: lsp::TextDocumentIdentifier::new(doc.uri.clone()),
            range,
            context: lsp::CodeActionContext { diagnostics, only: None, trigger_kind: Some(lsp::CodeActionTriggerKind::INVOKED) },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let mut actions: Vec<lsp::CodeAction> = self
            .request::<lsp::request::CodeActionRequest>(server, params)?
            .unwrap_or_default()
            .into_iter()
            .filter_map(|item| match item {
                lsp::CodeActionOrCommand::Command(command) => {
                    Some(lsp::CodeAction { title: command.title.clone(), command: Some(command), ..Default::default() })
                }
                lsp::CodeActionOrCommand::CodeAction(action) => action.disabled.is_none().then_some(action),
            })
            .collect();
        // Preferred fixes, then other fixes, then the rest (as dove's editor lists them).
        actions.sort_by_key(|action| {
            let fix = action.kind.as_ref().is_some_and(|kind| kind.as_str().starts_with(lsp::CodeActionKind::QUICKFIX.as_str()));
            (action.is_preferred != Some(true), !fix)
        });
        let at = format!("{}:{}", self.display(&doc.path), located.line + 1);
        let Some(apply) = apply else {
            if actions.is_empty() {
                return Ok(util::ok(format!("{} offers no code actions at {at}.", server.name)));
            }
            let mut out = format!("Code actions at {at} (apply one with `apply`: its number):\n");
            for (ix, action) in actions.iter().enumerate() {
                let kind = action.kind.as_ref().map(|kind| kind.as_str()).filter(|kind| !kind.is_empty());
                let mut tags: Vec<&str> = kind.into_iter().collect();
                if action.is_preferred == Some(true) {
                    tags.push("preferred");
                }
                let tags = if tags.is_empty() { String::new() } else { format!(" ({})", tags.join(", ")) };
                let _ = writeln!(out, "{}. {}{tags}", ix + 1, action.title);
            }
            return Ok(util::ok(out.trim_end()));
        };
        let picked = match apply.trim_start_matches('#').parse::<usize>() {
            Ok(number) => number.checked_sub(1).and_then(|ix| actions.get(ix)),
            Err(_) => {
                let wanted = apply.to_lowercase();
                let matching: Vec<&lsp::CodeAction> =
                    actions.iter().filter(|action| action.title.to_lowercase().contains(&wanted)).collect();
                if matching.len() > 1 {
                    return Err(format!("`{apply}` matches {} actions; pass the number.", matching.len()));
                }
                matching.first().copied()
            }
        };
        let Some(action) = picked.cloned() else {
            return Err(format!("No code action `{apply}` at {at}; there are {}. List them by calling without `apply`.", actions.len()));
        };
        // An action sent without its edit gets it from `codeAction/resolve`.
        let action = if action.edit.is_none() && server.info.resolves_code_actions() {
            self.request::<lsp::request::CodeActionResolveRequest>(server, action)?
        } else {
            action
        };
        let title = action.title.clone();
        let mut applied = Applied::default();
        if let Some(edit) = &action.edit {
            self.apply_workspace_edit(edit, doc, &mut applied)?;
        }
        if let Some(command) = action.command {
            self.execute(server, doc, command, &mut applied)?;
        }
        let head = if applied.diffs.is_empty() && applied.notes.is_empty() {
            format!("Applied “{title}”; it changed no files.")
        } else {
            format!("Applied “{title}”: {} in {}.", plural("edit", applied.edits), plural("file", applied.diffs.len()))
        };
        Ok(applied.output(head))
    }

    /// Run a code action's command; the edits the server sends while it
    /// runs are applied like the action's own.
    fn execute(&self, server: &Server, doc: &OpenDoc, command: lsp::Command, applied: &mut Applied) -> Result<(), String> {
        enum Next {
            Done(dove_lsp::Result<Option<Json>>),
            Edit(Option<dove_lsp::ApplyEditRequest>),
            Late,
        }
        let capture = self.backend.capture_edits(server);
        let mut run = Box::pin(server.client.execute_command(command.command.clone(), command.arguments.unwrap_or_default()));
        let left = self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(15));
        let until = Instant::now() + left;
        loop {
            let wait = until.saturating_duration_since(Instant::now());
            let next = smol::block_on(smol::future::or(
                smol::future::or(async { Next::Done(run.as_mut().await) }, async { Next::Edit(capture.edits.recv().await.ok()) }),
                async {
                    smol::Timer::after(wait).await;
                    Next::Late
                },
            ));
            match next {
                Next::Edit(Some(request)) => {
                    let result = self.apply_workspace_edit(&request.edit, doc, applied);
                    let failure = result.as_ref().err().cloned();
                    request.respond(failure.is_none(), failure);
                    result?;
                }
                Next::Edit(None) => {}
                Next::Done(result) => {
                    result.map_err(|error| format!("{}: `{}` failed: {error}", server.name, command.command))?;
                    while let Ok(request) = capture.edits.try_recv() {
                        let result = self.apply_workspace_edit(&request.edit, doc, applied);
                        let failure = result.as_ref().err().cloned();
                        request.respond(failure.is_none(), failure);
                        result?;
                    }
                    return Ok(());
                }
                Next::Late => return Err(format!("{} didn't finish `{}` in time.", server.name, command.command)),
            }
        }
    }

    /// Write a server's workspace edit to disk, the way `edit` writes: the
    /// file's line endings and BOM kept, its diff and new snapshot recorded.
    fn apply_workspace_edit(&self, edit: &lsp::WorkspaceEdit, doc: &OpenDoc, applied: &mut Applied) -> Result<(), String> {
        let encoding = doc.server.info.encoding;
        let mut text_edits: Vec<(&lsp::Uri, Vec<lsp::TextEdit>)> = Vec::new();
        let mut operations: Vec<&lsp::ResourceOp> = Vec::new();
        let plain = |edits: &[lsp::OneOf<lsp::TextEdit, lsp::AnnotatedTextEdit>]| -> Vec<lsp::TextEdit> {
            edits
                .iter()
                .map(|edit| match edit {
                    lsp::OneOf::Left(edit) => edit.clone(),
                    lsp::OneOf::Right(annotated) => annotated.text_edit.clone(),
                })
                .collect()
        };
        match &edit.document_changes {
            Some(lsp::DocumentChanges::Edits(edits)) => {
                text_edits.extend(edits.iter().map(|edit| (&edit.text_document.uri, plain(&edit.edits))));
            }
            Some(lsp::DocumentChanges::Operations(changes)) => {
                for change in changes {
                    match change {
                        lsp::DocumentChangeOperation::Edit(edit) => text_edits.push((&edit.text_document.uri, plain(&edit.edits))),
                        lsp::DocumentChangeOperation::Op(operation) => operations.push(operation),
                    }
                }
            }
            None => {
                if let Some(changes) = &edit.changes {
                    // A map: in file order, so the result reads the same every time.
                    let mut files: Vec<_> = changes.iter().collect();
                    files.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    text_edits.extend(files.into_iter().map(|(uri, edits)| (uri, edits.clone())));
                }
            }
        }
        // Every file's new text first, so a bad edit writes nothing.
        let mut staged: Vec<(PathBuf, Staged)> = Vec::new();
        for (uri, edits) in text_edits {
            if edits.is_empty() {
                continue;
            }
            let path = uri_to_path(uri).ok_or_else(|| format!("{} is not a file.", uri.as_str()))?;
            self.cx.check_owns(&path)?;
            let at = match staged.iter().position(|(staged, _)| same_path(staged, &path)) {
                Some(at) => at,
                None => {
                    let shown = self.display(&path);
                    let file = util::read_text_file(&path, &shown)?;
                    if same_path(&path, &doc.path) && file.text != doc.text {
                        return Err(format!(
                            "{shown} differs from what {} has (unsaved changes in the editor?); save it and try again.",
                            doc.server.name
                        ));
                    }
                    let text = file.text.clone();
                    staged.push((path, Staged { file, text, edits: 0, lines: Vec::new() }));
                    staged.len() - 1
                }
            };
            let entry = &mut staged[at].1;
            entry.text = text::apply_edits(&entry.text, &edits, encoding)?;
            entry.edits += edits.len();
            entry.lines.extend(edits.iter().map(|edit| edit.range.start.line + 1));
        }
        // Validate every ResourceOp ownership boundary BEFORE writing any text edit or file op to disk.
        for operation in &operations {
            check_resource_op_owns(self.cx, operation)?;
        }
        for (path, staged) in staged {
            let persisted = staged.file.persist(&staged.text);
            if persisted == staged.file.raw {
                continue;
            }
            let shown = self.display(&path);
            util::write_file(&path, &persisted).map_err(|error| format!("{shown}: {error}"))?;
            let version = self.cx.snapshots.seen_for(self.cx.agent, &util::canonical_key(&path), persisted.as_bytes());
            let mut lines = staged.lines;
            lines.sort_unstable();
            lines.dedup();
            let listed: Vec<String> = lines.iter().take(12).map(u32::to_string).collect();
            let more = if lines.len() > 12 { ", …" } else { "" };
            applied.summary.push(format!(
                "{shown} · {version}: {} ({} {}{more})",
                plural("edit", staged.edits),
                if lines.len() == 1 { "line" } else { "lines" },
                listed.join(", ")
            ));
            applied.edits += staged.edits;
            // A rename changes lines in place; lines it adds or joins count too.
            let delta = persisted.lines().count() as i64 - staged.file.raw.lines().count() as i64;
            let changed = lines.len() as u32;
            applied.files.push(RenamedFile {
                path: path.clone(),
                edits: staged.edits as u32,
                added: changed + delta.max(0) as u32,
                removed: changed + (-delta).max(0) as u32,
            });
            applied.diffs.push(Diff { path, old_text: Some(staged.file.raw), new_text: persisted });
        }
        for operation in operations {
            applied.notes.push(self.resource_op(operation)?);
        }
        Ok(())
    }

    fn resource_op(&self, operation: &lsp::ResourceOp) -> Result<String, String> {
        let path = |uri: &lsp::Uri| uri_to_path(uri).ok_or_else(|| format!("{} is not a file.", uri.as_str()));
        match operation {
            lsp::ResourceOp::Create(create) => {
                let target = path(&create.uri)?;
                let overwrite = create.options.as_ref().and_then(|options| options.overwrite).unwrap_or(false);
                if !target.exists() || overwrite {
                    util::write_file(&target, "").map_err(|error| format!("{}: {error}", self.display(&target)))?;
                }
                Ok(format!("Created {}.", self.display(&target)))
            }
            lsp::ResourceOp::Rename(rename) => {
                let (from, to) = (path(&rename.old_uri)?, path(&rename.new_uri)?);
                if let Some(parent) = to.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::rename(&from, &to).map_err(|error| format!("{}: {error}", self.display(&from)))?;
                Ok(format!("Moved {} to {}.", self.display(&from), self.display(&to)))
            }
            lsp::ResourceOp::Delete(delete) => {
                let target = path(&delete.uri)?;
                let recursive = delete.options.as_ref().and_then(|options| options.recursive).unwrap_or(false);
                let removed = if target.is_dir() {
                    if recursive { std::fs::remove_dir_all(&target) } else { std::fs::remove_dir(&target) }
                } else {
                    std::fs::remove_file(&target)
                };
                removed.map_err(|error| format!("{}: {error}", self.display(&target)))?;
                Ok(format!("Deleted {}.", self.display(&target)))
            }
        }
    }
}

fn check_resource_op_owns(cx: &ToolCx, operation: &lsp::ResourceOp) -> Result<(), String> {
    if cx.owns.is_empty() {
        return Ok(());
    }
    let path = |uri: &lsp::Uri| uri_to_path(uri).ok_or_else(|| format!("{} is not a file.", uri.as_str()));
    match operation {
        lsp::ResourceOp::Create(create) => cx.check_owns(&path(&create.uri)?),
        lsp::ResourceOp::Rename(rename) => {
            cx.check_owns(&path(&rename.old_uri)?)?;
            cx.check_owns(&path(&rename.new_uri)?)
        }
        lsp::ResourceOp::Delete(delete) => cx.check_owns(&path(&delete.uri)?),
    }
}

/// What an edit wrote.
#[derive(Default)]
struct Applied {
    diffs: Vec<Diff>,
    summary: Vec<String>,
    notes: Vec<String>,
    edits: usize,
    /// Each file written, with its counts (for the card).
    files: Vec<RenamedFile>,
}

impl Applied {
    fn output(self, head: String) -> ToolOutput {
        let mut body = head;
        for line in self.summary.iter().chain(&self.notes) {
            body.push('\n');
            body.push_str(line);
        }
        let mut output = util::ok(body);
        let locations = self.diffs.iter().map(|diff| diff.path.clone()).collect();
        let mut diffs = self.diffs.into_iter();
        output.details = ToolDetails { diff: diffs.next(), more_diffs: diffs.collect(), locations, ..ToolDetails::default() };
        output
    }
}

/// rust-analyzer's "check the workspace now".
enum RunFlycheck {}

impl lsp::notification::Notification for RunFlycheck {
    type Params = Json;
    const METHOD: &'static str = "rust-analyzer/runFlycheck";
}

/// A server's file URI as a path, its drive letter upper case as other
/// Windows paths have it (servers send `c:`), so the Changes card sees one file.
fn uri_to_path(uri: &lsp::Uri) -> Option<PathBuf> {
    let path = dove_lsp::uri_to_path(uri)?;
    let text = path.to_string_lossy();
    let mut chars = text.chars();
    Some(match (chars.next(), chars.next()) {
        (Some(drive), Some(':')) if dove_os::paths::DRIVES && drive.is_ascii_lowercase() => {
            PathBuf::from(format!("{}{}", drive.to_ascii_uppercase(), &text[1..]))
        }
        _ => path,
    })
}

/// The workspace a file belongs to: the working directory when it is in
/// it, else the nearest folder above it that looks like a project root.
pub(crate) fn workspace_root(cwd: &Path, path: &Path) -> PathBuf {
    if dove_os::paths::within(cwd, path) || dove_os::paths::same_path(cwd, path) {
        return cwd.to_path_buf();
    }
    const MARKERS: [&str; 7] =
        [".git", "Cargo.toml", "go.mod", "package.json", "pyproject.toml", "compile_commands.json", "CMakeLists.txt"];
    path.ancestors()
        .skip(1)
        .find(|dir| MARKERS.iter().any(|marker| dir.join(marker).exists()))
        .or_else(|| path.parent())
        .map_or_else(|| cwd.to_path_buf(), Path::to_path_buf)
}

/// The card of `files`' diagnostics from `server` (`path`: the file asked
/// about): errors first, then warnings, then the rest.
fn diagnostics_card<'f>(server: &str, path: Option<PathBuf>, files: impl Iterator<Item = &'f FileDiagnostics>) -> LspCard {
    let mut all: Vec<(u8, CardDiagnostic)> = Vec::new();
    for file in files {
        for diagnostic in &file.diagnostics {
            let (rank, severity) = match diagnostic.severity {
                Some(lsp::DiagnosticSeverity::WARNING) => (1, Severity::Warning),
                Some(lsp::DiagnosticSeverity::INFORMATION | lsp::DiagnosticSeverity::HINT) => (2, Severity::Info),
                _ => (0, Severity::Error),
            };
            let start = diagnostic.range.start;
            all.push((
                rank,
                CardDiagnostic {
                    severity,
                    location: Some(Place { path: file.path.clone(), line: start.line + 1, col: start.character + 1 }),
                    message: shorten(diagnostic.message.lines().next().unwrap_or_default().trim()),
                },
            ));
        }
    }
    all.sort_by_key(|(rank, _)| *rank);
    let count = |rank: u8| all.iter().filter(|(of, _)| *of == rank).count() as u32;
    LspCard::Diagnostics {
        server: server.to_owned(),
        path,
        errors: count(0),
        warnings: count(1),
        rows: all.iter().take(CARD_ROWS).map(|(_, row)| row.clone()).collect(),
    }
}

/// (severity rank, path, line, text) of one diagnostic.
fn diagnostic_row(shown: &str, diagnostic: &lsp::Diagnostic) -> (u8, String, u32, String) {
    let rank = match diagnostic.severity {
        Some(lsp::DiagnosticSeverity::WARNING) => 1,
        Some(lsp::DiagnosticSeverity::INFORMATION) => 2,
        Some(lsp::DiagnosticSeverity::HINT) => 3,
        _ => 0,
    };
    (rank, shown.to_owned(), diagnostic.range.start.line + 1, text::diagnostic_line(diagnostic))
}

fn sort_rows(rows: &mut [(u8, String, u32, String)]) {
    rows.sort();
}

fn render_rows(rows: &[(u8, String, u32, String)], limit: usize) -> String {
    let mut out = String::new();
    for (_, path, line, text) in rows.iter().take(limit) {
        let _ = writeln!(out, "{path}:{line} {text}");
    }
    out.trim_end().to_owned()
}

fn counts(rows: &[(u8, String, u32, String)]) -> String {
    let errors = rows.iter().filter(|row| row.0 == 0).count();
    let warnings = rows.iter().filter(|row| row.0 == 1).count();
    let others = rows.len() - errors - warnings;
    let mut parts = vec![plural("error", errors), plural("warning", warnings)];
    if others > 0 {
        parts.push(format!("{others} other"));
    }
    parts.join(", ")
}

fn plural(word: &str, count: usize) -> String {
    if count == 1 { format!("1 {word}") } else { format!("{count} {word}s") }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// " (first 50 shown)" when the list was cut.
fn cut_note(shown: usize, total: usize) -> String {
    if shown < total { format!(" (first {shown} shown; raise `limit` for more)") } else { String::new() }
}

#[cfg(test)]
mod tests;
