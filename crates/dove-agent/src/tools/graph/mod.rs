//! `graph`: uniform multi-language Code Graph IR tool (Tier 1 Tree-sitter with
//! persistent incremental SQLite cache + optional Tier 2 LSP semantic hydration).
//!
//! Controlled via `DOVE_EXP_GRAPH`:
//! - unset / `off` / `0`: disabled (control baseline)
//! - `ts`: Tier 1 Tree-sitter only (instant, universal)
//! - `hybrid`: Tier 1 Tree-sitter + blocking Tier 2 LSP hydration
//! - `auto`: Tier 1 Tree-sitter + non-blocking 400 ms Tier 2 LSP hydration

pub mod cache;
pub mod ddmin;
pub mod index;
pub mod lsp_hydrate;
pub mod pack;
pub mod patch;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write as _,
    path::Path,
    process::Command,
};

use dove_llm::{Json, ToolSpec};
use serde_json::json;

use self::{
    index::{RepoGraph, SymKind, Symbol},
    lsp_hydrate::{LspHydrator, Precision},
};
use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, util};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    TreeSitter,
    Hybrid,
    /// Production-candidate mode: instant Tier 1 Tree-sitter with incremental
    /// SQLite caching, scoped monorepo support, transitive hierarchy, and
    /// non-blocking Tier 2 LSP hydration when warm.
    Auto,
}

pub fn mode() -> Mode {
    match std::env::var("DOVE_EXP_GRAPH").ok().as_deref().map(str::trim) {
        Some("ts" | "treesitter" | "1") => Mode::TreeSitter,
        Some("hybrid" | "lsp" | "2") => Mode::Hybrid,
        Some("auto" | "3") => Mode::Auto,
        _ => Mode::Off,
    }
}

pub fn enabled() -> bool {
    mode() != Mode::Off
}

/// Keep `graph` consistently in `CORE` when enabled so the provider KV-cache
/// prefix (system prompt + tool schemas) never splits across projects.
pub fn enabled_for_cwd(_cwd: &Path) -> bool {
    enabled()
}

/// Minimum number of non-shell source files before Turn-0 `<repo-map>` and
/// `<code-graph-ir>` context packing activate automatically in `auto` mode.
/// Small repos (< 25 files) already fit cleanly in a handful of direct reads.
pub const MIN_AUTO_FILES: usize = 25;

pub fn has_min_source_files(cwd: &Path, min_files: usize) -> bool {
    let walker = ignore::WalkBuilder::new(cwd)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .require_git(false)
        .max_depth(Some(6))
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | "target" | "node_modules" | "vendor" | "dist" | "build" | ".worktrees" | "__pycache__" | ".venv" | "venv"
            )
        })
        .build();
    let mut found = 0usize;
    for entry in walker.flatten() {
        if entry.file_type().is_some_and(|ft| ft.is_file())
            && crate::guards::ast::Lang::of(entry.path()).is_some_and(|l| l != crate::guards::ast::Lang::Bash)
        {
            found += 1;
            if found >= min_files {
                return true;
            }
        }
    }
    false
}

/// Compact architectural repo-map (~250 tokens max) for `<project-digest>` in `auto` mode.
/// Purely structural and general (no task-specific hints): top hub files and key types.
pub fn digest_repo_map(cwd: &Path) -> Option<String> {
    if mode() != Mode::Auto {
        return None;
    }
    digest_repo_map_inner(cwd, MIN_AUTO_FILES)
}

pub(crate) fn digest_repo_map_inner(cwd: &Path, min_files: usize) -> Option<String> {
    if !has_min_source_files(cwd, min_files) {
        return None;
    }
    // Never block Turn 0 indexing a giant monorepo (e.g. 78k-file llvm-project).
    // Give a zero-cost pointer to use `graph` with `path` scoping instead.
    if has_min_source_files(cwd, 2_500) {
        return Some(
            "Code Graph: large monorepo (>2,500 files); call `graph` with a subdirectory `path` (e.g. `path: \"llvm/include/llvm/IR\"`) for instant structural queries."
                .to_owned(),
        );
    }
    let graph = index::get_or_build(cwd, false);
    if graph.files.is_empty() {
        return None;
    }
    let mut ranked: Vec<(&index::FileEntry, usize, usize)> = graph
        .files
        .iter()
        .map(|f| {
            let fan_in = graph.file_rdeps.get(&f.rel_path).map_or(0, Vec::len);
            let key_syms = f
                .symbols
                .iter()
                .filter(|&&id| {
                    let s = &graph.symbols[id];
                    s.kind.is_type_like() && !s.is_test
                })
                .count();
            (f, fan_in, key_syms)
        })
        .collect();
    ranked.sort_by(|a, b| (b.1 * 2 + b.2).cmp(&(a.1 * 2 + a.2)).then(a.0.rel_path.cmp(&b.0.rel_path)));

    let mut out = format!(
        "Code Graph map ({} files, {} symbols, indexed in {}ms; query details via `graph`):\n",
        graph.files.len(),
        graph.symbols.len(),
        graph.built_ms
    );
    let mut budget_chars = 1400usize;
    for (f, fan_in, _) in ranked.iter().take(18) {
        let mut names: Vec<String> = f
            .symbols
            .iter()
            .filter_map(|&id| {
                let s = &graph.symbols[id];
                if s.is_test || s.kind == SymKind::Impl || s.kind == SymKind::Const {
                    return None;
                }
                if s.kind.is_type_like() || s.container.is_none() { Some(format!("{} {}", s.kind.label(), s.name)) } else { None }
            })
            .take(6)
            .collect();
        names.dedup();
        if names.is_empty() {
            continue;
        }
        let line = if *fan_in > 0 {
            format!("  {} (in={fan_in}): {}\n", f.rel_path, names.join(", "))
        } else {
            format!("  {}: {}\n", f.rel_path, names.join(", "))
        };
        if line.len() > budget_chars {
            break;
        }
        budget_chars -= line.len();
        out.push_str(&line);
    }
    Some(out.trim_end().to_owned())
}

const DESCRIPTION: &str = "Query the repository's structural Code Graph IR (symbols, multi-hop call graphs, trait/interface \
implementations, change blast-radius & affected tests, shortest call paths, module dependencies, and file outlines) \
by symbol name—no line numbers required. Use this BEFORE running broad `search` or reading multiple files to trace \
architecture, callers, implementations, or impact. Ops: inspect, callers, callees, hierarchy, impact, path, deps, outline.";

pub struct GraphTool;

impl Tool for GraphTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "graph".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["inspect", "callers", "callees", "hierarchy", "impact", "path", "deps", "outline"],
                        "description": "Graph query operation"
                    },
                    "symbol": { "type": "string", "description": "Symbol name or qualified name (e.g. `LspBackend::push`, `OrderService.Create`, `resolve`)" },
                    "to": { "type": "string", "description": "Target symbol for `path`" },
                    "path": { "type": "string", "description": "Optional file or directory path filter (required for `outline`)" },
                    "depth": { "type": "integer", "description": "Traversal depth for callers/callees/impact (default 2, max 5)" },
                    "from_diff": { "type": "boolean", "description": "For `impact`: compute blast radius & affected tests from current git diff" },
                    "limit": { "type": "integer", "description": "Max items returned (default 40)" }
                },
                "required": ["op"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Shared
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let Some(op) = util::str_arg(&args, "op") else {
            return util::err("`op` is required.");
        };
        let path_filter = util::str_arg(&args, "path");
        let from_diff = op == "impact" && args.get("from_diff").and_then(Json::as_bool).unwrap_or(false);
        // Only restrict the index walk to `path_filter` for `outline` or giant monorepos (>2,500 files).
        // On normal repositories, `path` disambiguates the target symbol while preserving cross-directory
        // callers, impact, hierarchy, and call-path edges across the whole workspace.
        let walk_scope = if op == "outline" || (path_filter.is_some() && has_min_source_files(cx.cwd, 2_500)) { path_filter } else { None };
        let graph = index::get_or_build_scoped(cx.cwd, walk_scope, from_diff);
        let depth = util::num_arg(&args, "depth").map_or(2, |n| (n.max(1.0) as usize).min(5));
        let limit = util::num_arg(&args, "limit").map_or(40, |n| (n.max(1.0) as usize).min(200));
        let cur_mode = mode();
        let lsp_cfg = LspConfig {
            use_lsp: matches!(cur_mode, Mode::Hybrid | Mode::Auto),
            non_blocking: cur_mode == Mode::Auto,
            timeout_secs: std::env::var("DOVE_EXP_LSP_TIMEOUT").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(60),
        };

        let res = match op {
            "inspect" => op_inspect(&graph, &args, path_filter, lsp_cfg, cx.cwd),
            "callers" => op_callers(&graph, &args, path_filter, depth, limit, lsp_cfg, cx.cwd),
            "callees" => op_callees(&graph, &args, path_filter, depth, limit, lsp_cfg, cx.cwd),
            "hierarchy" => op_hierarchy(&graph, &args, path_filter, limit, lsp_cfg, cx.cwd),
            "impact" => op_impact(&graph, &args, path_filter, depth, limit, lsp_cfg, cx.cwd),
            "path" => op_path(&graph, &args, path_filter),
            "deps" => op_deps(&graph, path_filter, limit),
            "outline" => op_outline(&graph, path_filter, limit),
            other => Err(format!("Unknown graph op `{other}`.")),
        };
        match res {
            Ok(text) => util::ok(text),
            Err(e) => util::err(e),
        }
    }
}

fn resolve_one<'a>(graph: &'a RepoGraph, args: &Json, path_filter: Option<&str>) -> Result<&'a Symbol, String> {
    resolve_one_prefer_type(graph, args, path_filter, false)
}

fn resolve_one_prefer_type<'a>(
    graph: &'a RepoGraph,
    args: &Json,
    path_filter: Option<&str>,
    prefer_type: bool,
) -> Result<&'a Symbol, String> {
    let query = util::str_arg(args, "symbol").filter(|s| !s.trim().is_empty()).ok_or("`symbol` is required for this op.")?;
    let ids = graph.resolve(query, path_filter);
    if ids.is_empty() {
        return Err(format!("No symbol matching `{query}` in graph ({} symbols across {} files).", graph.symbols.len(), graph.files.len()));
    }
    if ids.len() == 1 {
        return Ok(&graph.symbols[ids[0]]);
    }
    if prefer_type {
        let types: Vec<usize> = ids.iter().copied().filter(|&id| graph.symbols[id].kind.is_type_like()).collect();
        if types.len() == 1 {
            return Ok(&graph.symbols[types[0]]);
        }
    }
    let non_impl: Vec<usize> = ids.iter().copied().filter(|&id| graph.symbols[id].kind != SymKind::Impl).collect();
    if non_impl.len() == 1 {
        return Ok(&graph.symbols[non_impl[0]]);
    }
    let non_test: Vec<usize> = non_impl.iter().copied().filter(|&id| !graph.symbols[id].is_test).collect();
    if non_test.len() == 1 {
        return Ok(&graph.symbols[non_test[0]]);
    }
    let mut msg = format!("Multiple symbols match `{query}` (use `path::symbol` or pass `path`):\n");
    for id in ids.iter().take(15) {
        let s = &graph.symbols[*id];
        let _ = writeln!(msg, "- {} `{}::{}` (L{}) — `{}`", s.kind.label(), s.rel_path, s.name, s.start_line, s.signature);
    }
    if ids.len() > 15 {
        let _ = writeln!(msg, "… and {} more.", ids.len() - 15);
    }
    Err(msg.trim_end().to_owned())
}

#[derive(Clone, Copy, Debug)]
struct LspConfig {
    use_lsp: bool,
    non_blocking: bool,
    timeout_secs: u64,
}

fn make_hydrator<'a>(cwd: &'a Path, graph: &'a RepoGraph, cfg: LspConfig) -> Option<LspHydrator<'a>> {
    if !cfg.use_lsp {
        return None;
    }
    if cfg.non_blocking {
        // Never block on a cold-starting server (e.g. rust-analyzer in CLI);
        // allow a 400 ms window so warm servers or fast clangd answer exact.
        Some(LspHydrator::non_blocking(cwd, graph, 400))
    } else {
        Some(LspHydrator::new(cwd, graph, cfg.timeout_secs))
    }
}

fn op_inspect(graph: &RepoGraph, args: &Json, path_filter: Option<&str>, lsp_cfg: LspConfig, cwd: &Path) -> Result<String, String> {
    let query = util::str_arg(args, "symbol").filter(|s| !s.trim().is_empty()).ok_or("`symbol` is required for `inspect`.")?;
    let ids = graph.resolve(query, path_filter);
    if ids.is_empty() {
        return Err(format!("No symbol matching `{query}` found in {} files.", graph.files.len()));
    }
    let mut out = String::new();
    let shown = ids.len().min(8);
    if ids.len() > 1 {
        let _ = writeln!(out, "{} symbols match `{query}` (showing {shown}):", ids.len());
    }
    for &id in ids.iter().take(shown) {
        let s = &graph.symbols[id];
        let test_tag = if s.is_test { " [TEST]" } else { "" };
        let _ = writeln!(out, "{} `{}`{test_tag} — {}:{}-{}", s.kind.label(), s.qualified, s.rel_path, s.start_line, s.end_line);
        if !s.signature.is_empty() {
            let _ = writeln!(out, "  sig: `{}`", s.signature);
        }
        if let Some(doc) = &s.doc {
            let _ = writeln!(out, "  doc: {doc}");
        }
        if !s.implements.is_empty() {
            let _ = writeln!(out, "  implements/extends: {}", s.implements.join(", "));
        }
        if let Some(impls) = graph.implementors.get(&s.name)
            && !impls.is_empty()
        {
            let _ = writeln!(out, "  implementors: {} (run `hierarchy` for list)", impls.len());
        }
        if s.kind.is_callable() {
            let mut caller_count = graph.approx_callers[id].len();
            let mut callee_count = graph.approx_callees[id].len();
            let mut prec = "[approx]".to_owned();
            if shown == 1
                && let Some(hyd) = make_hydrator(cwd, graph, lsp_cfg)
            {
                if let Some((inc, srv)) = hyd.incoming_calls(s) {
                    caller_count = inc.len();
                    prec = srv;
                }
                if let Some((outc, srv)) = hyd.outgoing_calls(s) {
                    callee_count = outc.len();
                    if prec == "[approx]" {
                        prec = srv;
                    }
                }
            }
            let _ = writeln!(out, "  edges ({prec}): {caller_count} callers, {callee_count} callees");
        }
        if s.kind.is_type_like() {
            let methods: Vec<&Symbol> =
                graph.symbols.iter().filter(|m| m.container.as_deref() == Some(s.name.as_str()) && m.kind.is_callable()).collect();
            if !methods.is_empty() {
                let names: Vec<String> = methods.iter().take(12).map(|m| format!("{} (L{})", m.name, m.start_line)).collect();
                let more = if methods.len() > 12 { format!(" +{} more", methods.len() - 12) } else { String::new() };
                let _ = writeln!(out, "  methods ({}): {}{more}", methods.len(), names.join(", "));
            }
        }
    }
    Ok(out.trim_end().to_owned())
}

struct WalkState<'a> {
    graph: &'a RepoGraph,
    hyd: Option<&'a LspHydrator<'a>>,
    max_depth: usize,
    limit: usize,
    count: usize,
    ancestors: HashSet<usize>,
    body: String,
    precision: Precision,
}

fn op_callers(
    graph: &RepoGraph,
    args: &Json,
    path_filter: Option<&str>,
    max_depth: usize,
    limit: usize,
    lsp_cfg: LspConfig,
    cwd: &Path,
) -> Result<String, String> {
    let sym = resolve_one(graph, args, path_filter)?;
    let hyd = make_hydrator(cwd, graph, lsp_cfg);

    fn visit(st: &mut WalkState<'_>, sym_id: usize, depth: usize) {
        if depth > st.max_depth || st.count >= st.limit {
            return;
        }
        let s = &st.graph.symbols[sym_id];
        let next: Vec<(Option<usize>, String, String, u32, bool)> = if let Some(h) = st.hyd
            && let Some((edges, srv)) = h.incoming_calls(s)
        {
            st.precision = Precision::Exact(srv);
            edges.into_iter().map(|e| (e.sym_id, e.name, e.rel_path, e.line, e.is_test)).collect()
        } else {
            st.graph.approx_callers[sym_id]
                .iter()
                .map(|&(cid, line)| {
                    let c = &st.graph.symbols[cid];
                    (Some(cid), c.qualified.clone(), c.rel_path.clone(), line, c.is_test)
                })
                .collect()
        };
        for (cid, name, rel, line, is_test) in next {
            if st.count >= st.limit {
                break;
            }
            st.count += 1;
            let indent = "  ".repeat(depth);
            let tag = if is_test {
                " [TEST]"
            } else if cid.is_some_and(|id| st.graph.approx_callers[id].is_empty()) {
                " [ENTRY]"
            } else {
                ""
            };
            let snip = st.graph.snippet(&rel, line).map(|t| format!("  | {t}")).unwrap_or_default();
            let _ = writeln!(st.body, "{indent}← `{name}`{tag} ({rel}:{line}){snip}");
            if let Some(id) = cid
                && depth < st.max_depth
                && st.ancestors.insert(id)
            {
                visit(st, id, depth + 1);
                st.ancestors.remove(&id);
            }
        }
    }

    let mut st = WalkState {
        graph,
        hyd: hyd.as_ref(),
        max_depth,
        limit,
        count: 0,
        ancestors: HashSet::from([sym.id]),
        body: String::new(),
        precision: Precision::Approx,
    };
    visit(&mut st, sym.id, 1);

    let prec_label = match &st.precision {
        Precision::Exact(srv) => format!("exact via {srv}"),
        Precision::Approx => "approx via tree-sitter".to_owned(),
    };
    let mut out = format!(
        "Callers of `{}` ({}:{}, depth={max_depth}, {prec_label}, {} shown):\n",
        sym.qualified, sym.rel_path, sym.start_line, st.count
    );
    if st.body.is_empty() {
        out.push_str("(no callers found)");
    } else {
        out.push_str(st.body.trim_end());
    }
    match &st.precision {
        Precision::Exact(srv) => {
            let _ = write!(out, "\n[source: {srv} (exact)]");
        }
        Precision::Approx => {
            out.push_str("\n[source: tree-sitter]");
        }
    }
    Ok(out)
}

fn op_callees(
    graph: &RepoGraph,
    args: &Json,
    path_filter: Option<&str>,
    max_depth: usize,
    limit: usize,
    lsp_cfg: LspConfig,
    cwd: &Path,
) -> Result<String, String> {
    let sym = resolve_one(graph, args, path_filter)?;
    let hyd = make_hydrator(cwd, graph, lsp_cfg);

    fn visit(st: &mut WalkState<'_>, sym_id: usize, depth: usize) {
        if depth > st.max_depth || st.count >= st.limit {
            return;
        }
        let s = &st.graph.symbols[sym_id];
        let next: Vec<(Option<usize>, String, String, u32)> = if let Some(h) = st.hyd
            && let Some((edges, srv)) = h.outgoing_calls(s)
        {
            st.precision = Precision::Exact(srv);
            edges.into_iter().map(|e| (e.sym_id, e.name, e.rel_path, e.line)).collect()
        } else {
            st.graph.approx_callees[sym_id]
                .iter()
                .map(|&(cid, line)| {
                    let c = &st.graph.symbols[cid];
                    (Some(cid), c.qualified.clone(), c.rel_path.clone(), line)
                })
                .collect()
        };
        for (cid, name, rel, line) in next {
            if st.count >= st.limit {
                break;
            }
            st.count += 1;
            let indent = "  ".repeat(depth);
            let _ = writeln!(st.body, "{indent}→ `{name}` ({rel}:{line})");
            if let Some(id) = cid
                && depth < st.max_depth
                && st.ancestors.insert(id)
            {
                visit(st, id, depth + 1);
                st.ancestors.remove(&id);
            }
        }
    }

    let mut st = WalkState {
        graph,
        hyd: hyd.as_ref(),
        max_depth,
        limit,
        count: 0,
        ancestors: HashSet::from([sym.id]),
        body: String::new(),
        precision: Precision::Approx,
    };
    visit(&mut st, sym.id, 1);

    let prec_label = match &st.precision {
        Precision::Exact(srv) => format!("exact via {srv}"),
        Precision::Approx => "approx via tree-sitter".to_owned(),
    };
    let mut out = format!(
        "Callees of `{}` ({}:{}, depth={max_depth}, {prec_label}, {} shown):\n",
        sym.qualified, sym.rel_path, sym.start_line, st.count
    );
    if st.body.is_empty() {
        out.push_str("(no project-internal callees found)");
    } else {
        out.push_str(st.body.trim_end());
    }
    Ok(out)
}

fn op_hierarchy(
    graph: &RepoGraph,
    args: &Json,
    path_filter: Option<&str>,
    limit: usize,
    lsp_cfg: LspConfig,
    cwd: &Path,
) -> Result<String, String> {
    let sym = resolve_one_prefer_type(graph, args, path_filter, true)?;
    let mut out =
        format!("Hierarchy for {} `{}` ({}:{}-{}):\n", sym.kind.label(), sym.qualified, sym.rel_path, sym.start_line, sym.end_line);

    let declared_methods: Vec<&Symbol> = graph
        .symbols
        .iter()
        .filter(|m| m.container.as_deref() == Some(sym.name.as_str()) && m.rel_path == sym.rel_path && m.kind.is_callable())
        .collect();
    if !declared_methods.is_empty() {
        let mlist: Vec<String> = declared_methods.iter().take(20).map(|m| format!("{} (L{})", m.name, m.start_line)).collect();
        let _ = writeln!(out, "Methods ({}): {}", declared_methods.len(), mlist.join(", "));
    } else if !sym.interface_methods.is_empty() {
        let _ = writeln!(out, "Interface methods ({}): {}", sym.interface_methods.len(), sym.interface_methods.join(", "));
    }

    if !sym.implements.is_empty() {
        let _ = writeln!(out, "Implements/Extends: {}", sym.implements.join(", "));
    }
    let mut traits_of_type: Vec<String> = graph
        .symbols
        .iter()
        .filter(|s| s.kind == SymKind::Impl && s.name == sym.name)
        .flat_map(|s| s.implements.iter().map(|t| format!("{t} ({}:{})", s.rel_path, s.start_line)))
        .collect();
    traits_of_type.sort();
    traits_of_type.dedup();
    if !traits_of_type.is_empty() {
        let _ = writeln!(out, "Traits implemented by `{}`:\n  {}", sym.name, traits_of_type.join("\n  "));
    }

    let mut found_impls = false;
    if let Some(hyd) = make_hydrator(cwd, graph, lsp_cfg)
        && let Some((edges, srv)) = hyd.implementations(sym)
        && !edges.is_empty()
    {
        found_impls = true;
        let _ = writeln!(out, "Implementations (exact via {srv}, {} found):", edges.len());
        for e in edges.iter().take(limit) {
            let _ = writeln!(out, "  - `{}` — {}:{}", e.name, e.rel_path, e.line);
        }
    }

    if !found_impls {
        let mut queue: VecDeque<(String, usize)> = VecDeque::from([(sym.name.clone(), 1)]);
        let mut seen_ids: HashSet<usize> = HashSet::new();
        let mut seen_names: HashSet<String> = HashSet::from([sym.name.clone()]);
        let mut found: Vec<(usize, usize)> = Vec::new();
        while let Some((cur_name, depth)) = queue.pop_front() {
            if let Some(impls) = graph.implementors.get(&cur_name) {
                for &id in impls {
                    if seen_ids.insert(id) {
                        found.push((id, depth));
                        let child_name = graph.symbols[id].name.clone();
                        if depth < 4 && seen_names.insert(child_name.clone()) {
                            queue.push_back((child_name, depth + 1));
                        }
                    }
                }
            }
        }
        if !found.is_empty() {
            let _ = writeln!(out, "Implementors/Subtypes (transitive via tree-sitter, {} found):", found.len());
            for &(id, depth) in found.iter().take(limit) {
                let s = &graph.symbols[id];
                let dtag = if depth > 1 { format!(" [depth={depth}]") } else { String::new() };
                let _ = writeln!(
                    out,
                    "  - {} `{}`{dtag} — {}:{}-{}  `{}`",
                    s.kind.label(),
                    s.qualified,
                    s.rel_path,
                    s.start_line,
                    s.end_line,
                    s.signature
                );
            }
        } else {
            out.push_str("Implementors/Subtypes: (none found)\n");
        }
    }
    Ok(out.trim_end().to_owned())
}

fn op_impact(
    graph: &RepoGraph,
    args: &Json,
    path_filter: Option<&str>,
    max_depth: usize,
    limit: usize,
    lsp_cfg: LspConfig,
    cwd: &Path,
) -> Result<String, String> {
    let from_diff = args.get("from_diff").and_then(Json::as_bool).unwrap_or(false);
    let mut seeds: Vec<usize> = Vec::new();
    let label: String;

    if from_diff {
        seeds = diff_changed_symbols(cwd, graph)?;
        label = format!("git diff ({} changed symbols)", seeds.len());
        if seeds.is_empty() {
            return Ok("No changed symbols found in current git diff.".to_owned());
        }
    } else {
        let sym = resolve_one(graph, args, path_filter)?;
        label = format!("`{}` ({}:{})", sym.qualified, sym.rel_path, sym.start_line);
        seeds.push(sym.id);
        if sym.kind.is_type_like() {
            for s in &graph.symbols {
                if s.container.as_deref() == Some(sym.name.as_str())
                    || s.type_refs.iter().any(|t| t == &sym.name)
                    || s.implements.iter().any(|t| t == &sym.name)
                {
                    seeds.push(s.id);
                }
            }
        }
    }

    let hyd = make_hydrator(cwd, graph, lsp_cfg);
    let mut visited: HashSet<usize> = seeds.iter().copied().collect();
    let mut queue: VecDeque<(usize, usize)> = seeds.iter().copied().map(|id| (id, 0)).collect();
    let mut affected_non_test: Vec<(usize, usize)> = Vec::new();
    let mut affected_tests: Vec<(usize, usize)> = Vec::new();
    let mut affected_files: HashSet<String> = HashSet::new();
    let mut used_exact: Option<String> = None;

    for &id in &seeds {
        affected_files.insert(graph.symbols[id].rel_path.clone());
    }

    while let Some((cur, d)) = queue.pop_front() {
        if d >= max_depth {
            continue;
        }
        let s = &graph.symbols[cur];
        // Use LSP only at depth 0/1 to stay fast and avoid large LSP bursts.
        let incoming: Vec<usize> = if d <= 1
            && let Some(h) = &hyd
            && s.kind.is_callable()
            && let Some((edges, srv)) = h.incoming_calls(s)
        {
            used_exact = Some(srv);
            edges.into_iter().filter_map(|e| e.sym_id).collect()
        } else {
            graph.approx_callers[cur].iter().map(|&(cid, _)| cid).collect()
        };

        for cid in incoming {
            if !visited.insert(cid) {
                continue;
            }
            let c = &graph.symbols[cid];
            affected_files.insert(c.rel_path.clone());
            if c.is_test {
                affected_tests.push((cid, d + 1));
            } else {
                affected_non_test.push((cid, d + 1));
                queue.push_back((cid, d + 1));
            }
        }
    }

    let prec = match &used_exact {
        Some(srv) => format!("hybrid: {srv} + tree-sitter"),
        None => "approx via tree-sitter".to_owned(),
    };
    let mut out = format!(
        "Impact / Blast Radius for {label} (depth={max_depth}, {prec}):\n\
         Summary: {} affected non-test symbols, {} affected tests, {} files.\n",
        affected_non_test.len(),
        affected_tests.len(),
        affected_files.len()
    );

    if !affected_non_test.is_empty() {
        out.push_str("\nAffected callers/dependents:\n");
        for &(id, d) in affected_non_test.iter().take(limit) {
            let s = &graph.symbols[id];
            let snip = graph.snippet(&s.rel_path, s.start_line).map(|t| format!("  | {t}")).unwrap_or_default();
            let _ = writeln!(out, "  [d={d}] {} `{}` — {}:{}{snip}", s.kind.label(), s.qualified, s.rel_path, s.start_line);
        }
        if affected_non_test.len() > limit {
            let _ = writeln!(out, "  … and {} more.", affected_non_test.len() - limit);
        }
    }

    if !affected_tests.is_empty() {
        out.push_str("\nAffected tests:\n");
        for &(id, d) in affected_tests.iter().take(limit) {
            let s = &graph.symbols[id];
            let _ = writeln!(out, "  [d={d}] `{}` — {}:{}", s.qualified, s.rel_path, s.start_line);
        }
    } else {
        out.push_str("\nAffected tests: (none directly reachable in call graph)\n");
    }

    let mut files_sorted: Vec<String> = affected_files.into_iter().collect();
    files_sorted.sort();
    let _ = writeln!(out, "\nFiles ({}): {}", files_sorted.len(), files_sorted.iter().take(20).cloned().collect::<Vec<_>>().join(", "));

    Ok(out.trim_end().to_owned())
}

fn diff_changed_symbols(cwd: &Path, graph: &RepoGraph) -> Result<Vec<usize>, String> {
    let mut out = Command::new("git")
        .args(["diff", "--relative", "-U0", "HEAD"])
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("git diff failed: {e}"))?;
    if !out.status.success() {
        // Fallback for repositories with no commits yet (HEAD does not exist).
        let fallback = Command::new("git")
            .args(["diff", "--relative", "-U0"])
            .current_dir(cwd)
            .output()
            .map_err(|e| format!("git diff failed: {e}"))?;
        if !fallback.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("git diff failed: {}", stderr.trim()));
        }
        out = fallback;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut current_file: Option<String> = None;
    let mut sym_ids = HashSet::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            current_file = Some(path.trim().to_owned());
        } else if line.starts_with("@@ ")
            && let Some(file) = &current_file
            && let Some((_, plus_part)) = line.split_once('+')
        {
            let range = plus_part.split_whitespace().next().unwrap_or("1");
            let (start, count) = match range.split_once(',') {
                Some((s, c)) => (s.parse::<u32>().unwrap_or(1), c.parse::<u32>().unwrap_or(1)),
                None => (range.parse::<u32>().unwrap_or(1), 1),
            };
            let end = start + count.max(1) - 1;
            for l in start..=end {
                if let Some(id) = graph.enclosing_symbol(file, l) {
                    sym_ids.insert(id);
                }
            }
        }
    }
    let mut res: Vec<usize> = sym_ids.into_iter().collect();
    res.sort();
    Ok(res)
}

fn op_path(graph: &RepoGraph, args: &Json, path_filter: Option<&str>) -> Result<String, String> {
    let from = resolve_one(graph, args, path_filter)?;
    let to_query = util::str_arg(args, "to").filter(|s| !s.trim().is_empty()).ok_or("`to` is required for `path`.")?;
    let to_ids = graph.resolve(to_query, None);
    if to_ids.is_empty() {
        return Err(format!("No target symbol matching `{to_query}`."));
    }
    let targets: HashSet<usize> = to_ids.into_iter().collect();

    let mut parent: HashMap<usize, (usize, u32)> = HashMap::new();
    let mut visited = HashSet::from([from.id]);
    let mut queue = VecDeque::from([from.id]);
    let mut hit = None;
    while let Some(cur) = queue.pop_front() {
        if targets.contains(&cur) && cur != from.id {
            hit = Some(cur);
            break;
        }
        for &(next, line) in &graph.approx_callees[cur] {
            if visited.insert(next) {
                parent.insert(next, (cur, line));
                queue.push_back(next);
            }
        }
    }
    let Some(end) = hit else {
        return Ok(format!("No call path found from `{}` to `{to_query}` in approx graph.", from.qualified));
    };
    let mut chain = Vec::new();
    let mut cur = end;
    while cur != from.id {
        let (p, line) = parent[&cur];
        chain.push((cur, line));
        cur = p;
    }
    chain.reverse();
    let mut out = format!(
        "Shortest call path ({} hops, tree-sitter):\n  `{}` ({}:{})\n",
        chain.len(),
        from.qualified,
        from.rel_path,
        from.start_line
    );
    for (id, line) in chain {
        let s = &graph.symbols[id];
        let _ = writeln!(out, "  → (line {line}) `{}` ({}:{})", s.qualified, s.rel_path, s.start_line);
    }
    Ok(out.trim_end().to_owned())
}

fn op_deps(graph: &RepoGraph, path_filter: Option<&str>, limit: usize) -> Result<String, String> {
    let pf = path_filter.map(|p| p.replace('\\', "/").to_lowercase());
    let mut rows: Vec<(&str, usize, usize, usize)> = graph
        .files
        .iter()
        .filter(|f| pf.as_ref().is_none_or(|p| f.rel_path.to_lowercase().contains(p)))
        .map(|f| {
            let out_d = graph.file_deps.get(&f.rel_path).map_or(0, Vec::len);
            let in_d = graph.file_rdeps.get(&f.rel_path).map_or(0, Vec::len);
            (f.rel_path.as_str(), in_d, out_d, f.symbols.len())
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(b.3.cmp(&a.3)).then(a.0.cmp(b.0)));

    let mut lang_counts: HashMap<&'static str, usize> = HashMap::new();
    for f in &graph.files {
        *lang_counts.entry(cache::lang_label(f.lang)).or_default() += 1;
    }
    let mut lang_vec: Vec<(&'static str, usize)> = lang_counts.into_iter().collect();
    lang_vec.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let lang_summary = lang_vec.iter().map(|(l, n)| format!("{l}: {n}")).collect::<Vec<_>>().join(", ");

    let mut out = format!(
        "Code Graph overview: {} files ({lang_summary}), {} symbols (built in {} ms; cached={}, parsed={}).\nTop files by fan-in (imported-by / imports / symbols):\n",
        graph.files.len(),
        graph.symbols.len(),
        graph.built_ms,
        graph.cached_files,
        graph.parsed_files
    );
    for (path, fan_in, fan_out, syms) in rows.iter().take(limit) {
        let _ = writeln!(out, "  {path}  (in={fan_in}, out={fan_out}, syms={syms})");
    }
    Ok(out.trim_end().to_owned())
}

fn op_outline(graph: &RepoGraph, path_filter: Option<&str>, limit: usize) -> Result<String, String> {
    let pf = path_filter.filter(|s| !s.trim().is_empty()).ok_or("`path` is required for `outline`.")?;
    let norm = pf.replace('\\', "/").to_lowercase();
    let matching: Vec<&index::FileEntry> = graph
        .files
        .iter()
        .filter(|f| {
            f.rel_path.to_lowercase() == norm
                || f.rel_path.to_lowercase().starts_with(&format!("{norm}/"))
                || f.rel_path.to_lowercase().contains(&norm)
        })
        .collect();
    if matching.is_empty() {
        return Err(format!("No indexed files match `{pf}`."));
    }
    let mut out = String::new();
    let mut shown = 0usize;
    for f in matching {
        let _ = writeln!(out, "# {} ({} symbols)", f.rel_path, f.symbols.len());
        for &id in &f.symbols {
            if shown >= limit {
                let _ = writeln!(out, "… (truncated at limit={limit})");
                return Ok(out.trim_end().to_owned());
            }
            let s = &graph.symbols[id];
            let test_tag = if s.is_test { " [TEST]" } else { "" };
            let _ = writeln!(out, "  L{}-{}: {} `{}`{test_tag} — {}", s.start_line, s.end_line, s.kind.label(), s.qualified, s.signature);
            shown += 1;
        }
    }
    Ok(out.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpp_declarators_macros_and_sqlite_incremental_cache() {
        let tmp = std::env::temp_dir().join(format!("dove_graph_tier1_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("include")).unwrap();
        let header = tmp.join("include/Sample.h");
        std::fs::write(
            &header,
            r#"
namespace demo {
class BasePass {
public:
  virtual ~BasePass() {}
};

class LLVM_ABI DerivedPass : public BasePass {
public:
  LLVMContext &getContext() const { return Ctx; }
  const DataLayout &getDataLayout() const { return DL; }
  LLVM_ABI Value *CreateAdd(Value *L, Value *R);
  void runOnModule();
};
}
"#,
        )
        .unwrap();
        for i in 0..5 {
            std::fs::write(tmp.join(format!("include/extra_{i}.cpp")), format!("void helper_{i}() {{}}\n")).unwrap();
        }

        // Cold build -> populates SQLite cache.
        let g1 = index::get_or_build(&tmp, true);
        assert!(g1.parsed_files >= 6, "expected cold parse of >=6 files, got {}", g1.parsed_files);
        assert!(!g1.resolve("DerivedPass", None).is_empty(), "LLVM_ABI class DerivedPass must be extracted cleanly");
        let methods: Vec<&str> = g1
            .symbols
            .iter()
            .filter(|s| s.container.as_deref() == Some("DerivedPass") && s.kind.is_callable())
            .map(|s| s.name.as_str())
            .collect();
        assert!(methods.contains(&"getContext"), "expected clean `getContext`, got {methods:?}");
        assert!(methods.contains(&"getDataLayout"), "expected clean `getDataLayout`, got {methods:?}");
        assert!(methods.contains(&"CreateAdd"), "expected prototype `CreateAdd`, got {methods:?}");
        assert!(methods.contains(&"runOnModule"), "expected `runOnModule`, got {methods:?}");
        assert!(!methods.iter().any(|m| m.contains('&') || m.contains("const")), "dirty declarator leaked: {methods:?}");

        // Warm SQLite cache reload (bypassing in-memory CACHE with force_refresh=true).
        let g2 = index::get_or_build(&tmp, true);
        assert_eq!(g2.parsed_files, 0, "warm SQLite cache must parse 0 unchanged files");
        assert_eq!(g2.cached_files, g1.files.len(), "all files should be SQLite cache hits");

        // Incremental 1-file edit -> only 1 file re-parsed.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(tmp.join("include/extra_0.cpp"), "void helper_0() {}\nvoid helper_0_new() {}\n").unwrap();
        let g3 = index::get_or_build(&tmp, true);
        assert_eq!(g3.parsed_files, 1, "editing 1 file must re-parse exactly 1 file");
        assert!(!g3.resolve("helper_0_new", None).is_empty(), "new symbol must appear after incremental rebuild");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn early_cutoff_and_polymorphic_trait_dispatch() {
        let tmp = std::env::temp_dir().join(format!("dove_graph_cutoff_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/core.rs"), "pub fn compute(x: i32) -> i32 { x + 1 }\n").unwrap();
        std::fs::write(tmp.join("src/service.rs"), "use crate::core::compute;\npub fn run(x: i32) -> i32 { compute(x) * 2 }\n").unwrap();
        std::fs::write(tmp.join("src/cli.rs"), "use crate::service::run;\npub fn main_entry() -> i32 { run(5) }\n").unwrap();
        std::fs::write(tmp.join("src/util.rs"), "pub fn tag() -> &'static str { \"v1\" }\n").unwrap();

        let g1 = index::get_or_build(&tmp, true);

        // Body-only edit to src/core.rs -> interface_hash invariant -> early cutoff!
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(tmp.join("src/core.rs"), "pub fn compute(x: i32) -> i32 {\n    let y = x + 1;\n    y\n}\n").unwrap();
        let g2 = index::get_or_build(&tmp, true);
        assert_eq!(g2.early_cutoff_affected(&g1, &["src/core.rs"]), vec!["src/core.rs".to_owned()]);

        // Signature edit -> interface_hash changes -> invalidates service.rs and cli.rs, not util.rs.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(tmp.join("src/core.rs"), "pub fn compute(x: i64, scale: i64) -> i64 { x * scale }\n").unwrap();
        let g3 = index::get_or_build(&tmp, true);
        let prop = g3.early_cutoff_affected(&g2, &["src/core.rs"]);
        assert!(prop.contains(&"src/service.rs".to_owned()), "prop: {prop:?}");
        assert!(prop.contains(&"src/cli.rs".to_owned()), "prop: {prop:?}");
        assert!(!prop.contains(&"src/util.rs".to_owned()), "prop: {prop:?}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn graph_tool_e2e_all_ops_cross_crate_disambiguation_and_from_diff() {
        use crate::tools::testing::Harness;

        let harness = Harness::new();
        // Multi-crate Rust (including hyphenated crate name -> underscore `use`) + Go + Python fixtures.
        harness.write_file(
            "crates/my-core/src/lib.rs",
            "pub trait Store { fn save(&self); }\n\
             pub struct SqlStore;\n\
             impl Store for SqlStore { fn save(&self) {} }\n\
             pub fn dup(my_id: u64) -> u64 { id(my_id) }\n\
             pub fn id(v: u64) -> u64 { v + 1 }\n",
        );
        harness.write_file("crates/other/src/lib.rs", "pub fn dup() -> u64 { 0 }\n");
        harness.write_file(
            "crates/app/src/main.rs",
            "use my_core::{Store, dup};\n\
             pub fn entry(store: &dyn Store) -> u64 { store.save(); dup(42) }\n\
             #[test]\n\
             fn test_entry() { assert_eq!(entry(&my_core::SqlStore), 43); }\n",
        );
        harness.write_file(
            "go_pkg/store.go",
            "package store\n\
             type Runner interface { Run() error }\n\
             type Worker struct{}\n\
             func (w *Worker) Run() error { return nil }\n",
        );
        harness.write_file(
            "py_pkg/model.py",
            "class Base:\n    pass\n\nclass Child(Base, metaclass=type):\n    def work(self):\n        pass\n",
        );

        let tool = GraphTool;

        // 1. Cross-crate `path` disambiguation must NOT truncate the graph to `crates/my-core/src`.
        let callers = harness.run(&tool, json!({ "op": "callers", "symbol": "dup", "path": "crates/my-core/src/lib.rs", "depth": 3 }));
        let callers_text = harness.text(&callers);
        assert!(!callers.is_error, "{callers_text}");
        assert!(callers_text.contains("entry"), "cross-crate caller `entry` missing:\n{callers_text}");
        assert!(callers_text.contains("test_entry"), "transitive test caller missing:\n{callers_text}");

        // 1b. Cross-crate Rust trait method call (`store.save()`) must NOT be hidden as file-private,
        // and polymorphic dispatch must bridge callers onto `SqlStore::save`.
        let trait_callers = harness.text(&harness.run(&tool, json!({ "op": "callers", "symbol": "Store::save", "depth": 2 })));
        assert!(trait_callers.contains("entry"), "cross-crate trait caller missing:\n{trait_callers}");
        let impl_callers = harness.text(&harness.run(&tool, json!({ "op": "callers", "symbol": "SqlStore::save", "depth": 2 })));
        assert!(impl_callers.contains("entry"), "polymorphic impl caller missing:\n{impl_callers}");

        // 2. Parameter shadowing word boundary: `my_id: u64` must NOT suppress bare call to `id()`.
        let callees = harness.run(&tool, json!({ "op": "callees", "symbol": "dup", "path": "crates/my-core/src/lib.rs" }));
        let callees_text = harness.text(&callees);
        assert!(!callees.is_error, "{callees_text}");
        assert!(callees_text.contains("`id`"), "callee `id` wrongly suppressed by `my_id:` param:\n{callees_text}");

        // 3. `inspect`, `hierarchy` (Rust trait + Go structural interface + Python without metaclass noise), `path`, `deps`, `outline`.
        let inspect = harness.text(&harness.run(&tool, json!({ "op": "inspect", "symbol": "crates/my-core/src/lib.rs::dup" })));
        assert!(inspect.contains("fn `dup`"), "{inspect}");

        let rust_hier = harness.text(&harness.run(&tool, json!({ "op": "hierarchy", "symbol": "Store" })));
        assert!(rust_hier.contains("SqlStore"), "{rust_hier}");

        let go_hier = harness.text(&harness.run(&tool, json!({ "op": "hierarchy", "symbol": "Runner" })));
        assert!(go_hier.contains("Worker"), "Go structural interface match failed:\n{go_hier}");

        let py_hier = harness.text(&harness.run(&tool, json!({ "op": "hierarchy", "symbol": "Child" })));
        assert!(py_hier.contains("Implements/Extends: Base") && !py_hier.contains("metaclass"), "{py_hier}");

        let path = harness.text(&harness.run(&tool, json!({ "op": "path", "symbol": "test_entry", "to": "id" })));
        assert!(path.contains("entry") && path.contains("dup") && path.contains("id"), "{path}");

        let deps = harness.text(&harness.run(&tool, json!({ "op": "deps" })));
        assert!(deps.contains("Code Graph overview:"), "{deps}");

        let outline = harness.text(&harness.run(&tool, json!({ "op": "outline", "path": "crates/my-core/src/lib.rs" })));
        assert!(outline.contains("`SqlStore`") && outline.contains("`dup`"), "{outline}");

        // 4. `impact` with `from_diff: true` refreshes after a live edit inside a git repo.
        let git = |args: &[&str]| {
            let st = Command::new("git").args(args).current_dir(&harness.root).status().unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&["init"]);
        git(&["config", "user.email", "test@dove.invalid"]);
        git(&["config", "user.name", "Test"]);
        git(&["add", "."]);
        git(&["commit", "-m", "initial"]);

        std::thread::sleep(std::time::Duration::from_millis(20));
        harness.write_file(
            "crates/my-core/src/lib.rs",
            "pub trait Store { fn save(&self); }\n\
             pub struct SqlStore;\n\
             impl Store for SqlStore { fn save(&self) {} }\n\
             pub fn dup(my_id: u64) -> u64 { id(my_id) + 10 }\n\
             pub fn id(v: u64) -> u64 { v + 1 }\n",
        );
        let impact = harness.run(&tool, json!({ "op": "impact", "from_diff": true, "depth": 3 }));
        let impact_text = harness.text(&impact);
        assert!(!impact.is_error, "{impact_text}");
        assert!(impact_text.contains("entry") && impact_text.contains("test_entry"), "impact from_diff:\n{impact_text}");

        // 5. `graph` is in `gateway::CORE` when enabled (and absent from default listed tools when off).
        assert!(crate::tools::gateway::CORE.contains(&"graph"));
    }

    #[test]
    fn non_blocking_lsp_hydration_falls_back_cleanly_to_treesitter() {
        let tmp = std::env::temp_dir().join(format!("dove_graph_lsp_fallback_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/a.py"), "def leaf(x):\n    return x + 1\n\ndef caller(y):\n    return leaf(y)\n").unwrap();

        let g = index::get_or_build(&tmp, true);
        let cfg = LspConfig { use_lsp: true, non_blocking: true, timeout_secs: 5 };
        assert!(make_hydrator(&tmp, &g, LspConfig { use_lsp: false, non_blocking: true, timeout_secs: 5 }).is_none());
        assert!(make_hydrator(&tmp, &g, cfg).is_some());

        let args = json!({ "symbol": "leaf" });
        let out = op_callers(&g, &args, None, 2, 20, cfg, &tmp).unwrap();
        assert!(out.contains("caller"), "expected Tree-sitter fallback caller in output:\n{out}");
        assert!(out.contains("[source:"), "expected precision tag in output:\n{out}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn turn0_repo_map_and_prompt_pack_respect_min_file_floor() {
        let tmp = std::env::temp_dir().join(format!("dove_graph_pack_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(
            tmp.join("src/engine.rs"),
            "pub trait Storage { fn save(&self); }\npub struct SqlStorage;\nimpl Storage for SqlStorage { fn save(&self) {} }\npub fn process_order() { let s = SqlStorage; s.save(); }\n",
        )
        .unwrap();
        for i in 0..5 {
            std::fs::write(tmp.join(format!("src/mod_{i}.rs")), format!("pub fn helper_{i}() -> i32 {{ {i} }}\n")).unwrap();
        }

        // Below the 25-file floor: Turn-0 auto packing stays off so small repos carry zero overhead.
        assert!(digest_repo_map_inner(&tmp, MIN_AUTO_FILES).is_none());
        assert!(pack::pack_prompt_context_inner(&tmp, "Find implementors of `Storage` in src/engine.rs", MIN_AUTO_FILES).is_none());

        // Populate to 25 source files: Turn-0 repo map and prompt-scoped IR both activate.
        for i in 5..24 {
            std::fs::write(tmp.join(format!("src/mod_{i}.rs")), format!("pub fn helper_{i}() -> i32 {{ {i} }}\n")).unwrap();
        }
        let map = digest_repo_map_inner(&tmp, MIN_AUTO_FILES).expect("expected repo map at >=25 files");
        assert!(map.contains("Code Graph map (25 files"), "map:\n{map}");
        assert!(map.contains("src/engine.rs"), "map:\n{map}");

        let prompt = "Trace implementors of `Storage` and callers of `process_order` in src/engine.rs";
        let paths = pack::extract_existing_paths(&tmp, prompt);
        assert_eq!(paths, vec!["src/engine.rs".to_owned()]);
        // Windows-style backslash paths in prompts normalize to `/` and resolve identically.
        let win_paths = pack::extract_existing_paths(&tmp, r"Inspect `Storage` under src\engine.rs");
        assert_eq!(win_paths, vec!["src/engine.rs".to_owned()]);
        let cands = pack::extract_symbol_candidates(prompt);
        assert!(cands.iter().any(|c| c == "Storage"), "cands: {cands:?}");
        assert!(cands.iter().any(|c| c == "process_order"), "cands: {cands:?}");

        let packed = pack::pack_prompt_context_inner(&tmp, prompt, MIN_AUTO_FILES).expect("expected packed IR at >=25 files");
        assert!(packed.contains("<code-graph-ir"), "packed:\n{packed}");
        assert!(packed.contains("SqlStorage"), "expected Storage implementor in packed IR:\n{packed}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn formal_graph_driven_p_ddmin_and_three_way_merge() {
        let tmp = std::env::temp_dir().join(format!("dove_graph_ddmin_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/core.rs"), "pub fn compute(x: i32) -> i32 { x + 1 }\n").unwrap();
        std::fs::write(tmp.join("src/service.rs"), "use crate::core::compute;\npub fn run(x: i32) -> i32 { compute(x) * 2 }\n").unwrap();
        std::fs::write(tmp.join("src/cli.rs"), "use crate::service::run;\npub fn main_entry() -> i32 { run(5) }\n").unwrap();
        std::fs::write(tmp.join("src/util.rs"), "pub fn tag() -> &'static str { \"v1\" }\n").unwrap();
        std::fs::write(tmp.join("src/fmt.rs"), "use crate::util::tag;\npub fn banner() -> &'static str { tag() }\n").unwrap();

        let g = index::get_or_build(&tmp, true);
        let mut store = patch::PatchStore::snapshot_from_graph(&tmp, &g).unwrap();
        for (pid, file, body) in [
            ("p_core", "src/core.rs", b"pub fn compute(x: i32) -> i32 { x + 2 }\n".to_vec()),
            ("p_service", "src/service.rs", b"use crate::core::compute;\npub fn run(x: i32) -> i32 { compute(x) * 3 }\n".to_vec()),
            ("p_cli", "src/cli.rs", b"use crate::service::run;\npub fn main_entry() -> i32 { run(9) }\n".to_vec()),
            ("p_util", "src/util.rs", b"pub fn tag() -> &'static str { \"v2-BUG\" }\n".to_vec()),
            ("p_fmt", "src/fmt.rs", b"use crate::util::tag;\npub fn banner() -> &'static str { tag() }\n".to_vec()),
        ] {
            let mut files = std::collections::BTreeMap::new();
            files.insert(file.to_owned(), Some(body));
            store.record(patch::Patch { id: pid.to_owned(), deps: std::collections::BTreeSet::new(), files });
        }
        store.infer_deps_from_graph(&g);
        let deps: std::collections::BTreeMap<_, _> = store.patches().iter().map(|(k, v)| (k.clone(), v.deps.clone())).collect();
        let poset = ddmin::PatchPoset::new(deps);
        let all = poset.elements();
        let report = poset.localize(&all, |ideal| {
            let merged = store.apply_subset(ideal);
            assert!(merged.conflicts.is_empty());
            merged.files.get("src/util.rs").is_some_and(|b| std::str::from_utf8(b).unwrap_or("").contains("BUG"))
        });
        assert_eq!(report.culprits, std::collections::BTreeSet::from(["p_util".to_owned()]));
        assert!(report.probes <= 6, "expected O(H + log W) probes, got {}", report.probes);

        // Verify 3-way LCS merge combines disjoint edits cleanly and rejects overlapping conflicts.
        let base = b"line1\nline2\nline3\n";
        let left = b"line1_L\nline2\nline3\n";
        let right = b"line1\nline2\nline3_R\n";
        assert_eq!(patch::merge_three_way(base, left, right).as_deref(), Some(b"line1_L\nline2\nline3_R\n".as_slice()));
        let conflict_right = b"line1_R\nline2\nline3\n";
        assert!(patch::merge_three_way(base, left, conflict_right).is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
