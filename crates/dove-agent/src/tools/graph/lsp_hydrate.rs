//! Tier 2 semantic hydration via `dove-lsp` (callHierarchy, typeHierarchy,
//! implementation, references + Tree-sitter enclosing-symbol fallback).

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use dove_lsp::{lsp_types as lsp, uri_to_path};
use serde::{Serialize, de::DeserializeOwned};

use super::index::{RepoGraph, Symbol};
use crate::tools::{
    lsp::{LspBackend, OpenDoc, Ready, Server, backend},
    util,
};

const RETRY_CODES: [i64; 2] = [-32801, -32800];

#[derive(Clone, Debug)]
pub struct SemanticEdge {
    pub sym_id: Option<usize>,
    pub name: String,
    pub rel_path: String,
    pub line: u32,
    pub is_test: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precision {
    Exact(String),
    Approx,
}

pub struct LspHydrator<'a> {
    root: &'a Path,
    canon_root: PathBuf,
    graph: &'a RepoGraph,
    backend: &'a dyn LspBackend,
    deadline: Instant,
    /// When non-blocking, never wait on a cold-starting LSP past `open_wait`
    /// (returns `None` so callers fall back instantly to Tier 1 Tree-sitter
    /// while the server continues warming in the background).
    open_wait: Duration,
    /// Set once a non-blocking `open()` hits `open_wait` on a cold server so
    /// subsequent nodes in the same traversal fall back immediately instead of
    /// sleeping `open_wait` per node.
    cold_timed_out: Cell<bool>,
}

impl<'a> LspHydrator<'a> {
    pub fn new(root: &'a Path, graph: &'a RepoGraph, timeout_secs: u64) -> Self {
        Self::with_backend(root, graph, backend(), Duration::from_secs(timeout_secs), Duration::from_secs(timeout_secs))
    }

    pub fn non_blocking(root: &'a Path, graph: &'a RepoGraph, wait_ms: u64) -> Self {
        Self::with_backend(root, graph, backend(), Duration::from_secs(5), Duration::from_millis(wait_ms))
    }

    pub(crate) fn with_backend(
        root: &'a Path,
        graph: &'a RepoGraph,
        backend: &'a dyn LspBackend,
        total_timeout: Duration,
        open_wait: Duration,
    ) -> Self {
        let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        Self { root, canon_root, graph, backend, deadline: Instant::now() + total_timeout, open_wait, cold_timed_out: Cell::new(false) }
    }

    /// Normalize an LSP-returned file path to the same project-relative slash
    /// path used by `RepoGraph`, even when `root` goes through a symlink (such
    /// as `/var` -> `/private/var` on macOS).
    fn rel_path(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(self.root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        if let Ok(rel) = path.strip_prefix(&self.canon_root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        if let Ok(canon) = std::fs::canonicalize(path)
            && let Ok(rel) = canon.strip_prefix(&self.canon_root)
        {
            return rel.to_string_lossy().replace('\\', "/");
        }
        util::display_path(self.root, path)
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn open(&self, path: &Path) -> Option<OpenDoc> {
        if self.expired() || self.cold_timed_out.get() {
            return None;
        }
        let open_deadline = (Instant::now() + self.open_wait).min(self.deadline);
        let doc = loop {
            match self.backend.open(path, self.root) {
                Ok(Ready::Ready(doc)) => break doc,
                Ok(Ready::Starting(_)) => {
                    if Instant::now() >= open_deadline {
                        self.cold_timed_out.set(true);
                        return None;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                _ => return None,
            }
        };
        // Wait briefly for server quiescence; if still loading past open_deadline,
        // fall back immediately to Tier 1 Tree-sitter instead of stalling the agent.
        let started = Instant::now();
        let rust = doc.server.name.contains("rust-analyzer") || doc.server.info.name.contains("rust-analyzer");
        loop {
            let loading = match doc.server.client.quiescent() {
                Some(q) => !q,
                None => rust && started.elapsed() < Duration::from_secs(4),
            };
            if !loading {
                break;
            }
            if Instant::now() >= open_deadline {
                self.cold_timed_out.set(true);
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
        Some(doc)
    }

    fn request<R>(&self, server: &Server, params: R::Params) -> Option<R::Result>
    where
        R: lsp::request::Request,
        R::Params: Serialize + Clone,
        R::Result: DeserializeOwned + Send + 'static,
    {
        loop {
            if self.expired() {
                return None;
            }
            let left = self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(50));
            let fut = server.client.request::<R>(params.clone());
            let answer = smol::block_on(smol::future::or(async { Some(fut.await) }, async {
                smol::Timer::after(left).await;
                None
            }));
            match answer {
                Some(Ok(res)) => return Some(res),
                Some(Err(dove_lsp::Error::Server { code, .. })) if RETRY_CODES.contains(&code) && !self.expired() => {
                    thread::sleep(Duration::from_millis(250));
                }
                _ => return None,
            }
        }
    }

    fn prepare_call_hierarchy(&self, doc: &OpenDoc, sym: &Symbol) -> Option<lsp::CallHierarchyItem> {
        let params = lsp::CallHierarchyPrepareParams {
            text_document_position_params: lsp::TextDocumentPositionParams {
                text_document: lsp::TextDocumentIdentifier { uri: doc.uri.clone() },
                position: lsp::Position { line: sym.name_line, character: sym.name_col },
            },
            work_done_progress_params: Default::default(),
        };
        let items = self.request::<lsp::request::CallHierarchyPrepare>(&doc.server, params)??;
        items.into_iter().next()
    }

    /// Exact incoming callers using `callHierarchy/incomingCalls`, falling back
    /// to `textDocument/references` + Tree-sitter enclosing-symbol mapping.
    pub fn incoming_calls(&self, sym: &Symbol) -> Option<(Vec<SemanticEdge>, String)> {
        let doc = self.open(&sym.abs_path)?;
        let server_name = doc.server.name.clone();

        if let Some(item) = self.prepare_call_hierarchy(&doc, sym) {
            let params = lsp::CallHierarchyIncomingCallsParams {
                item,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            };
            if let Some(Some(calls)) = self.request::<lsp::request::CallHierarchyIncomingCalls>(&doc.server, params) {
                let mut edges = Vec::new();
                for c in calls {
                    let Some(path) = uri_to_path(&c.from.uri) else { continue };
                    let rel = self.rel_path(&path);
                    let line = c.from_ranges.first().map_or(c.from.selection_range.start.line, |r| r.start.line) + 1;
                    let sym_id = self.graph.enclosing_symbol(&rel, c.from.selection_range.start.line + 1);
                    let (name, is_test) = match sym_id {
                        Some(id) => (self.graph.symbols[id].qualified.clone(), self.graph.symbols[id].is_test),
                        None => (c.from.name.clone(), false),
                    };
                    edges.push(SemanticEdge { sym_id, name, rel_path: rel, line, is_test });
                }
                return Some((edges, server_name));
            }
        }

        // Fallback: LSP `references` mapped to Tree-sitter enclosing symbols.
        let params = lsp::ReferenceParams {
            text_document_position: lsp::TextDocumentPositionParams {
                text_document: lsp::TextDocumentIdentifier { uri: doc.uri.clone() },
                position: lsp::Position { line: sym.name_line, character: sym.name_col },
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: lsp::ReferenceContext { include_declaration: false },
        };
        let locs = self.request::<lsp::request::References>(&doc.server, params)??;
        let mut edges = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for loc in locs {
            let Some(path) = uri_to_path(&loc.uri) else { continue };
            let rel = self.rel_path(&path);
            let line = loc.range.start.line + 1;
            let sym_id = self.graph.enclosing_symbol(&rel, line);
            if sym_id == Some(sym.id) {
                continue;
            }
            let key = (sym_id, rel.clone(), line);
            if !seen.insert(key) {
                continue;
            }
            let (name, is_test) = match sym_id {
                Some(id) => (self.graph.symbols[id].qualified.clone(), self.graph.symbols[id].is_test),
                None => (format!("{rel}:{line}"), false),
            };
            edges.push(SemanticEdge { sym_id, name, rel_path: rel, line, is_test });
        }
        Some((edges, server_name))
    }

    pub fn outgoing_calls(&self, sym: &Symbol) -> Option<(Vec<SemanticEdge>, String)> {
        let doc = self.open(&sym.abs_path)?;
        let server_name = doc.server.name.clone();
        let item = self.prepare_call_hierarchy(&doc, sym)?;
        let params = lsp::CallHierarchyOutgoingCallsParams {
            item,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let calls = self.request::<lsp::request::CallHierarchyOutgoingCalls>(&doc.server, params)??;
        let mut edges = Vec::new();
        for c in calls {
            let Some(path) = uri_to_path(&c.to.uri) else { continue };
            let rel = self.rel_path(&path);
            let line = c.to.selection_range.start.line + 1;
            let sym_id = self.graph.enclosing_symbol(&rel, line);
            let (name, is_test) = match sym_id {
                Some(id) => (self.graph.symbols[id].qualified.clone(), self.graph.symbols[id].is_test),
                None => (c.to.name.clone(), false),
            };
            edges.push(SemanticEdge { sym_id, name, rel_path: rel, line, is_test });
        }
        Some((edges, server_name))
    }

    pub fn implementations(&self, sym: &Symbol) -> Option<(Vec<SemanticEdge>, String)> {
        let doc = self.open(&sym.abs_path)?;
        let server_name = doc.server.name.clone();
        let params = lsp::GotoDefinitionParams {
            text_document_position_params: lsp::TextDocumentPositionParams {
                text_document: lsp::TextDocumentIdentifier { uri: doc.uri.clone() },
                position: lsp::Position { line: sym.name_line, character: sym.name_col },
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let resp = self.request::<lsp::request::GotoImplementation>(&doc.server, params)??;
        let targets: Vec<(lsp::Uri, u32)> = match resp {
            lsp::GotoDefinitionResponse::Scalar(loc) => vec![(loc.uri, loc.range.start.line)],
            lsp::GotoDefinitionResponse::Array(locs) => locs.into_iter().map(|l| (l.uri, l.range.start.line)).collect(),
            lsp::GotoDefinitionResponse::Link(links) => {
                links.into_iter().map(|l| (l.target_uri, l.target_selection_range.start.line)).collect()
            }
        };
        let mut edges = Vec::new();
        for (uri, line0) in targets {
            let Some(path) = uri_to_path(&uri) else { continue };
            let rel = self.rel_path(&path);
            let line = line0 + 1;
            let sym_id = self.graph.enclosing_symbol(&rel, line);
            let (name, is_test) = match sym_id {
                Some(id) => (self.graph.symbols[id].qualified.clone(), self.graph.symbols[id].is_test),
                None => (format!("{rel}:{line}"), false),
            };
            edges.push(SemanticEdge { sym_id, name, rel_path: rel, line, is_test });
        }
        Some((edges, server_name))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        sync::atomic::{AtomicUsize, Ordering},
    };

    use dove_lsp::{Client, path_to_uri};
    use serde_json::{Value, json};

    use super::*;
    use crate::tools::{
        graph::index,
        lsp::{EditCapture, FileReport, Language, Published, Pushed},
    };

    fn read_msg(reader: &mut impl BufRead) -> Option<Value> {
        let mut len = 0usize;
        loop {
            let mut hdr = String::new();
            if reader.read_line(&mut hdr).ok()? == 0 {
                return None;
            }
            let h = hdr.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some(v) = h.strip_prefix("Content-Length:") {
                len = v.trim().parse().ok()?;
            }
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    fn write_msg(writer: &mut impl Write, msg: &Value) {
        let body = serde_json::to_vec(msg).unwrap();
        let _ = write!(writer, "Content-Length: {}\r\n\r\n", body.len());
        let _ = writer.write_all(&body);
        let _ = writer.flush();
    }

    fn range(line: u32, start: u32, end: u32) -> Value {
        json!({ "start": { "line": line, "character": start }, "end": { "line": line, "character": end } })
    }

    struct ScriptedBackend {
        server: Server,
    }

    impl ScriptedBackend {
        fn start(root: &Path, support_call_hierarchy: bool) -> Self {
            let (client_reads, server_writes) = std::io::pipe().unwrap();
            let (server_reads, client_writes) = std::io::pipe().unwrap();
            let a_uri = path_to_uri(&root.join("src/a.rs")).as_str().to_owned();
            let b_uri = path_to_uri(&root.join("src/b.rs")).as_str().to_owned();
            thread::spawn(move || {
                let mut reader = BufReader::new(server_reads);
                let mut writer = server_writes;
                while let Some(msg) = read_msg(&mut reader) {
                    let Some(id) = msg.get("id").cloned() else { continue };
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
                    let result = match method {
                        "initialize" => json!({
                            "capabilities": {
                                "textDocumentSync": 1,
                                "callHierarchyProvider": support_call_hierarchy,
                                "referencesProvider": true,
                                "implementationProvider": true
                            },
                            "serverInfo": { "name": "fake-lsp" }
                        }),
                        "textDocument/prepareCallHierarchy" if support_call_hierarchy => json!([{
                            "name": "target",
                            "kind": 12,
                            "uri": a_uri,
                            "range": range(1, 0, 20),
                            "selectionRange": range(1, 7, 13)
                        }]),
                        "callHierarchy/incomingCalls" if support_call_hierarchy => json!([{
                            "from": {
                                "name": "caller_fn",
                                "kind": 12,
                                "uri": b_uri,
                                "range": range(1, 0, 25),
                                "selectionRange": range(1, 7, 16)
                            },
                            "fromRanges": [range(2, 4, 10)]
                        }]),
                        "callHierarchy/outgoingCalls" if support_call_hierarchy => json!([{
                            "to": {
                                "name": "leaf",
                                "kind": 12,
                                "uri": a_uri,
                                "range": range(0, 0, 18),
                                "selectionRange": range(0, 7, 11)
                            },
                            "fromRanges": [range(1, 20, 24)]
                        }]),
                        "textDocument/references" => json!([
                            { "uri": b_uri, "range": range(2, 4, 10) }
                        ]),
                        "textDocument/implementation" => json!([
                            { "uri": b_uri, "range": range(5, 11, 20) }
                        ]),
                        _ => Value::Null,
                    };
                    write_msg(&mut writer, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                }
            });
            let (events, _rx) = smol::channel::unbounded();
            let client = Client::new("fake-lsp", client_reads, client_writes, events);
            let info = smol::block_on(client.initialize(root, None)).unwrap();
            Self { server: Server { id: 0, name: "fake-lsp".into(), client, info } }
        }
    }

    impl LspBackend for ScriptedBackend {
        fn open(&self, path: &Path, _root: &Path) -> Result<Ready<OpenDoc>, String> {
            let text = util::normalize_to_lf(&std::fs::read_to_string(path).unwrap()).into_owned();
            Ok(Ready::Ready(OpenDoc::new(self.server.clone(), path.to_path_buf(), text, Box::new(|| {}))))
        }

        fn server(&self, _language: Language, _root: &Path) -> Result<Ready<Server>, String> {
            Ok(Ready::Ready(self.server.clone()))
        }

        fn saved(&self, _doc: &OpenDoc) {}

        fn published(&self, _root: &Path) -> Published {
            Published { generation: 0, files: Vec::new() }
        }

        fn capture_edits(&self, _server: &Server) -> EditCapture {
            let (_tx, rx) = smol::channel::unbounded();
            EditCapture::new(rx, Box::new(|| {}))
        }

        fn push(&self, _path: &Path, _root: &Path, _text: &str) -> Option<Pushed> {
            None
        }

        fn report(&self, _path: &Path, _root: &Path) -> Option<FileReport> {
            None
        }
    }

    struct AlwaysStartingBackend {
        calls: AtomicUsize,
    }

    impl LspBackend for AlwaysStartingBackend {
        fn open(&self, _path: &Path, _root: &Path) -> Result<Ready<OpenDoc>, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(Ready::Starting("indexing".into()))
        }

        fn server(&self, _language: Language, _root: &Path) -> Result<Ready<Server>, String> {
            Ok(Ready::Starting("indexing".into()))
        }

        fn saved(&self, _doc: &OpenDoc) {}

        fn published(&self, _root: &Path) -> Published {
            Published { generation: 0, files: Vec::new() }
        }

        fn capture_edits(&self, _server: &Server) -> EditCapture {
            let (_tx, rx) = smol::channel::unbounded();
            EditCapture::new(rx, Box::new(|| {}))
        }

        fn push(&self, _path: &Path, _root: &Path, _text: &str) -> Option<Pushed> {
            None
        }

        fn report(&self, _path: &Path, _root: &Path) -> Option<FileReport> {
            None
        }
    }

    #[test]
    fn hydrates_exact_call_hierarchy_references_fallback_and_implementations() {
        let tmp = std::env::temp_dir().join(format!("dove_graph_lsp_hydrate_exact_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(
            tmp.join("src/a.rs"),
            "pub fn leaf() -> i32 { 1 }\n\
             pub fn target() -> i32 { leaf() }\n\
             pub trait Service { fn run(&self); }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("src/b.rs"),
            "use crate::a::{Service, target};\n\
             pub fn caller_fn() -> i32 {\n\
                 target()\n\
             }\n\
             pub struct Concrete;\n\
             impl Service for Concrete { fn run(&self) {} }\n",
        )
        .unwrap();

        let graph = index::get_or_build(&tmp, true);
        let target_sym = &graph.symbols[graph.resolve("target", None)[0]];
        let trait_sym = &graph.symbols[graph.resolve("Service", None)[0]];

        // 1. Exact callHierarchy incoming/outgoing + implementations.
        let exact_be = ScriptedBackend::start(&tmp, true);
        let hyd = LspHydrator::with_backend(&tmp, &graph, &exact_be, Duration::from_secs(5), Duration::from_secs(2));
        let (inc, srv) = hyd.incoming_calls(target_sym).expect("exact incoming calls");
        assert_eq!(srv, "fake-lsp");
        assert_eq!(inc.len(), 1);
        assert_eq!(inc[0].name, "caller_fn");
        assert_eq!(inc[0].rel_path, "src/b.rs");
        assert_eq!(inc[0].line, 3);

        let (outc, srv2) = hyd.outgoing_calls(target_sym).expect("exact outgoing calls");
        assert_eq!(srv2, "fake-lsp");
        assert_eq!(outc.len(), 1);
        assert_eq!(outc[0].name, "leaf");

        let (impls, srv3) = hyd.implementations(trait_sym).expect("exact implementations");
        assert_eq!(srv3, "fake-lsp");
        assert_eq!(impls.len(), 1);
        assert_eq!(impls[0].rel_path, "src/b.rs");

        // 2. References fallback when callHierarchy is unsupported.
        let ref_be = ScriptedBackend::start(&tmp, false);
        let hyd_ref = LspHydrator::with_backend(&tmp, &graph, &ref_be, Duration::from_secs(5), Duration::from_secs(2));
        let (fallback_inc, srv_ref) = hyd_ref.incoming_calls(target_sym).expect("references fallback");
        assert_eq!(srv_ref, "fake-lsp");
        assert_eq!(fallback_inc.len(), 1);
        assert_eq!(fallback_inc[0].name, "caller_fn");

        // 3. Cold starting server times out ONCE and short-circuits subsequent queries in the same traversal.
        let cold_be = AlwaysStartingBackend { calls: AtomicUsize::new(0) };
        let hyd_cold = LspHydrator::with_backend(&tmp, &graph, &cold_be, Duration::from_secs(5), Duration::from_millis(60));
        assert!(hyd_cold.incoming_calls(target_sym).is_none());
        let calls_after_first = cold_be.calls.load(Ordering::Relaxed);
        let t0 = Instant::now();
        for _ in 0..10 {
            assert!(hyd_cold.incoming_calls(target_sym).is_none());
        }
        assert_eq!(cold_be.calls.load(Ordering::Relaxed), calls_after_first, "must short-circuit after first cold timeout");
        assert!(t0.elapsed() < Duration::from_millis(50), "short-circuit must be instant");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
