//! Automatic general prompt-aware `<code-graph-ir>` context packing.
//!
//! Runs deterministically in Rust on Turn 0 (inside `<project-digest>`, after the
//! static KV-cached system prefix so provider prompt caching is 100% preserved).
//! Extracts symbol names and explicit subdirectory paths from the user's prompt,
//! queries the Tier 1 Tree-sitter Code Graph IR within a tight ~600-token budget,
//! and hands the agent exact locations, signatures, callers/impact, and class
//! hierarchies before its first model turn.

use std::{
    collections::{HashSet, VecDeque},
    fmt::Write as _,
    path::Path,
};

use super::{
    MIN_AUTO_FILES, Mode, has_min_source_files,
    index::{self, RepoGraph, SymKind, Symbol},
    mode,
};

/// Hard character cap (~750 tokens) so packed IR stays crisp and never bloats carry-cost.
const MAX_PACK_CHARS: usize = 3_000;
/// Maximum characters any single packed symbol may consume so subsequent prompt symbols aren't starved.
const MAX_PER_SYMBOL_CHARS: usize = 1_350;
/// Maximum number of distinct symbols to expand on Turn 0.
const MAX_PACKED_SYMBOLS: usize = 7;

const STOP_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "from",
    "that",
    "this",
    "into",
    "only",
    "exact",
    "every",
    "all",
    "file",
    "files",
    "line",
    "lines",
    "code",
    "test",
    "tests",
    "function",
    "method",
    "struct",
    "class",
    "trait",
    "enum",
    "module",
    "path",
    "true",
    "false",
    "none",
    "some",
    "self",
    "return",
    "output",
    "result",
    "report",
    "answer",
    "check",
    "verify",
    "build",
    "make",
    "create",
    "write",
    "edit",
    "read",
    "search",
    "graph",
    "list",
    "show",
    "find",
    "trace",
    "impact",
    "caller",
    "callers",
    "callee",
    "callees",
    "symbol",
    "symbols",
    "name",
    "names",
    "direct",
    "transitive",
    "indirect",
    "signature",
    "change",
    "changed",
    "refactor",
    "include",
    "using",
    "based",
    "under",
    "within",
    "across",
    "without",
    "before",
    "after",
    "first",
    "second",
    "third",
    "final",
    "short",
    "concise",
    "summary",
    "bullet",
    "format",
    "markdown",
    "json",
    "rust",
    "python",
    "cpp",
    "llvm",
    "cmake",
    "cargo",
    "git",
    "diff",
    "http",
    "https",
    "stdin",
    "stdout",
    "stderr",
    "error",
    "errors",
    "note",
    "notes",
    "todo",
    "fixme",
    "pass",
    "fail",
    "main",
    "init",
    "new",
    "get",
    "set",
    "run",
];

/// Deterministically pack compact `<code-graph-ir>` context for symbols/paths mentioned in `prompt`.
pub fn pack_prompt_context(cwd: &Path, prompt: &str) -> Option<String> {
    if mode() != Mode::Auto {
        return None;
    }
    pack_prompt_context_inner(cwd, prompt, MIN_AUTO_FILES)
}

/// Deterministically pack compact `<code-graph-ir>` context for a delegated subagent's Turn-0
/// user prompt (works down to `min_files = 1` so greenfield projects benefit too).
/// Combines symbol-level Code Graph IR with compact public-API file outlines for any existing
/// files named in `files`, `context`, or `task` (bounded to ~3,200 chars / ~800 tokens).
pub fn pack_task_context(cwd: &Path, context: &str, task: &str, files: &[String]) -> Option<String> {
    if !super::enabled() {
        return None;
    }
    const MAX_TASK_PACK_CHARS: usize = 3_200;
    let combined = if context.trim().is_empty() { task.to_owned() } else { format!("{context}\n{task}") };

    let mut out = String::new();
    let mut outlined_files: HashSet<String> = HashSet::new();

    // 1. Existing file API outlines from explicit `files` plus paths mentioned in `context`/`task`.
    let mut paths: Vec<String> = Vec::new();
    for p in files {
        let clean = p.replace('\\', "/").trim_start_matches("./").to_owned();
        if !clean.is_empty()
            && !Path::new(&clean).is_absolute()
            && !clean.split('/').any(|seg| seg == "..")
            && cwd.join(&clean).is_file()
            && outlined_files.insert(clean.clone())
        {
            paths.push(clean);
        }
    }
    for p in extract_existing_paths(cwd, &combined) {
        if cwd.join(&p).is_file() && outlined_files.insert(p.clone()) {
            paths.push(p);
        }
    }
    paths.truncate(8);

    if !paths.is_empty() {
        let mut outlines = String::new();
        for rel in &paths {
            if outlines.len() > 2_000 {
                break;
            }
            if let Some(summary) = compact_file_outline(&cwd.join(rel), rel) {
                outlines.push_str(&summary);
            }
        }
        if !outlines.is_empty() {
            out.push_str("## Referenced File APIs (auto-packed)\n");
            out.push_str(&outlines);
        }
    }

    // 2. Symbol-level Code Graph IR (callers, callees, definitions) with `min_files = 1`.
    if let Some(sym_pack) = pack_prompt_context_inner(cwd, &combined, 1) {
        let inner_body = if out.is_empty() {
            sym_pack.as_str()
        } else {
            let trimmed_sym = sym_pack.trim();
            let after_open = if trimmed_sym.starts_with("<code-graph-ir") {
                trimmed_sym.split_once('\n').map_or(trimmed_sym, |(_, rest)| rest)
            } else {
                trimmed_sym
            };
            after_open.trim().strip_suffix("</code-graph-ir>").unwrap_or(after_open).trim()
        };
        let remaining = MAX_TASK_PACK_CHARS.saturating_sub(out.len());
        if remaining > 240 && !inner_body.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            if inner_body.len() <= remaining {
                out.push_str(inner_body);
            } else {
                let cut = inner_body.char_indices().take_while(|(i, _)| *i < remaining).last().map_or(0, |(i, _)| i);
                out.push_str(&inner_body[..cut]);
                if out.starts_with("<code-graph-ir") {
                    out.push_str("\n</code-graph-ir>");
                }
            }
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("<code-graph-ir") {
        Some(trimmed.to_owned())
    } else {
        Some(format!("<code-graph-ir source=\"task-pack\">\n{trimmed}\n</code-graph-ir>"))
    }
}

/// Compact deterministic signature outline of a source file (Rust / TS / JS / Python / C++ / Go):
/// keeps `pub` / exported types, traits, structs, enums, functions, and module/import lines.
fn compact_file_outline(path: &Path, rel: &str) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut lines = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('#') {
            continue;
        }
        let interesting = t.starts_with("pub ")
            || t.starts_with("struct ")
            || t.starts_with("enum ")
            || t.starts_with("trait ")
            || t.starts_with("fn ")
            || t.starts_with("impl ")
            || t.starts_with("mod ")
            || t.starts_with("export ")
            || t.starts_with("class ")
            || t.starts_with("def ")
            || t.starts_with("interface ")
            || t.starts_with("type ");
        if interesting {
            let clipped: String = t.chars().take(110).collect();
            lines.push(format!("  L{}: {clipped}", idx + 1));
            if lines.len() >= 18 {
                break;
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("- `{rel}` ({} lines):\n{}\n", raw.lines().count(), lines.join("\n")))
}

pub(crate) fn pack_prompt_context_inner(cwd: &Path, prompt: &str, min_files: usize) -> Option<String> {
    if prompt.trim().is_empty() || !has_min_source_files(cwd, min_files) {
        return None;
    }

    let is_giant = has_min_source_files(cwd, 2_500);
    let path_hints = extract_existing_paths(cwd, prompt);
    let candidates = extract_symbol_candidates(prompt);
    if candidates.is_empty() {
        return None;
    }

    // On a giant monorepo (>2,500 files like llvm-project), only pack if the prompt
    // names existing subdirectories/files we can scope to in milliseconds (up to 2 scopes).
    let scopes: Vec<Option<String>> = if is_giant {
        let mut dirs: Vec<Option<String>> = Vec::new();
        for p in &path_hints {
            let full = cwd.join(p);
            let dir = if full.is_dir() {
                Some(p.clone())
            } else if full.is_file() {
                full.parent()
                    .and_then(|d| d.strip_prefix(cwd).ok())
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                    .filter(|r| !r.is_empty())
            } else {
                None
            };
            if let Some(d) = dir
                && !dirs.iter().any(|existing| existing.as_deref() == Some(d.as_str()))
            {
                dirs.push(Some(d));
                if dirs.len() >= 2 {
                    break;
                }
            }
        }
        if dirs.is_empty() {
            return None;
        }
        dirs
    } else {
        vec![None]
    };

    let lower_prompt = prompt.to_ascii_lowercase();
    let wants_deep_callers = [
        "caller",
        "callers",
        "impact",
        "blast",
        "transitive",
        "indirect",
        "upstream",
        "downstream",
        "every call",
        "who calls",
        "what breaks",
        "affect",
        "signature",
        "refactor",
    ]
    .iter()
    .any(|kw| lower_prompt.contains(kw));
    let wants_hierarchy = [
        "subclass",
        "subclasses",
        "inherit",
        "derived",
        "hierarchy",
        "implement",
        "implementor",
        "implementors",
        "subtype",
        "subtypes",
        "override",
        "child",
        "children",
    ]
    .iter()
    .any(|kw| lower_prompt.contains(kw));

    let mut body = String::new();
    let mut packed_keys: HashSet<(String, u32)> = HashSet::new();
    let mut matched_cands: HashSet<String> = HashSet::new();
    let mut packed_count = 0usize;
    let mut scope_labels: Vec<String> = Vec::new();

    for scope_dir in &scopes {
        if packed_count >= MAX_PACKED_SYMBOLS || body.len() >= MAX_PACK_CHARS {
            break;
        }
        let graph = index::get_or_build_scoped(cwd, scope_dir.as_deref(), false);
        if graph.symbols.is_empty() {
            continue;
        }
        let before = packed_count;
        for cand in &candidates {
            if packed_count >= MAX_PACKED_SYMBOLS || body.len() >= MAX_PACK_CHARS {
                break;
            }
            if matched_cands.contains(cand) {
                continue;
            }
            let ids = resolve_for_pack(&graph, cand);
            if ids.is_empty() || ids.len() > 3 {
                continue;
            }
            matched_cands.insert(cand.clone());
            for id in ids {
                if packed_count >= MAX_PACKED_SYMBOLS || body.len() >= MAX_PACK_CHARS {
                    break;
                }
                let s = &graph.symbols[id];
                if !packed_keys.insert((s.rel_path.clone(), s.start_line)) {
                    continue;
                }
                let mut section = format_symbol_pack(&graph, id, wants_deep_callers, wants_hierarchy);
                if section.len() > MAX_PER_SYMBOL_CHARS {
                    section = format!("{}…\n", section.chars().take(MAX_PER_SYMBOL_CHARS).collect::<String>());
                }
                if body.len() + section.len() > MAX_PACK_CHARS {
                    if packed_count == 0 {
                        let take = MAX_PACK_CHARS.saturating_sub(body.len());
                        let cut: String = section.chars().take(take).collect();
                        body.push_str(&cut);
                        body.push_str("\n…\n");
                        packed_count += 1;
                    }
                    break;
                }
                body.push_str(&section);
                packed_count += 1;
            }
        }
        if packed_count > before {
            let lbl = match scope_dir {
                Some(s) => format!("{s} ({} files)", graph.files.len()),
                None => format!("{} files", graph.files.len()),
            };
            scope_labels.push(lbl);
        }
    }

    if packed_count == 0 {
        return None;
    }

    let scope_note = format!(" ({})", scope_labels.join(" + "));
    Some(format!(
        "<code-graph-ir{scope_note}>\n\
         Pre-computed structural graph for symbols mentioned in the prompt (tree-sitter).\n\
         Use `graph` for additional hops/symbols; avoid redundant `search`/`bash` grep for items already listed here.\n\
         {body}</code-graph-ir>"
    ))
}

/// Resolve a candidate token conservatively so ambiguous common words never pollute context.
fn resolve_for_pack(graph: &RepoGraph, cand: &str) -> Vec<usize> {
    let ids = graph.resolve(cand, None);
    if ids.is_empty() {
        return Vec::new();
    }
    if ids.len() == 1 {
        return ids;
    }
    // Prefer exact case-sensitive qualified or unqualified match first.
    let exact: Vec<usize> = ids
        .iter()
        .copied()
        .filter(|&id| {
            let s = &graph.symbols[id];
            s.qualified == cand || s.name == cand
        })
        .collect();
    let pool = if !exact.is_empty() { exact } else { ids };
    // Prefer type over constructor if C++ class+ctor collide.
    let types: Vec<usize> = pool.iter().copied().filter(|&id| graph.symbols[id].kind.is_type_like()).collect();
    if types.len() == 1 && pool.iter().all(|&id| graph.symbols[id].name == graph.symbols[types[0]].name) {
        return types;
    }
    // Drop Impl blocks if concrete struct/fn exists.
    let non_impl: Vec<usize> = pool.iter().copied().filter(|&id| graph.symbols[id].kind != SymKind::Impl).collect();
    if !non_impl.is_empty() && non_impl.len() <= 3 {
        return non_impl;
    }
    // C++ overloaded methods (e.g. `IRBuilderBase::CreateCall` with 14 overloads in one file):
    // keep the first 2 overloads when all matches share the same file & qualified name.
    if !non_impl.is_empty() {
        let first = &graph.symbols[non_impl[0]];
        if non_impl.iter().all(|&id| graph.symbols[id].rel_path == first.rel_path && graph.symbols[id].qualified == first.qualified) {
            return non_impl.into_iter().take(2).collect();
        }
    }
    if pool.len() <= 3 { pool } else { Vec::new() }
}

fn format_symbol_pack(graph: &RepoGraph, sym_id: usize, wants_deep_callers: bool, wants_hierarchy: bool) -> String {
    let s = &graph.symbols[sym_id];
    let mut out = String::new();
    let _ = writeln!(out, "\n[{} `{}` — {}:{}-{}]", s.kind.label(), s.qualified, s.rel_path, s.start_line, s.end_line);
    if !s.signature.is_empty() {
        let _ = writeln!(out, "  sig: `{}`", s.signature);
    }
    if !s.implements.is_empty() {
        let _ = writeln!(out, "  extends/implements: {}", s.implements.join(", "));
    }

    if s.kind.is_callable() {
        let direct = &graph.approx_callers[sym_id];
        if !direct.is_empty() {
            let _ = writeln!(out, "  direct callers ({}):", direct.len());
            for &(cid, line) in direct.iter().take(12) {
                let c = &graph.symbols[cid];
                let tag = if c.is_test { " [TEST]" } else { "" };
                let snip = graph.snippet(&c.rel_path, line).map(|t| format!(" | {t}")).unwrap_or_default();
                let _ = writeln!(out, "    - `{}`{tag} ({}:{line}){snip}", c.qualified, c.rel_path);
            }
            if direct.len() > 12 {
                let _ = writeln!(out, "    … +{} more", direct.len() - 12);
            }
        }
        if wants_deep_callers && !direct.is_empty() {
            let mut visited: HashSet<usize> = HashSet::from([sym_id]);
            let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
            for &(cid, _) in direct {
                if visited.insert(cid) && !graph.symbols[cid].is_test {
                    queue.push_back((cid, 1));
                }
            }
            let mut transitive: Vec<(usize, usize, u32)> = Vec::new();
            let mut tests: Vec<(usize, usize)> = Vec::new();
            while let Some((cur, d)) = queue.pop_front() {
                if d >= 3 {
                    continue;
                }
                for &(cid, line) in &graph.approx_callers[cur] {
                    if !visited.insert(cid) {
                        continue;
                    }
                    let c = &graph.symbols[cid];
                    if c.is_test {
                        tests.push((cid, d + 1));
                    } else {
                        transitive.push((cid, d + 1, line));
                        queue.push_back((cid, d + 1));
                    }
                }
            }
            if !transitive.is_empty() {
                let _ = writeln!(out, "  transitive callers (depth 2-3, {} found):", transitive.len());
                for &(cid, d, line) in transitive.iter().take(8) {
                    let c = &graph.symbols[cid];
                    let _ = writeln!(out, "    - [d={d}] `{}` ({}:{line})", c.qualified, c.rel_path);
                }
                if transitive.len() > 8 {
                    let _ = writeln!(out, "    … +{} more (use `graph impact`)", transitive.len() - 8);
                }
            }
            if !tests.is_empty() {
                let _ = writeln!(out, "  affected tests ({}):", tests.len());
                for &(cid, d) in tests.iter().take(8) {
                    let c = &graph.symbols[cid];
                    let _ = writeln!(out, "    - [d={d}] `{}` ({}:{})", c.qualified, c.rel_path, c.start_line);
                }
            }
        }
    }

    if s.kind.is_type_like() {
        // Transitive implementors / subclasses.
        let mut queue: VecDeque<(String, usize)> = VecDeque::from([(s.name.clone(), 1)]);
        let mut seen_ids: HashSet<usize> = HashSet::new();
        let mut seen_names: HashSet<String> = HashSet::from([s.name.clone()]);
        let mut subtypes: Vec<(usize, usize)> = Vec::new();
        while let Some((cur, d)) = queue.pop_front() {
            if let Some(impls) = graph.implementors.get(&cur) {
                for &id in impls {
                    if seen_ids.insert(id) {
                        subtypes.push((id, d));
                        let child = graph.symbols[id].name.clone();
                        if d < 4 && seen_names.insert(child.clone()) {
                            queue.push_back((child, d + 1));
                        }
                    }
                }
            }
        }
        if !subtypes.is_empty() {
            // Prioritize direct (d=1) subtypes so one deep hierarchy never starves other prompt symbols.
            let direct: Vec<(usize, usize)> = subtypes.iter().copied().filter(|&(_, d)| d == 1).collect();
            let deeper: Vec<(usize, usize)> = subtypes.iter().copied().filter(|&(_, d)| d > 1).collect();
            let direct_cap = if wants_hierarchy { 12 } else { 8 };
            let deep_cap = if wants_hierarchy { 4 } else { 2 };
            let shown_direct = direct.len().min(direct_cap);
            let shown_deep = deeper.len().min(deep_cap);
            let _ = writeln!(out, "  subtypes/implementors ({} direct, {} total):", direct.len(), subtypes.len());
            for &(id, _) in direct.iter().take(shown_direct) {
                let sub = &graph.symbols[id];
                let _ = writeln!(out, "    - {} `{}` ({}:{})", sub.kind.label(), sub.qualified, sub.rel_path, sub.start_line);
            }
            for &(id, d) in deeper.iter().take(shown_deep) {
                let sub = &graph.symbols[id];
                let _ = writeln!(out, "    - {} `{}` [d={d}] ({}:{})", sub.kind.label(), sub.qualified, sub.rel_path, sub.start_line);
            }
            let omitted = subtypes.len().saturating_sub(shown_direct + shown_deep);
            if omitted > 0 {
                let _ = writeln!(out, "    … +{omitted} more (use `graph hierarchy`)");
            }
        }
        // Key methods declared on this type.
        let methods: Vec<&Symbol> = graph
            .symbols
            .iter()
            .filter(|m| m.container.as_deref() == Some(s.name.as_str()) && m.kind.is_callable() && !m.is_test)
            .collect();
        if !methods.is_empty() {
            let mlist: Vec<String> = methods.iter().take(10).map(|m| format!("{} (L{})", m.name, m.start_line)).collect();
            let more = if methods.len() > 10 { format!(" +{} more", methods.len() - 10) } else { String::new() };
            let _ = writeln!(out, "  methods ({}): {}{more}", methods.len(), mlist.join(", "));
        }
    }

    out
}

/// Extract existing project-relative directory or file paths mentioned in `prompt`.
pub(crate) fn extract_existing_paths(cwd: &Path, prompt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in prompt.split(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ')' | '[' | ']' | ',' | ';')) {
        let tok = raw.trim_matches(['.', ':', '!', '?']);
        if tok.len() < 3 || (!tok.contains('/') && !tok.contains('\\')) || tok.starts_with("http://") || tok.starts_with("https://") {
            continue;
        }
        let norm = tok.replace('\\', "/");
        let clean = norm.trim_start_matches("./").trim_end_matches('/');
        // Skip absolute paths (Unix `/...` or Windows drive `C:/...`) and parent traversals.
        let is_drive_abs = clean.as_bytes().get(1) == Some(&b':');
        if clean.is_empty() || clean.starts_with('/') || is_drive_abs || clean.contains("..") {
            continue;
        }
        if cwd.join(clean).exists() && seen.insert(clean.to_owned()) {
            out.push(clean.to_owned());
        }
    }
    out
}

/// Extract prioritized symbol-like identifiers from `prompt` (purely syntactic, language-agnostic).
pub(crate) fn extract_symbol_candidates(prompt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |cand: String| {
        let trimmed = cand.trim().trim_matches(['.', ',', ';', ':', '(', ')', '[', ']']);
        if trimmed.len() < 3 || trimmed.len() > 96 {
            return;
        }
        let low = trimmed.to_ascii_lowercase();
        if STOP_WORDS.contains(&low.as_str()) {
            return;
        }
        if seen.insert(low) {
            out.push(trimmed.to_owned());
        }
    };

    // Priority 1: inline backticked spans (`Registry::language_for_path`, `IRBuilderBase`, `OrderStore`).
    let mut rest = prompt;
    while let Some(a) = rest.find('`') {
        rest = &rest[a + 1..];
        if let Some(b) = rest.find('`') {
            let span = rest[..b].trim();
            rest = &rest[b + 1..];
            if !span.is_empty() && !span.contains('\n') && !span.contains(' ') {
                // Strip trailing `()` from `Foo::bar()`.
                let clean = span.trim_end_matches("()");
                if is_symbol_like(clean) {
                    push(clean.to_owned());
                }
            }
        } else {
            break;
        }
    }

    // Priority 2: qualified names (`Foo::bar`), CamelCase (`UnaryInstruction`), or snake_case (`language_for_path`).
    for raw in prompt.split(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';')) {
        let tok = raw.trim_matches(['.', ':', '!', '?', '*']).trim_end_matches("()");
        if tok.contains('/') || tok.len() < 4 || tok.len() > 80 {
            continue;
        }
        if (tok.contains("::") || is_camel_case(tok) || is_snake_ident(tok)) && is_symbol_like(tok) {
            push(tok.to_owned());
        }
    }

    out.truncate(12);
    out
}

fn is_symbol_like(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    // Reject pure file paths (unless `path::symbol`).
    if s.contains('/') && !s.contains("::") {
        return false;
    }
    // Reject flags like `--foo` or numbers.
    if s.starts_with('-') || s.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '/' | '-')) && s.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_camel_case(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_uppercase()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && s.chars().any(|c| c.is_ascii_lowercase())
        && s.chars().skip(1).any(|c| c.is_ascii_uppercase())
}

fn is_snake_ident(s: &str) -> bool {
    s.contains('_')
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
