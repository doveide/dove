//! Tier 1 Tree-sitter multi-language Code Graph IR.
//!
//! Parses a repository in parallel using `dove-agent`'s bundled Tree-sitter
//! grammars (Rust, TypeScript/TSX, JavaScript, Python, Go, C, C++) into one
//! normalized symbol + call + import + implementation graph.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};

use super::cache::{GraphCache, file_stat};
use crate::{guards::ast::Lang, tools::util};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymKind {
    Module,
    Struct,
    Enum,
    Interface,
    Trait,
    Class,
    Function,
    Method,
    Const,
    TypeAlias,
    Impl,
}

impl SymKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Module => "mod",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Interface => "interface",
            Self::Trait => "trait",
            Self::Class => "class",
            Self::Function => "fn",
            Self::Method => "method",
            Self::Const => "const",
            Self::TypeAlias => "type",
            Self::Impl => "impl",
        }
    }

    pub fn is_callable(self) -> bool {
        matches!(self, Self::Function | Self::Method)
    }

    pub fn is_type_like(self) -> bool {
        matches!(self, Self::Struct | Self::Enum | Self::Interface | Self::Trait | Self::Class | Self::TypeAlias)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallSite {
    pub callee: String,
    pub receiver: Option<String>,
    pub line: u32,
    #[serde(default)]
    pub is_dot_call: bool,
}

#[derive(Clone, Debug)]
pub struct Symbol {
    pub id: usize,
    pub name: String,
    pub qualified: String,
    pub container: Option<String>,
    pub kind: SymKind,
    pub(crate) lang: Lang,
    /// Project-relative slash-normalized path.
    pub rel_path: String,
    pub abs_path: PathBuf,
    /// 1-based inclusive line range.
    pub start_line: u32,
    pub end_line: u32,
    /// 0-based position of the symbol's identifier (for LSP requests).
    pub name_line: u32,
    pub name_col: u32,
    pub signature: String,
    pub doc: Option<String>,
    pub is_test: bool,
    /// Traits/interfaces/base classes this symbol implements or extends.
    pub implements: Vec<String>,
    /// For Go interfaces: required method names.
    pub interface_methods: Vec<String>,
    /// Call sites inside this symbol's body.
    pub calls: Vec<CallSite>,
    /// Type names referenced in signature/body (for struct/type impact).
    pub type_refs: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub(crate) lang: Lang,
    pub hash: u64,
    /// Hash of public/exported interface declarations only (signatures, types,
    /// traits, methods) — invariant under private implementation body edits for
    /// early-cutoff verification invalidation.
    pub interface_hash: u64,
    pub imports: Vec<String>,
    pub symbols: Vec<usize>,
}

pub struct RepoGraph {
    pub root: PathBuf,
    pub built_ms: u128,
    pub cached_files: usize,
    pub parsed_files: usize,
    pub files: Vec<FileEntry>,
    pub file_by_rel: HashMap<String, usize>,
    pub symbols: Vec<Symbol>,
    /// Lower-cased unqualified name -> symbol IDs.
    pub by_name: HashMap<String, Vec<usize>>,
    /// Lower-cased qualified name -> symbol IDs.
    pub by_qualified: HashMap<String, Vec<usize>>,
    /// For each symbol ID, resolved approx outgoing calls: (target_sym_id, call_line).
    pub approx_callees: Vec<Vec<(usize, u32)>>,
    /// For each symbol ID, resolved approx incoming callers: (caller_sym_id, call_line).
    pub approx_callers: Vec<Vec<(usize, u32)>>,
    /// Trait/interface/base name (exact) -> implementing/extending symbol IDs.
    pub implementors: HashMap<String, Vec<usize>>,
    /// File rel_path -> imported file rel_paths (approx module dep edges).
    pub file_deps: HashMap<String, Vec<String>>,
    /// Reverse file deps: file rel_path -> files importing it.
    pub file_rdeps: HashMap<String, Vec<String>>,
}

impl RepoGraph {
    /// Read a trimmed 1-line source snippet (at most 100 chars) at 1-based `line` of `rel_path`.
    pub fn snippet(&self, rel_path: &str, line_1based: u32) -> Option<String> {
        let &fidx = self.file_by_rel.get(rel_path)?;
        let raw = std::fs::read_to_string(&self.files[fidx].abs_path).ok()?;
        let line = raw.lines().nth(line_1based.saturating_sub(1) as usize)?.trim();
        if line.is_empty() {
            return None;
        }
        Some(if line.chars().count() > 96 { format!("{}…", line.chars().take(95).collect::<String>()) } else { line.to_owned() })
    }
}

struct CachedGraph {
    graph: Arc<RepoGraph>,
    built_at: Instant,
}

static CACHE: LazyLock<Mutex<HashMap<(PathBuf, Option<String>), CachedGraph>>> = LazyLock::new(Mutex::default);

/// Noise method/function names that shouldn't fan out across unrelated types
/// unless receiver or file locality disambiguates them.
const COMMON_NOISE: &[&str] = &[
    "new",
    "default",
    "clone",
    "copy",
    "len",
    "is_empty",
    "clear",
    "get",
    "set",
    "insert",
    "remove",
    "contains",
    "push",
    "pop",
    "extend",
    "iter",
    "into_iter",
    "map",
    "filter",
    "collect",
    "unwrap",
    "expect",
    "ok",
    "err",
    "some",
    "none",
    "from",
    "into",
    "as_ref",
    "as_str",
    "to_string",
    "to_owned",
    "fmt",
    "eq",
    "ne",
    "cmp",
    "hash",
    "drop",
    "read",
    "write",
    "open",
    "close",
    "next",
    "first",
    "last",
    "find",
    "any",
    "all",
    "sort",
    "join",
    "split",
    "trim",
    "format",
    "println",
    "eprintln",
    "print",
    "log",
    "debug",
    "info",
    "warn",
    "error",
    "trace",
    "assert",
    "assert_eq",
    "assert_ne",
    "panic",
    "todo",
    "unreachable",
    "append",
    "make",
    "delete",
    "cap",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "dict",
    "tuple",
    "range",
    "enumerate",
    "zip",
    "super",
    "type",
    "isinstance",
    "hasattr",
    "getattr",
    "setattr",
    "keys",
    "values",
    "items",
    "update",
    "add",
    "then",
    "catch",
    "finally",
    "forEach",
    "reduce",
    "slice",
    "splice",
    "indexOf",
    "includes",
    "startsWith",
    "endsWith",
    "toString",
    "valueOf",
    "entries",
    "assign",
    "stringify",
    "parse",
    "Error",
    "String",
    "Number",
    "Boolean",
];

pub fn get_or_build(root: &Path, force_refresh: bool) -> Arc<RepoGraph> {
    get_or_build_scoped(root, None, force_refresh)
}

/// Drop all in-memory cached graphs rooted at `root` (SQLite cache remains intact
/// so the next query incrementally re-parses only modified files).
pub fn invalidate(root: &Path) {
    let key_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    guard.retain(|(r, _), _| r != &key_root);
}

/// Build or fetch a cached graph for `root`, optionally restricted to a
/// subdirectory `scope` (crucial for 50k+ file monorepos like `llvm-project`
/// so querying `path="llvm/include/llvm/IR"` finishes in ~100ms instead of
/// parsing 78,000 files!).
pub fn get_or_build_scoped(root: &Path, scope: Option<&str>, force_refresh: bool) -> Arc<RepoGraph> {
    let key_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // Normalize scope to an existing directory prefix inside `root` if possible.
    let scope_dir: Option<String> = scope.and_then(|s| {
        let norm = s.trim().replace('\\', "/").trim_matches('/').to_owned();
        if norm.is_empty() {
            return None;
        }
        let cand = key_root.join(&norm);
        if cand.is_dir() {
            Some(norm)
        } else if cand.is_file() {
            cand.parent()
                .and_then(|p| p.strip_prefix(&key_root).ok())
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .filter(|r| !r.is_empty())
        } else {
            None
        }
    });
    let cache_key = (key_root.clone(), scope_dir.clone());
    if !force_refresh {
        let guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get(&cache_key)
            && entry.built_at.elapsed() < Duration::from_secs(120)
        {
            return entry.graph.clone();
        }
    }
    let graph = Arc::new(build_graph(&key_root, scope_dir.as_deref()));
    let mut guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    guard.insert(cache_key, CachedGraph { graph: graph.clone(), built_at: Instant::now() });
    graph
}

pub(crate) struct ParsedFile {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub lang: Lang,
    pub hash: u64,
    pub interface_hash: u64,
    pub imports: Vec<String>,
    pub symbols: Vec<Symbol>,
}

/// Max files parsed in one unscoped monorepo walk so massive repos (e.g.
/// 78k-file `llvm-project`) stay fast and memory-bounded unless scoped via `path`.
const MONOREPO_FILE_CAP: usize = 8_000;

fn build_graph(root: &Path, scope_dir: Option<&str>) -> RepoGraph {
    let started = Instant::now();
    let walk_root = match scope_dir {
        Some(sub) => root.join(sub),
        None => root.to_path_buf(),
    };
    let skip_heavy_tests = scope_dir.is_none() && crate::tools::graph::has_min_source_files(root, 3_000);

    let mut hit_cap = false;
    let mut paths: Vec<(PathBuf, Lang)> = Vec::new();
    let walker = WalkBuilder::new(&walk_root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .require_git(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if matches!(
                name.as_ref(),
                ".git" | "target" | "node_modules" | "vendor" | "dist" | "build" | ".worktrees" | "__pycache__" | ".venv" | "venv"
            ) {
                return false;
            }
            if skip_heavy_tests && matches!(name.as_ref(), "test" | "tests" | "unittests" | "benchmarks" | "third-party") {
                return false;
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();
        if let Some(mut lang) = Lang::of(path)
            && lang != Lang::Bash
        {
            // Parse `.h` headers with the C++ grammar (superset of C declarations)
            // so C++ projects using `.h` headers (like LLVM!) parse classes,
            // namespaces, inheritance, and methods cleanly.
            if lang == Lang::C && path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("h")) {
                lang = Lang::Cpp;
            }
            paths.push((path.to_path_buf(), lang));
            if scope_dir.is_none() && paths.len() >= MONOREPO_FILE_CAP {
                hit_cap = true;
                break;
            }
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));

    // Check persistent incremental SQLite cache keyed by (rel_path, mtime_ns, size).
    let mut db = GraphCache::open(root);
    let cached_rows = db.as_ref().map(|c| c.load_rows(scope_dir)).unwrap_or_default();

    let mut parsed_files: Vec<ParsedFile> = Vec::with_capacity(paths.len());
    let mut to_parse: Vec<(PathBuf, String, Lang, i64, i64)> = Vec::new();
    let mut live_paths: HashSet<String> = HashSet::with_capacity(paths.len());

    for (abs_path, lang) in paths {
        let rel_path = util::display_path(root, &abs_path);
        live_paths.insert(rel_path.clone());
        let (mtime_ns, size) = file_stat(&abs_path).unwrap_or((0, 0));
        if size > 2 * 1024 * 1024 {
            continue;
        }
        if let Some(row) = cached_rows.get(&rel_path)
            && row.mtime_ns == mtime_ns
            && row.size == size
            && row.lang == lang
            && let Some(pf) = GraphCache::decode_row(root, &rel_path, row)
        {
            parsed_files.push(pf);
            continue;
        }
        to_parse.push((abs_path, rel_path, lang, mtime_ns, size));
    }

    let cached_files_count = parsed_files.len();
    let mut newly_parsed_count = 0usize;

    if !to_parse.is_empty() {
        // Parse only cache-missed / modified files in parallel across worker threads.
        let freshly: Mutex<Vec<(ParsedFile, i64, i64)>> = Mutex::new(Vec::with_capacity(to_parse.len()));
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
        let chunk_size = to_parse.len().div_ceil(workers).max(1);
        std::thread::scope(|scope| {
            for chunk in to_parse.chunks(chunk_size) {
                let freshly = &freshly;
                scope.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    let mut parser = tree_sitter::Parser::new();
                    for (abs_path, rel_path, lang, mtime_ns, size) in chunk {
                        let Ok(raw) = std::fs::read_to_string(abs_path) else { continue };
                        if raw.len() > 2 * 1024 * 1024 {
                            continue;
                        }
                        let text = util::normalize_to_lf(&raw);
                        let hash = xxhash_rust::xxh64::xxh64(text.as_bytes(), 0);
                        if let Some(pf) = parse_file(&mut parser, *lang, abs_path, rel_path, &text, hash) {
                            local.push((pf, *mtime_ns, *size));
                        }
                    }
                    freshly.lock().unwrap_or_else(PoisonError::into_inner).extend(local);
                });
            }
        });
        let fresh_vec = freshly.into_inner().unwrap_or_else(PoisonError::into_inner);
        newly_parsed_count = fresh_vec.len();

        if let Some(cache) = db.as_mut() {
            let stale_keys: Vec<String> = if scope_dir.is_none() && !hit_cap {
                cached_rows.keys().filter(|k| !live_paths.contains(*k)).cloned().collect()
            } else {
                Vec::new()
            };
            let refs: Vec<(&ParsedFile, i64, i64)> = fresh_vec.iter().map(|(pf, m, s)| (pf, *m, *s)).collect();
            cache.upsert_and_prune(&refs, if scope_dir.is_none() && !hit_cap { Some(&live_paths) } else { None }, &stale_keys);
        }
        parsed_files.extend(fresh_vec.into_iter().map(|(pf, _, _)| pf));
    } else if let Some(cache) = db.as_mut()
        && scope_dir.is_none()
        && !hit_cap
    {
        let stale_keys: Vec<String> = cached_rows.keys().filter(|k| !live_paths.contains(*k)).cloned().collect();
        if !stale_keys.is_empty() {
            cache.upsert_and_prune(&[], Some(&live_paths), &stale_keys);
        }
    }

    parsed_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut files = Vec::with_capacity(parsed_files.len());
    let mut file_by_rel = HashMap::with_capacity(parsed_files.len());
    let mut symbols = Vec::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_qualified: HashMap<String, Vec<usize>> = HashMap::new();
    let mut implementors: HashMap<String, Vec<usize>> = HashMap::new();

    for pf in parsed_files {
        let file_idx = files.len();
        let mut sym_ids = Vec::with_capacity(pf.symbols.len());
        for mut sym in pf.symbols {
            let id = symbols.len();
            sym.id = id;
            by_name.entry(sym.name.to_lowercase()).or_default().push(id);
            by_qualified.entry(sym.qualified.to_lowercase()).or_default().push(id);
            for target in &sym.implements {
                implementors.entry(target.clone()).or_default().push(id);
            }
            sym_ids.push(id);
            symbols.push(sym);
        }
        file_by_rel.insert(pf.rel_path.clone(), file_idx);
        files.push(FileEntry {
            rel_path: pf.rel_path,
            abs_path: pf.abs_path,
            lang: pf.lang,
            hash: pf.hash,
            interface_hash: pf.interface_hash,
            imports: pf.imports,
            symbols: sym_ids,
        });
    }

    // Go structural interface matching: match structs whose method set is a superset of an interface's methods.
    resolve_go_structural_interfaces(&mut symbols, &mut implementors);

    // Build file-level import dependency edges.
    let (file_deps, file_rdeps) = resolve_file_deps(&files);

    // Resolve approx call edges.
    let (approx_callees, approx_callers) = resolve_calls(&symbols, &by_name, &file_deps);

    RepoGraph {
        root: root.to_path_buf(),
        built_ms: started.elapsed().as_millis(),
        cached_files: cached_files_count,
        parsed_files: newly_parsed_count,
        files,
        file_by_rel,
        symbols,
        by_name,
        by_qualified,
        approx_callees,
        approx_callers,
        implementors,
        file_deps,
        file_rdeps,
    }
}

/// Replace C/C++ visibility/export macros (like `LLVM_ABI` or `class MYLIB_API Foo`)
/// with identical-byte-length ASCII spaces before Tree-sitter parses, preserving
/// 100% exact line numbers, column numbers, and byte offsets.
fn scrub_cpp_export_macros(text: &str) -> Cow<'_, str> {
    const KNOWN_MACROS: &[&str] = &["LLVM_ABI_FOR_TEST", "LLVM_EXTERNAL_VISIBILITY", "LLVM_C_ABI", "LLVM_ABI"];
    let has_known = KNOWN_MACROS.iter().any(|m| text.contains(m));
    let has_class_kw = text.contains("class ") || text.contains("struct ");
    if !has_known && !has_class_kw {
        return Cow::Borrowed(text);
    }

    let bytes = text.as_bytes();
    let mut out: Option<Vec<u8>> = None;

    // 1. Blank out known standalone export macros on word boundaries.
    if has_known {
        let buf = out.get_or_insert_with(|| bytes.to_vec());
        for &mac in KNOWN_MACROS {
            let mb = mac.as_bytes();
            let mut pos = 0;
            while pos + mb.len() <= buf.len() {
                if let Some(rel) = find_subslice(&buf[pos..], mb) {
                    let start = pos + rel;
                    let end = start + mb.len();
                    let before_ok = start == 0 || !is_ident_byte(buf[start - 1]);
                    let after_ok = end == buf.len() || !is_ident_byte(buf[end]);
                    if before_ok && after_ok {
                        for b in &mut buf[start..end] {
                            *b = b' ';
                        }
                    }
                    pos = end;
                } else {
                    break;
                }
            }
        }
    }

    // 2. Blank out generic `class <ALL_CAPS_MACRO> <Ident> ({ | : | final)` patterns.
    if has_class_kw {
        let src = out.as_deref().unwrap_or(bytes);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for kw in [b"class ".as_slice(), b"struct ".as_slice()] {
            let mut pos = 0;
            while pos + kw.len() < src.len() {
                let Some(rel) = find_subslice(&src[pos..], kw) else { break };
                let kw_start = pos + rel;
                let before_ok = kw_start == 0 || !is_ident_byte(src[kw_start - 1]);
                let mut i = kw_start + kw.len();
                pos = i;
                if !before_ok {
                    continue;
                }
                while i < src.len() && (src[i] == b' ' || src[i] == b'\t') {
                    i += 1;
                }
                let m_start = i;
                while i < src.len() && is_ident_byte(src[i]) {
                    i += 1;
                }
                let m_end = i;
                if m_end - m_start < 3 {
                    continue;
                }
                let mac = &src[m_start..m_end];
                let all_caps = mac[0].is_ascii_uppercase()
                    && mac.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
                    && mac.contains(&b'_');
                if !all_caps {
                    continue;
                }
                while i < src.len() && (src[i] == b' ' || src[i] == b'\t') {
                    i += 1;
                }
                let n_start = i;
                while i < src.len() && is_ident_byte(src[i]) {
                    i += 1;
                }
                let n_end = i;
                if n_end <= n_start || &src[n_start..n_end] == b"final" {
                    continue;
                }
                while i < src.len() && (src[i] == b' ' || src[i] == b'\t' || src[i] == b'\n') {
                    i += 1;
                }
                if i < src.len() && (src[i] == b'{' || src[i] == b':' || src[i..].starts_with(b"final")) {
                    ranges.push((m_start, m_end));
                }
            }
        }
        if !ranges.is_empty() {
            let buf = out.get_or_insert_with(|| bytes.to_vec());
            for (s, e) in ranges {
                for b in &mut buf[s..e] {
                    *b = b' ';
                }
            }
        }
    }

    match out {
        Some(buf) => Cow::Owned(String::from_utf8(buf).unwrap_or_else(|_| text.to_owned())),
        None => Cow::Borrowed(text),
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_file(parser: &mut tree_sitter::Parser, lang: Lang, abs_path: &Path, rel_path: &str, text: &str, hash: u64) -> Option<ParsedFile> {
    parser.set_language(&lang.ts()).ok()?;
    let parse_src: Cow<'_, str> = if matches!(lang, Lang::C | Lang::Cpp) { scrub_cpp_export_macros(text) } else { Cow::Borrowed(text) };
    let tree = parser.parse(parse_src.as_ref(), None)?;
    let lines: Vec<&str> = text.lines().collect();
    let file_is_test = is_test_path(rel_path);

    let mut imports = Vec::new();
    let mut symbols = Vec::new();
    let mut ctx = WalkCtx {
        lang,
        abs_path,
        rel_path,
        text: parse_src.as_ref(),
        lines: &lines,
        file_is_test,
        in_test_mod: false,
        containers: Vec::new(),
        imports: &mut imports,
        symbols: &mut symbols,
    };
    walk_node(&mut ctx, tree.root_node());
    let interface_hash = compute_interface_hash(&symbols);

    Some(ParsedFile { rel_path: rel_path.to_owned(), abs_path: abs_path.to_path_buf(), lang, hash, interface_hash, imports, symbols })
}

/// Deterministic hash of a file's public/exported surface (signatures, type
/// declarations, trait impls, and interface method sets — excluding line numbers
/// and private function bodies) for AgentSQL-style early-cutoff invalidation.
pub(crate) fn compute_interface_hash(symbols: &[Symbol]) -> u64 {
    let mut buf = String::new();
    for s in symbols {
        if s.is_test {
            continue;
        }
        // Skip clearly file-private functions in Rust/C/C++ so internal refactors early-cutoff.
        let sig = s.signature.trim();
        let is_private_fn = match s.lang {
            Lang::Rust => s.kind == SymKind::Function && !sig.starts_with("pub ") && !sig.starts_with("pub("),
            Lang::C | Lang::Cpp => s.kind == SymKind::Function && sig.starts_with("static "),
            _ => false,
        };
        if is_private_fn {
            continue;
        }
        buf.push_str(s.kind.label());
        buf.push('|');
        buf.push_str(&s.qualified);
        buf.push('|');
        buf.push_str(sig);
        for imp in &s.implements {
            buf.push('|');
            buf.push_str(imp);
        }
        for im in &s.interface_methods {
            buf.push('|');
            buf.push_str(im);
        }
        buf.push('\n');
    }
    xxhash_rust::xxh64::xxh64(buf.as_bytes(), 0x9e37_79b9_7f4a_7c15)
}

struct WalkCtx<'a> {
    lang: Lang,
    abs_path: &'a Path,
    rel_path: &'a str,
    text: &'a str,
    lines: &'a [&'a str],
    file_is_test: bool,
    in_test_mod: bool,
    containers: Vec<String>,
    imports: &'a mut Vec<String>,
    symbols: &'a mut Vec<Symbol>,
}

fn is_test_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    lower.ends_with("_test.go")
        || lower.ends_with("_test.rs")
        || lower.ends_with("/tests.rs")
        || lower == "tests.rs"
        || lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".test.js")
        || lower.ends_with(".spec.js")
        || lower.contains("/test_")
        || lower.starts_with("test_")
        || lower.ends_with("_test.py")
        || lower.ends_with("_test.cpp")
        || lower.ends_with("_test.cc")
}

fn txt<'a>(node: tree_sitter::Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

fn walk_node(ctx: &mut WalkCtx<'_>, node: tree_sitter::Node<'_>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let kind = child.kind();

        // Collect imports.
        if is_import_node(ctx.lang, kind) {
            extract_imports(ctx.lang, child, ctx.text, ctx.imports);
            continue;
        }

        // Handle Rust `#[cfg(test)] mod tests { ... }`.
        let prev_test_mod = ctx.in_test_mod;
        if ctx.lang == Lang::Rust && kind == "mod_item" && has_test_attr(child, ctx.text) {
            ctx.in_test_mod = true;
        }

        // Handle Rust `impl Trait for Type { ... }` and `impl Type { ... }`.
        if ctx.lang == Lang::Rust && kind == "impl_item" {
            handle_rust_impl(ctx, child);
            ctx.in_test_mod = prev_test_mod;
            continue;
        }

        // Handle JS/TS test calls at top-level: `describe(...)`, `it(...)`, `test(...)`.
        if matches!(ctx.lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript)
            && kind == "expression_statement"
            && ctx.file_is_test
            && try_extract_js_test(ctx, child)
        {
            continue;
        }

        if let Some((sym_kind, name, name_node)) = extract_definition(ctx.lang, child, ctx.text) {
            let mut extra_container: Option<String> = None;
            let (clean_name, mut container) = if ctx.lang == Lang::Go && kind == "method_declaration" {
                let recv = go_receiver_type(child, ctx.text);
                extra_container = recv.clone();
                (name, recv)
            } else if let Some((outer, inner)) = name.rsplit_once("::") {
                (inner.to_owned(), Some(outer.to_owned()))
            } else {
                (name, ctx.containers.last().cloned())
            };
            if container.is_none() {
                container = extra_container;
            }
            let qualified = match &container {
                Some(c) => format!("{c}::{clean_name}"),
                None => clean_name.clone(),
            };

            let start_line = child.start_position().row as u32 + 1;
            let end_line = child.end_position().row as u32 + 1;
            let name_line = name_node.start_position().row as u32;
            let name_col = name_node.start_position().column as u32;
            let signature = extract_signature(ctx.lines, start_line as usize);
            let doc = extract_doc_comment(child, ctx.text);

            let is_test = detect_is_test(ctx.lang, sym_kind, &clean_name, child, ctx.text, ctx.file_is_test || ctx.in_test_mod);
            let implements = extract_implements(ctx.lang, child, ctx.text);
            let interface_methods = if ctx.lang == Lang::Go && sym_kind == SymKind::Interface {
                extract_go_interface_methods(child, ctx.text)
            } else {
                Vec::new()
            };

            let is_proto_decl = matches!(kind, "field_declaration" | "declaration");
            let (calls, type_refs) = if sym_kind.is_callable() && !is_proto_decl {
                extract_body_refs(ctx.lang, child, ctx.text)
            } else {
                (Vec::new(), extract_type_refs(ctx.lang, child, ctx.text))
            };

            ctx.symbols.push(Symbol {
                id: 0,
                name: clean_name.clone(),
                qualified,
                container,
                kind: sym_kind,
                lang: ctx.lang,
                rel_path: ctx.rel_path.to_owned(),
                abs_path: ctx.abs_path.to_path_buf(),
                start_line,
                end_line,
                name_line,
                name_col,
                signature,
                doc,
                is_test,
                implements,
                interface_methods,
                calls,
                type_refs,
            });

            // Recurse into containers (classes, structs, traits, modules, namespaces) to find nested methods/defs.
            if matches!(sym_kind, SymKind::Class | SymKind::Struct | SymKind::Trait | SymKind::Interface | SymKind::Module | SymKind::Enum)
            {
                ctx.containers.push(clean_name);
                walk_node(ctx, child);
                ctx.containers.pop();
            }
            ctx.in_test_mod = prev_test_mod;
            continue;
        }

        walk_node(ctx, child);
        ctx.in_test_mod = prev_test_mod;
    }
}

fn handle_rust_impl(ctx: &mut WalkCtx<'_>, node: tree_sitter::Node<'_>) {
    let Some(ty_node) = node.child_by_field_name("type") else {
        walk_node(ctx, node);
        return;
    };
    let ty_name = strip_generics(txt(ty_node, ctx.text));
    let trait_name = node.child_by_field_name("trait").map(|t| strip_generics(txt(t, ctx.text)));

    if let Some(tr) = &trait_name {
        let start_line = node.start_position().row as u32 + 1;
        let end_line = node.end_position().row as u32 + 1;
        ctx.symbols.push(Symbol {
            id: 0,
            name: ty_name.clone(),
            qualified: format!("impl {tr} for {ty_name}"),
            container: Some(tr.clone()),
            kind: SymKind::Impl,
            lang: Lang::Rust,
            rel_path: ctx.rel_path.to_owned(),
            abs_path: ctx.abs_path.to_path_buf(),
            start_line,
            end_line,
            name_line: ty_node.start_position().row as u32,
            name_col: ty_node.start_position().column as u32,
            signature: extract_signature(ctx.lines, start_line as usize),
            doc: extract_doc_comment(node, ctx.text),
            is_test: ctx.file_is_test || ctx.in_test_mod,
            implements: vec![tr.clone()],
            interface_methods: Vec::new(),
            calls: Vec::new(),
            type_refs: vec![tr.clone(), ty_name.clone()],
        });
    }

    ctx.containers.push(ty_name);
    walk_node(ctx, node);
    ctx.containers.pop();
}

fn try_extract_js_test(ctx: &mut WalkCtx<'_>, stmt: tree_sitter::Node<'_>) -> bool {
    let Some(call) = stmt.named_child(0).filter(|c| c.kind() == "call_expression") else { return false };
    let Some(func) = call.child_by_field_name("function") else { return false };
    let fname = txt(func, ctx.text).trim();
    if !matches!(fname, "it" | "test" | "describe") {
        return false;
    }
    let Some(args) = call.child_by_field_name("arguments") else { return false };
    let test_label = args
        .named_child(0)
        .map(|n| txt(n, ctx.text).trim_matches(|c| c == '"' || c == '\'' || c == '`').to_owned())
        .unwrap_or_else(|| fname.to_owned());
    if fname == "describe" {
        ctx.containers.push(test_label);
        walk_node(ctx, args);
        ctx.containers.pop();
        return true;
    }
    let container = ctx.containers.last().cloned();
    let qualified = match &container {
        Some(c) => format!("{c}::{test_label}"),
        None => test_label.clone(),
    };
    let (calls, type_refs) = extract_body_refs(ctx.lang, call, ctx.text);
    ctx.symbols.push(Symbol {
        id: 0,
        name: test_label,
        qualified,
        container,
        kind: SymKind::Function,
        lang: ctx.lang,
        rel_path: ctx.rel_path.to_owned(),
        abs_path: ctx.abs_path.to_path_buf(),
        start_line: call.start_position().row as u32 + 1,
        end_line: call.end_position().row as u32 + 1,
        name_line: func.start_position().row as u32,
        name_col: func.start_position().column as u32,
        signature: extract_signature(ctx.lines, call.start_position().row + 1),
        doc: None,
        is_test: true,
        implements: Vec::new(),
        interface_methods: Vec::new(),
        calls,
        type_refs,
    });
    true
}

fn extract_definition<'t>(lang: Lang, node: tree_sitter::Node<'t>, text: &str) -> Option<(SymKind, String, tree_sitter::Node<'t>)> {
    let kind = node.kind();
    let sym_kind = match (lang, kind) {
        (Lang::Rust, "function_item" | "function_signature_item") => {
            if is_inside_impl_or_trait(node) {
                SymKind::Method
            } else {
                SymKind::Function
            }
        }
        (Lang::Rust, "struct_item") => SymKind::Struct,
        (Lang::Rust, "enum_item") => SymKind::Enum,
        (Lang::Rust, "trait_item") => SymKind::Trait,
        (Lang::Rust, "mod_item") => SymKind::Module,
        (Lang::Rust, "type_item") => SymKind::TypeAlias,
        (Lang::Rust, "const_item" | "static_item") => SymKind::Const,

        (Lang::Go, "function_declaration") => SymKind::Function,
        (Lang::Go, "method_declaration") => SymKind::Method,
        (Lang::Go, "type_spec") => {
            let ty = node.child_by_field_name("type");
            match ty.map(|t| t.kind()) {
                Some("interface_type") => SymKind::Interface,
                Some("struct_type") => SymKind::Struct,
                _ => SymKind::TypeAlias,
            }
        }

        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "function_declaration" | "generator_function_declaration") => SymKind::Function,
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "method_definition") => SymKind::Method,
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "class_declaration" | "abstract_class_declaration") => SymKind::Class,
        (Lang::TypeScript | Lang::Tsx, "interface_declaration") => SymKind::Interface,
        (Lang::TypeScript | Lang::Tsx, "type_alias_declaration") => SymKind::TypeAlias,
        (Lang::TypeScript | Lang::Tsx, "enum_declaration") => SymKind::Enum,
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "variable_declarator") => {
            let val = node.child_by_field_name("value")?;
            if matches!(val.kind(), "arrow_function" | "function_expression" | "function") {
                SymKind::Function
            } else {
                return None;
            }
        }

        (Lang::Python, "function_definition") => {
            if is_inside_class(node) {
                SymKind::Method
            } else {
                SymKind::Function
            }
        }
        (Lang::Python, "class_definition") => SymKind::Class,

        (Lang::C | Lang::Cpp, "function_definition") => {
            if is_inside_cpp_class(node) {
                SymKind::Method
            } else {
                SymKind::Function
            }
        }
        (Lang::C | Lang::Cpp, "field_declaration") if is_inside_cpp_class(node) && has_c_function_declarator(node) => SymKind::Method,
        (Lang::C | Lang::Cpp, "declaration") if !is_inside_cpp_class(node) && has_c_function_declarator(node) => SymKind::Function,
        (Lang::C | Lang::Cpp, "struct_specifier") if node.child_by_field_name("body").is_some() => SymKind::Struct,
        (Lang::C | Lang::Cpp, "enum_specifier") if node.child_by_field_name("body").is_some() => SymKind::Enum,
        (Lang::Cpp, "class_specifier") if node.child_by_field_name("body").is_some() => SymKind::Class,
        (Lang::Cpp, "namespace_definition") => SymKind::Module,
        _ => return None,
    };

    if matches!(lang, Lang::C | Lang::Cpp) && matches!(kind, "function_definition" | "field_declaration" | "declaration") {
        let decl = node.child_by_field_name("declarator")?;
        let (name, leaf) = unwrap_c_declarator(decl, text)?;
        if name.is_empty() {
            return None;
        }
        return Some((sym_kind, name, leaf));
    }

    let name_node = node.child_by_field_name("name")?;
    let name = txt(name_node, text).trim().to_owned();
    if name.is_empty() {
        return None;
    }
    Some((sym_kind, name, name_node))
}

fn is_inside_impl_or_trait(node: tree_sitter::Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "impl_item" | "trait_item") {
            return true;
        }
        cur = p.parent();
    }
    false
}

fn is_inside_class(node: tree_sitter::Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if p.kind() == "class_definition" {
            return true;
        }
        if p.kind() == "function_definition" {
            return false;
        }
        cur = p.parent();
    }
    false
}

fn is_inside_cpp_class(node: tree_sitter::Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "class_specifier" | "struct_specifier") {
            return true;
        }
        cur = p.parent();
    }
    false
}

/// True if a C/C++ `field_declaration` or `declaration` contains a `function_declarator`
/// (e.g. `Value *CreateAdd(...);`, `LLVMContext &getContext() const;`).
fn has_c_function_declarator(node: tree_sitter::Node<'_>) -> bool {
    let Some(mut cur) = node.child_by_field_name("declarator") else { return false };
    for _ in 0..8 {
        match cur.kind() {
            "function_declarator" => return true,
            "pointer_declarator" | "parenthesized_declarator" | "attributed_declarator" => {
                if let Some(inner) = cur.child_by_field_name("declarator") {
                    cur = inner;
                } else {
                    return false;
                }
            }
            "reference_declarator" => {
                let mut cursor = cur.walk();
                let next = cur.named_children(&mut cursor).find(|ch| {
                    matches!(ch.kind(), "function_declarator" | "pointer_declarator" | "reference_declarator" | "parenthesized_declarator")
                });
                let Some(inner) = next else { return false };
                cur = inner;
            }
            _ => return false,
        }
    }
    false
}

/// Recursively unwrap C/C++ declarators (`reference_declarator`, `pointer_declarator`,
/// `function_declarator`, `template_function`, `qualified_identifier`, etc.) so
/// `LLVMContext &getContext() const` extracts cleanly as `getContext` instead of
/// `&getContext() const`.
fn unwrap_c_declarator<'t>(node: tree_sitter::Node<'t>, text: &str) -> Option<(String, tree_sitter::Node<'t>)> {
    match node.kind() {
        "identifier" | "field_identifier" | "destructor_name" | "operator_name" => Some((txt(node, text).trim().to_owned(), node)),
        "qualified_identifier" => {
            let scope = node.child_by_field_name("scope").map(|s| strip_generics(txt(s, text)));
            let name_node = node.child_by_field_name("name")?;
            let (inner_name, leaf) = unwrap_c_declarator(name_node, text)?;
            let full = match scope.filter(|s| !s.is_empty()) {
                Some(sc) => format!("{sc}::{inner_name}"),
                None => inner_name,
            };
            Some((full, leaf))
        }
        "template_function" => {
            let name_node = node.child_by_field_name("name")?;
            unwrap_c_declarator(name_node, text)
        }
        "function_declarator" | "pointer_declarator" | "parenthesized_declarator" | "attributed_declarator" => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                unwrap_c_declarator(inner, text)
            } else {
                let mut cursor = node.walk();
                for ch in node.named_children(&mut cursor) {
                    if let Some(res) = unwrap_c_declarator(ch, text) {
                        return Some(res);
                    }
                }
                None
            }
        }
        "reference_declarator" => {
            let mut cursor = node.walk();
            for ch in node.named_children(&mut cursor) {
                if matches!(
                    ch.kind(),
                    "function_declarator"
                        | "pointer_declarator"
                        | "reference_declarator"
                        | "parenthesized_declarator"
                        | "attributed_declarator"
                        | "identifier"
                        | "field_identifier"
                        | "qualified_identifier"
                        | "destructor_name"
                        | "operator_name"
                        | "template_function"
                ) && let Some(res) = unwrap_c_declarator(ch, text)
                {
                    return Some(res);
                }
            }
            None
        }
        _ => None,
    }
}

fn go_receiver_type(node: tree_sitter::Node<'_>, text: &str) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    let raw = txt(recv, text);
    // e.g. `(s *OrderService)` -> `OrderService`
    let inner = raw.trim().trim_start_matches('(').trim_end_matches(')');
    let ty = inner.split_whitespace().last()?;
    Some(strip_generics(ty.trim_start_matches('*')))
}

fn extract_go_interface_methods(node: tree_sitter::Node<'_>, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(ty) = node.child_by_field_name("type") else { return out };
    let mut stack = vec![ty];
    while let Some(n) = stack.pop() {
        if n.kind() == "method_elem" || n.kind() == "method_spec" {
            if let Some(name) = n.child_by_field_name("name") {
                out.push(txt(name, text).trim().to_owned());
            }
            continue;
        }
        let mut cursor = n.walk();
        for ch in n.named_children(&mut cursor) {
            stack.push(ch);
        }
    }
    out
}

fn extract_implements(lang: Lang, node: tree_sitter::Node<'_>, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    match lang {
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => {
            let mut cursor = node.walk();
            for ch in node.named_children(&mut cursor) {
                if ch.kind() == "class_heritage" || ch.kind() == "extends_type_clause" {
                    let raw = txt(ch, text);
                    for part in raw.split([',', ' ', '\t', '\n', '{']) {
                        let tok = strip_generics(part.trim());
                        if !tok.is_empty() && !matches!(tok.as_str(), "implements" | "extends") {
                            out.push(tok);
                        }
                    }
                }
            }
        }
        Lang::Python => {
            if let Some(supers) = node.child_by_field_name("superclasses") {
                let mut cursor = supers.walk();
                for ch in supers.named_children(&mut cursor) {
                    if ch.kind() == "keyword_argument" {
                        continue;
                    }
                    let raw = strip_generics(txt(ch, text).trim());
                    let base = raw.rsplit('.').next().unwrap_or(&raw).to_owned();
                    if !base.is_empty() && !matches!(base.as_str(), "object" | "ABC" | "Protocol") {
                        out.push(base);
                    }
                }
            }
        }
        Lang::Cpp => {
            let mut cursor = node.walk();
            for ch in node.named_children(&mut cursor) {
                if ch.kind() == "base_class_clause" {
                    let raw = txt(ch, text).trim_start_matches(':');
                    for item in raw.split(',') {
                        let tok = item
                            .split_whitespace()
                            .rfind(|w| !matches!(*w, "public" | "private" | "protected" | "virtual"))
                            .map(strip_generics)
                            .unwrap_or_default();
                        if !tok.is_empty() {
                            out.push(tok);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn has_test_attr(node: tree_sitter::Node<'_>, text: &str) -> bool {
    let mut prev = node.prev_named_sibling();
    while let Some(sib) = prev {
        if sib.kind() == "attribute_item" {
            let attr = txt(sib, text);
            if attr.contains("test") {
                return true;
            }
            prev = sib.prev_named_sibling();
        } else {
            break;
        }
    }
    false
}

fn detect_is_test(lang: Lang, kind: SymKind, name: &str, node: tree_sitter::Node<'_>, text: &str, in_test_scope: bool) -> bool {
    if !kind.is_callable() {
        return false;
    }
    match lang {
        Lang::Rust => has_test_attr(node, text),
        Lang::Go => name.starts_with("Test") || name.starts_with("Benchmark"),
        Lang::Python => name.starts_with("test_"),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => in_test_scope && (name.starts_with("test") || name.contains("Test")),
        Lang::C | Lang::Cpp => name.starts_with("test_") || name.starts_with("Test") || in_test_scope,
        Lang::Bash => false,
    }
}

fn is_import_node(lang: Lang, kind: &str) -> bool {
    match lang {
        Lang::Rust => kind == "use_declaration",
        Lang::Go => kind == "import_declaration",
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => kind == "import_statement",
        Lang::Python => matches!(kind, "import_statement" | "import_from_statement"),
        Lang::C | Lang::Cpp => kind == "preproc_include",
        Lang::Bash => false,
    }
}

fn extract_imports(lang: Lang, node: tree_sitter::Node<'_>, text: &str, out: &mut Vec<String>) {
    let raw = txt(node, text);
    match lang {
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript | Lang::Go | Lang::C | Lang::Cpp => {
            for quote in ['"', '\'', '<'] {
                let close = if quote == '<' { '>' } else { quote };
                let mut rest = raw;
                while let Some(a) = rest.find(quote) {
                    rest = &rest[a + 1..];
                    if let Some(b) = rest.find(close) {
                        let s = rest[..b].trim();
                        if !s.is_empty() {
                            out.push(s.to_owned());
                        }
                        rest = &rest[b + 1..];
                    } else {
                        break;
                    }
                }
            }
        }
        Lang::Rust => {
            let trimmed = raw.trim().trim_start_matches("pub ").trim_start_matches("use ").trim_end_matches(';').trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
        Lang::Python => {
            let trimmed = raw.trim();
            if let Some(rest) = trimmed.strip_prefix("from ") {
                if let Some((module, _)) = rest.split_once(" import ") {
                    out.push(module.trim().to_owned());
                }
            } else if let Some(rest) = trimmed.strip_prefix("import ") {
                for item in rest.split(',') {
                    let mod_name = item.split_whitespace().next().unwrap_or_default().trim();
                    if !mod_name.is_empty() {
                        out.push(mod_name.to_owned());
                    }
                }
            }
        }
        Lang::Bash => {}
    }
}

fn extract_body_refs(lang: Lang, node: tree_sitter::Node<'_>, text: &str) -> (Vec<CallSite>, Vec<String>) {
    let mut calls = Vec::new();
    let mut types = HashSet::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        if matches!(kind, "call_expression" | "call" | "macro_invocation") {
            if let Some(cs) = parse_call_site(lang, n, text) {
                calls.push(cs);
            }
            if lang == Lang::Rust && kind == "macro_invocation" {
                extract_rust_macro_calls(n, text, &mut calls);
            }
        } else if matches!(kind, "type_identifier" | "scoped_type_identifier") {
            let t = strip_generics(txt(n, text));
            let base = t.rsplit("::").next().unwrap_or(&t).to_owned();
            if base.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                types.insert(base);
            }
        }
        let mut cursor = n.walk();
        for ch in n.named_children(&mut cursor) {
            // Skip nested function definitions so inner calls belong to the inner symbol if extracted.
            if n != node && matches!(ch.kind(), "function_item" | "function_definition" | "function_declaration") {
                continue;
            }
            stack.push(ch);
        }
    }
    calls.sort_by_key(|c| c.line);
    let mut type_vec: Vec<String> = types.into_iter().collect();
    type_vec.sort();
    (calls, type_vec)
}

fn extract_type_refs(_lang: Lang, node: tree_sitter::Node<'_>, text: &str) -> Vec<String> {
    let mut types = HashSet::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "type_identifier" | "scoped_type_identifier") {
            let t = strip_generics(txt(n, text));
            let base = t.rsplit("::").next().unwrap_or(&t).to_owned();
            if base.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                types.insert(base);
            }
        }
        let mut cursor = n.walk();
        for ch in n.named_children(&mut cursor) {
            stack.push(ch);
        }
    }
    let mut out: Vec<String> = types.into_iter().collect();
    out.sort();
    out
}

fn parse_call_site(lang: Lang, node: tree_sitter::Node<'_>, text: &str) -> Option<CallSite> {
    let line = node.start_position().row as u32 + 1;
    let func = node.child_by_field_name("function").or_else(|| node.child_by_field_name("macro"))?;
    let raw = txt(func, text).trim();
    if raw.is_empty() || raw.len() > 160 {
        return None;
    }
    let is_dot_call = matches!(func.kind(), "field_expression" | "member_expression" | "selector_expression" | "attribute");
    let (receiver, callee) = match func.kind() {
        // Rust `self.foo`, `a.b.foo`, `obj.bar`
        "field_expression" | "member_expression" | "selector_expression" | "attribute" => {
            let field = func
                .child_by_field_name("field")
                .or_else(|| func.child_by_field_name("property"))
                .or_else(|| func.child_by_field_name("attribute"))?;
            let obj = func
                .child_by_field_name("value")
                .or_else(|| func.child_by_field_name("object"))
                .or_else(|| func.child_by_field_name("operand"))
                .or_else(|| func.child_by_field_name("argument"));
            let recv = obj.map(|o| clean_receiver(txt(o, text)));
            (recv.filter(|r| !r.is_empty()), txt(field, text).trim().to_owned())
        }
        // Rust `Gateway::resolve`, C++ `Foo::bar`
        "scoped_identifier" | "qualified_identifier" => {
            let clean = raw.split('<').next().unwrap_or(raw).trim();
            if let Some((prefix, name)) = clean.rsplit_once("::") {
                let recv = prefix.rsplit("::").next().unwrap_or(prefix).trim().to_owned();
                (Some(recv), name.trim().to_owned())
            } else {
                (None, clean.to_owned())
            }
        }
        "generic_function" => {
            let inner = func.child_by_field_name("function")?;
            let clean = txt(inner, text).trim();
            if let Some((prefix, name)) = clean.rsplit_once("::") {
                let recv = prefix.rsplit("::").next().unwrap_or(prefix).trim().to_owned();
                (Some(recv), name.trim().to_owned())
            } else if let Some((prefix, name)) = clean.rsplit_once('.') {
                (Some(clean_receiver(prefix)), name.trim().to_owned())
            } else {
                (None, clean.to_owned())
            }
        }
        _ => {
            let _ = lang;
            let clean = raw.split('<').next().unwrap_or(raw).trim();
            if let Some((prefix, name)) = clean.rsplit_once("::") {
                (Some(prefix.rsplit("::").next().unwrap_or(prefix).to_owned()), name.to_owned())
            } else if let Some((prefix, name)) = clean.rsplit_once('.') {
                (Some(clean_receiver(prefix)), name.to_owned())
            } else {
                (None, clean.to_owned())
            }
        }
    };
    if callee.is_empty() || !callee.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some(CallSite { callee, receiver, line, is_dot_call })
}

/// Extract function/method calls written inside Rust macro token trees (e.g.
/// `assert_eq!(entry(), 43)`, `assert!(store.save())`, `assert_eq!(Mod::f(x), y)`),
/// which Tree-sitter parses as raw tokens rather than `call_expression` nodes.
fn extract_rust_macro_calls(macro_node: tree_sitter::Node<'_>, text: &str, out: &mut Vec<CallSite>) {
    let mut trees = Vec::new();
    let mut cursor = macro_node.walk();
    for ch in macro_node.children(&mut cursor) {
        if ch.kind() == "token_tree" {
            trees.push(ch);
        }
    }
    while let Some(tt) = trees.pop() {
        let mut c = tt.walk();
        let children: Vec<tree_sitter::Node<'_>> = tt.children(&mut c).collect();
        for (idx, ch) in children.iter().enumerate() {
            if ch.kind() == "token_tree" {
                trees.push(*ch);
                continue;
            }
            if ch.kind() != "identifier" {
                continue;
            }
            let Some(next) = children.get(idx + 1) else { continue };
            if next.kind() != "token_tree" || !txt(*next, text).starts_with('(') {
                continue;
            }
            let callee = txt(*ch, text).trim();
            if callee.is_empty() || !callee.chars().all(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            // Check whether immediately preceded by `.` or `::` and a receiver identifier.
            let (receiver, is_dot_call) = match idx.checked_sub(1).and_then(|i| children.get(i)).map(|n| n.kind()) {
                Some(".") => {
                    let recv =
                        idx.checked_sub(2).and_then(|i| children.get(i)).map(|n| clean_receiver(txt(*n, text))).filter(|r| !r.is_empty());
                    (recv, true)
                }
                Some("::") => {
                    let recv =
                        idx.checked_sub(2).and_then(|i| children.get(i)).map(|n| txt(*n, text).trim().to_owned()).filter(|r| !r.is_empty());
                    (recv, false)
                }
                _ => (None, false),
            };
            out.push(CallSite { callee: callee.to_owned(), receiver, line: ch.start_position().row as u32 + 1, is_dot_call });
        }
    }
}

/// Clean chained wrappers like `self.gateway.as_ref()?` -> `gateway`
/// so Tier 1 Tree-sitter resolves chained method calls accurately.
fn clean_receiver(raw: &str) -> String {
    const WRAPPERS: &[&str] = &[
        "as_ref",
        "as_mut",
        "as_deref",
        "unwrap",
        "expect",
        "clone",
        "lock",
        "borrow",
        "borrow_mut",
        "ok",
        "iter",
        "into_iter",
        "get",
        "get_mut",
        "first",
        "last",
        "await",
    ];
    let trimmed = raw.trim().trim_start_matches(['&', '*']);
    // Split chained segments on `.`, `->`, `::` and pick the rightmost non-wrapper identifier.
    for seg in trimmed.rsplit(['.', '>', ':']) {
        let s = seg.trim().trim_end_matches(['?', '!', ')']);
        let ident: String = s.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if !ident.is_empty() && !WRAPPERS.contains(&ident.as_str()) {
            return ident;
        }
    }
    let last = trimmed.rsplit(['.', '>', ':']).next().unwrap_or(trimmed).trim();
    last.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
}

fn strip_generics(raw: &str) -> String {
    let base = raw.split('<').next().unwrap_or(raw).trim();
    let base = base.split('[').next().unwrap_or(base).trim();
    let base = base.trim_start_matches(['&', '*']);
    base.rsplit("::").next().unwrap_or(base).trim().to_owned()
}

fn extract_signature(lines: &[&str], start_line_1based: usize) -> String {
    let Some(first) = lines.get(start_line_1based.saturating_sub(1)) else { return String::new() };
    let mut sig = first.trim().to_owned();
    // If line is an attribute/decorator, peek next line.
    if (sig.starts_with("#[") || sig.starts_with('@'))
        && let Some(next) = lines.get(start_line_1based)
    {
        sig = next.trim().to_owned();
    }
    if let Some(brace) = sig.find('{') {
        sig.truncate(brace);
    }
    let sig = sig.trim().trim_end_matches(':').trim();
    if sig.chars().count() > 120 {
        let mut s: String = sig.chars().take(119).collect();
        s.push('…');
        s
    } else {
        sig.to_owned()
    }
}

fn extract_doc_comment(node: tree_sitter::Node<'_>, text: &str) -> Option<String> {
    let mut cur = node.prev_named_sibling();
    while let Some(sib) = cur {
        if sib.kind().contains("attribute") || sib.kind() == "decorator" {
            cur = sib.prev_named_sibling();
            continue;
        }
        if sib.kind().contains("comment") {
            let line = txt(sib, text).lines().next()?.trim();
            let clean = line.trim_start_matches(['/', '*', '#', ' ']).trim();
            if !clean.is_empty() {
                return Some(if clean.chars().count() > 100 {
                    format!("{}…", clean.chars().take(99).collect::<String>())
                } else {
                    clean.to_owned()
                });
            }
        }
        break;
    }
    None
}

fn resolve_go_structural_interfaces(symbols: &mut [Symbol], implementors: &mut HashMap<String, Vec<usize>>) {
    // Collect method sets per Go struct type.
    let mut methods_by_type: HashMap<String, HashSet<String>> = HashMap::new();
    let mut struct_id_by_name: HashMap<String, usize> = HashMap::new();
    for sym in symbols.iter() {
        if sym.lang != Lang::Go {
            continue;
        }
        if sym.kind == SymKind::Struct {
            struct_id_by_name.insert(sym.name.clone(), sym.id);
        } else if sym.kind == SymKind::Method
            && let Some(c) = &sym.container
        {
            methods_by_type.entry(c.clone()).or_default().insert(sym.name.clone());
        }
    }
    let interfaces: Vec<(String, Vec<String>)> = symbols
        .iter()
        .filter(|s| s.lang == Lang::Go && s.kind == SymKind::Interface && !s.interface_methods.is_empty())
        .map(|s| (s.name.clone(), s.interface_methods.clone()))
        .collect();

    for (iface_name, required) in interfaces {
        for (ty_name, ty_methods) in &methods_by_type {
            if required.iter().all(|m| ty_methods.contains(m))
                && let Some(&sid) = struct_id_by_name.get(ty_name)
            {
                if !symbols[sid].implements.contains(&iface_name) {
                    symbols[sid].implements.push(iface_name.clone());
                }
                implementors.entry(iface_name.clone()).or_default().push(sid);
            }
        }
    }
}

fn resolve_file_deps(files: &[FileEntry]) -> (HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) {
    let mut deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut rdeps: HashMap<String, Vec<String>> = HashMap::new();

    // Map stem/module fragments to file rel_paths for quick matching.
    let mut by_stem: HashMap<String, Vec<String>> = HashMap::new();
    for f in files {
        let p = Path::new(&f.rel_path);
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            let key = if matches!(stem, "mod" | "index" | "__init__" | "lib") {
                let parent = p.parent();
                let parent_name = parent.and_then(|d| d.file_name()).and_then(|s| s.to_str());
                // For Rust workspace crates (`crates/dove-lsp/src/lib.rs`), the crate name is
                // the directory above `src/`, not `src` itself.
                if stem == "lib" && parent_name == Some("src") {
                    parent.and_then(|d| d.parent()).and_then(|d| d.file_name()).and_then(|s| s.to_str()).unwrap_or(stem)
                } else {
                    parent_name.unwrap_or(stem)
                }
            } else {
                stem
            };
            let low = key.to_lowercase();
            by_stem.entry(low.clone()).or_default().push(f.rel_path.clone());
            // Rust crate directory names use hyphens (`dove-lsp`) while `use` imports use underscores (`dove_lsp`).
            if low.contains('-') {
                by_stem.entry(low.replace('-', "_")).or_default().push(f.rel_path.clone());
            }
        }
    }

    for f in files {
        let mut resolved = HashSet::new();
        let parent = Path::new(&f.rel_path).parent().unwrap_or(Path::new(""));
        for imp in &f.imports {
            // Relative JS/TS/C++ imports: `./foo`, `../bar/baz`
            if imp.starts_with('.') {
                let joined = normalize_rel(parent, imp);
                for cand in files {
                    let cand_no_ext = strip_ext(&cand.rel_path);
                    if cand.rel_path == joined
                        || cand_no_ext == joined
                        || cand_no_ext == format!("{joined}/index")
                        || cand_no_ext == format!("{joined}/mod")
                    {
                        resolved.insert(cand.rel_path.clone());
                    }
                }
                continue;
            }
            // Otherwise scan module/path segments right-to-left (`crate::core::compute` -> `core`,
            // `crate::tools::lsp` -> `lsp`, `pkg/orders` -> `orders`, `foo.h` -> `foo`).
            let cleaned = imp.split('{').next().unwrap_or(imp).trim();
            let matched = cleaned
                .rsplit(['/', ':', '.'])
                .filter(|s| {
                    !s.is_empty()
                        && !matches!(*s, "h" | "hpp" | "rs" | "ts" | "js" | "py" | "go" | "*" | "crate" | "super" | "self" | "std" | "core")
                })
                .find_map(|seg| by_stem.get(&seg.to_lowercase()))
                .or_else(|| {
                    // Allow matching a project file named `core.rs` when `crate::core::...` is used.
                    cleaned
                        .rsplit(['/', ':', '.'])
                        .filter(|s| !s.is_empty() && !matches!(*s, "crate" | "super" | "self" | "std"))
                        .find_map(|seg| by_stem.get(&seg.to_lowercase()))
                });
            if let Some(matches) = matched {
                // Avoid fan-out explosion on generic stems like `util` unless small set or same subtree.
                if matches.len() <= 4 {
                    for m in matches {
                        if m != &f.rel_path {
                            resolved.insert(m.clone());
                        }
                    }
                } else {
                    let my_prefix = f.rel_path.split('/').take(2).collect::<Vec<_>>().join("/");
                    for m in matches {
                        if m != &f.rel_path && m.starts_with(&my_prefix) {
                            resolved.insert(m.clone());
                        }
                    }
                }
            }
        }
        let mut list: Vec<String> = resolved.into_iter().collect();
        list.sort();
        for target in &list {
            rdeps.entry(target.clone()).or_default().push(f.rel_path.clone());
        }
        deps.insert(f.rel_path.clone(), list);
    }
    for v in rdeps.values_mut() {
        v.sort();
        v.dedup();
    }
    (deps, rdeps)
}

fn normalize_rel(base: &Path, rel: &str) -> String {
    let mut parts: Vec<&str> = base.to_str().unwrap_or("").split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn strip_ext(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => path,
    }
}

fn resolve_calls(
    symbols: &[Symbol],
    by_name: &HashMap<String, Vec<usize>>,
    file_deps: &HashMap<String, Vec<String>>,
) -> (Vec<Vec<(usize, u32)>>, Vec<Vec<(usize, u32)>>) {
    let mut callees: Vec<Vec<(usize, u32)>> = vec![Vec::new(); symbols.len()];
    let mut callers: Vec<Vec<(usize, u32)>> = vec![Vec::new(); symbols.len()];

    // Map type name -> base classes / traits it extends or implements (for self/this calls).
    let mut bases_by_type: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut trait_impl_spans: HashMap<&str, Vec<(u32, u32)>> = HashMap::new();
    for s in symbols {
        for base in &s.implements {
            bases_by_type.entry(s.name.as_str()).or_default().insert(base.as_str());
        }
        let is_pub_trait = s.kind == SymKind::Trait && {
            let sig = s.signature.trim();
            sig.starts_with("pub ") || sig.starts_with("pub(")
        };
        if s.kind == SymKind::Impl || is_pub_trait {
            trait_impl_spans.entry(s.rel_path.as_str()).or_default().push((s.start_line, s.end_line));
        }
    }

    // Detect file-private callables (e.g. non-`pub` Rust `fn` outside trait impls,
    // C/C++ `static` free functions) so cross-file calls never falsely bind to them.
    let is_file_private = |cand: &Symbol| -> bool {
        let sig = cand.signature.trim();
        match cand.lang {
            Lang::Rust => {
                let is_pub = sig.starts_with("pub ") || sig.starts_with("pub(");
                if is_pub {
                    return false;
                }
                // Trait impl methods are callable via the trait even without `pub`.
                let in_trait_impl = trait_impl_spans
                    .get(cand.rel_path.as_str())
                    .is_some_and(|spans| spans.iter().any(|&(a, b)| cand.start_line >= a && cand.end_line <= b));
                !in_trait_impl
            }
            Lang::C | Lang::Cpp => cand.kind == SymKind::Function && sig.starts_with("static "),
            _ => false,
        }
    };

    for sym in symbols {
        if !sym.kind.is_callable() || sym.calls.is_empty() {
            continue;
        }
        let imported_files: HashSet<&str> =
            file_deps.get(&sym.rel_path).map(|v| v.iter().map(String::as_str).collect()).unwrap_or_default();
        let my_crate = sym.rel_path.split('/').take(2).collect::<Vec<_>>().join("/");
        let sym_bases = sym.container.as_deref().and_then(|c| bases_by_type.get(c));

        let mut seen_target = HashSet::new();
        for site in &sym.calls {
            // Skip calls to a local closure/function parameter (e.g. `running_for: impl Fn(...)`),
            // respecting identifier word boundaries so `my_id: u64` does not shadow `id()`.
            if site.receiver.is_none() && signature_has_param(&sym.signature, &site.callee) {
                continue;
            }
            let key = site.callee.to_lowercase();
            let Some(cands) = by_name.get(&key) else { continue };
            let is_noise = COMMON_NOISE.contains(&site.callee.as_str());
            let is_self_recv = matches!(site.receiver.as_deref(), Some("self" | "this" | "Self"));

            // Rank candidates matching same language (TS/TSX/JS grouped together, C/C++ grouped together).
            let mut scored: Vec<(i32, usize)> = Vec::new();
            let valid_cand_count = cands
                .iter()
                .filter(|&&cid| cid != sym.id && same_lang_family(sym.lang, symbols[cid].lang) && symbols[cid].kind.is_callable())
                .count();

            for &cid in cands {
                if cid == sym.id {
                    continue;
                }
                let cand = &symbols[cid];
                if !same_lang_family(sym.lang, cand.lang) || !cand.kind.is_callable() {
                    continue;
                }
                let same_file = cand.rel_path == sym.rel_path;
                let same_container = sym.container.is_some() && cand.container == sym.container;
                let base_container = cand.container.as_deref().is_some_and(|cc| sym_bases.is_some_and(|bases| bases.contains(cc)));
                let imported = imported_files.contains(cand.rel_path.as_str());
                let same_crate = cand.rel_path.starts_with(&my_crate);

                // File-private callables cannot be invoked from another file.
                if !same_file && is_file_private(cand) {
                    continue;
                }

                // Language-aware structural filters that eliminate Tier 1 false positives:
                if is_self_recv {
                    // `self.foo()` / `this->foo()` must target a method on the same type or its base/trait.
                    if cand.kind != SymKind::Method || (!same_container && !base_container) {
                        continue;
                    }
                } else if site.is_dot_call && sym.lang == Lang::Rust {
                    // In Rust, `expr.foo()` always invokes a method, never a free function.
                    if cand.kind != SymKind::Method {
                        continue;
                    }
                } else if let Some(recv) = &site.receiver
                    && sym.lang == Lang::Rust
                    && cand.kind == SymKind::Function
                    && cand.container.is_none()
                {
                    // In Rust, a module-scoped call `foo::bar()` targeting a free function
                    // must match the target's module stem / parent dir (or `crate`/`super`).
                    let r_low = recv.to_ascii_lowercase();
                    if !matches!(r_low.as_str(), "crate" | "super") {
                        let p = Path::new(&cand.rel_path);
                        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
                        let parent = p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
                        if r_low != stem && r_low != parent {
                            continue;
                        }
                    } else if !same_crate {
                        continue;
                    }
                } else if site.receiver.is_none() {
                    if cand.kind == SymKind::Method {
                        // Bare `foo()` cannot invoke a method in Rust/Go/Python/JS/TS.
                        // In C/C++, bare calls inside a method can invoke a method of the same class or base.
                        if !matches!(sym.lang, Lang::C | Lang::Cpp) || (!same_container && !base_container) {
                            continue;
                        }
                    } else if sym.lang == Lang::Rust && !same_file && !imported && !same_crate {
                        // In Rust, a bare unqualified function call cannot cross crate boundaries without an import.
                        continue;
                    }
                }

                let mut score = 0i32;
                if same_file {
                    score += 30;
                }
                if imported {
                    score += 20;
                }
                if same_crate {
                    score += 10;
                }
                if let Some(recv) = &site.receiver {
                    if is_self_recv {
                        if same_container && same_file {
                            score += 55;
                        } else if same_container {
                            score += 35;
                        } else {
                            score += 20;
                        }
                    } else if let Some(container) = &cand.container {
                        let r_low = recv.to_lowercase();
                        let c_low = container.to_lowercase();
                        if c_low == r_low {
                            score += 60;
                        } else if c_low.contains(&r_low) || r_low.contains(&c_low) {
                            score += 30;
                        } else if !same_file && !imported && !same_crate {
                            // Cross-crate unrelated receiver: only allow if uniquely named & specific.
                            if valid_cand_count > 1 || site.callee.len() < 10 {
                                score -= 20;
                            }
                        }
                    }
                } else if cand.kind == SymKind::Function {
                    score += 15;
                }
                if is_noise && score < 35 {
                    continue;
                }
                scored.push((score, cid));
            }
            if scored.is_empty() {
                continue;
            }
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            let best_score = scored[0].0;
            if best_score < 0 {
                continue;
            }
            // Keep top matches within 5 points of best (capped at 4 to prevent false fan-out).
            for (sc, cid) in scored.into_iter().take(4) {
                if sc >= 0 && sc >= best_score - 5 && seen_target.insert(cid) {
                    callees[sym.id].push((cid, site.line));
                    callers[cid].push((sym.id, site.line));
                }
            }
        }
    }
    // Polymorphic trait/interface dispatch bridging:
    // If a call targets a trait/interface method `Trait::m` (e.g. `LspBackend::push`),
    // propagate caller edges to concrete implementing methods `Concrete::m` (when fan-out <= 4)
    // so `callers(EditorServers::push)` / `impact` surfaces trait-dispatched callers cleanly!
    let mut impl_types_by_trait: HashMap<&str, Vec<&str>> = HashMap::new();
    for (ty, bases) in &bases_by_type {
        for base in bases {
            impl_types_by_trait.entry(*base).or_default().push(*ty);
        }
    }
    let mut method_by_container: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for s in symbols {
        if s.kind == SymKind::Method
            && let Some(c) = s.container.as_deref()
        {
            method_by_container.entry((c, s.name.as_str())).or_default().push(s.id);
        }
    }
    let mut extra_edges: Vec<(usize, usize, u32)> = Vec::new();
    for s in symbols {
        if s.kind != SymKind::Method {
            continue;
        }
        let Some(trait_name) = s.container.as_deref() else { continue };
        let Some(impl_types) = impl_types_by_trait.get(trait_name) else { continue };
        if impl_types.is_empty() || impl_types.len() > 4 {
            continue;
        }
        let trait_callers = &callers[s.id];
        if trait_callers.is_empty() {
            continue;
        }
        for &imp_ty in impl_types {
            if let Some(conc_ids) = method_by_container.get(&(imp_ty, s.name.as_str())) {
                for &conc_id in conc_ids {
                    if conc_id == s.id {
                        continue;
                    }
                    for &(caller_id, line) in trait_callers {
                        if caller_id != conc_id {
                            extra_edges.push((caller_id, conc_id, line));
                        }
                    }
                }
            }
        }
    }
    for (caller_id, conc_id, line) in extra_edges {
        if !callees[caller_id].iter().any(|&(id, _)| id == conc_id) {
            callees[caller_id].push((conc_id, line));
        }
        if !callers[conc_id].iter().any(|&(id, _)| id == caller_id) {
            callers[conc_id].push((caller_id, line));
        }
    }

    (callees, callers)
}

fn same_lang_family(a: Lang, b: Lang) -> bool {
    match (a, b) {
        (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, Lang::TypeScript | Lang::Tsx | Lang::JavaScript) => true,
        (Lang::C | Lang::Cpp, Lang::C | Lang::Cpp) => true,
        _ => a == b,
    }
}

/// True iff `signature` declares a typed parameter named `name` (e.g. `(f: impl Fn())`),
/// with a non-identifier character immediately preceding `name`.
fn signature_has_param(signature: &str, name: &str) -> bool {
    let Some((_, after_paren)) = signature.split_once('(') else { return false };
    let params = after_paren.split_once(')').map_or(after_paren, |(p, _)| p);
    let bytes = params.as_bytes();
    let nb = name.as_bytes();
    if nb.is_empty() || nb.len() > bytes.len() {
        return false;
    }
    let mut pos = 0;
    while pos + nb.len() <= bytes.len() {
        let Some(rel) = find_subslice(&bytes[pos..], nb) else { break };
        let start = pos + rel;
        let end = start + nb.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        if before_ok {
            let mut i = end;
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b':' && bytes.get(i + 1) != Some(&b':') {
                return true;
            }
        }
        pos = end;
    }
    false
}

impl RepoGraph {
    /// Resolve a user/agent symbol query like `LspBackend::push`, `Gateway::resolve`,
    /// `crates/dove/src/lsp.rs::written`, or `resolve`.
    pub fn resolve(&self, query: &str, path_filter: Option<&str>) -> Vec<usize> {
        // Forgive models that embed a file path inside `symbol` (e.g. `crates/dove/src/lsp.rs::written`).
        let (effective_q, effective_path): (String, Option<String>) = if path_filter.is_none()
            && let Some((lhs, rhs)) = query.trim().rsplit_once("::")
            && (lhs.contains('/')
                || lhs.contains('\\')
                || lhs.ends_with(".rs")
                || lhs.ends_with(".go")
                || lhs.ends_with(".ts")
                || lhs.ends_with(".tsx")
                || lhs.ends_with(".js")
                || lhs.ends_with(".jsx")
                || lhs.ends_with(".mjs")
                || lhs.ends_with(".py")
                || lhs.ends_with(".c")
                || lhs.ends_with(".h")
                || lhs.ends_with(".cc")
                || lhs.ends_with(".cpp")
                || lhs.ends_with(".cxx")
                || lhs.ends_with(".hh")
                || lhs.ends_with(".hpp"))
        {
            (rhs.trim().to_owned(), Some(lhs.trim().to_owned()))
        } else {
            (query.trim().to_owned(), path_filter.map(str::to_owned))
        };
        let q = effective_q.replace('.', "::");
        let q_low = q.to_lowercase();
        let path_low = effective_path.map(|p| p.replace('\\', "/").to_lowercase());
        let matches_path = |id: usize| -> bool {
            let Some(pf) = &path_low else { return true };
            self.symbols[id].rel_path.to_lowercase().contains(pf)
        };

        // 1. Exact qualified match.
        if let Some(ids) = self.by_qualified.get(&q_low) {
            let filtered: Vec<usize> = ids.iter().copied().filter(|&id| matches_path(id)).collect();
            if !filtered.is_empty() {
                return filtered;
            }
        }
        // 2. Suffix qualified match (e.g. `foo::bar` matching `mod::foo::bar`).
        if q_low.contains("::") {
            let suffix = format!("::{q_low}");
            let mut found: Vec<usize> = self
                .symbols
                .iter()
                .filter(|s| {
                    let ql = s.qualified.to_lowercase();
                    (ql == q_low || ql.ends_with(&suffix)) && matches_path(s.id)
                })
                .map(|s| s.id)
                .collect();
            if !found.is_empty() {
                found.sort();
                return found;
            }
        }
        // 3. Exact unqualified name match.
        if let Some(ids) = self.by_name.get(&q_low) {
            let filtered: Vec<usize> = ids.iter().copied().filter(|&id| matches_path(id)).collect();
            if !filtered.is_empty() {
                return filtered;
            }
        }
        // 4. Substring fallback on qualified names.
        self.symbols.iter().filter(|s| s.qualified.to_lowercase().contains(&q_low) && matches_path(s.id)).map(|s| s.id).take(20).collect()
    }

    /// Find the innermost symbol enclosing a 1-based `line` in `rel_path`.
    pub fn enclosing_symbol(&self, rel_path: &str, line_1based: u32) -> Option<usize> {
        let &fidx = self.file_by_rel.get(rel_path)?;
        self.files[fidx]
            .symbols
            .iter()
            .copied()
            .filter(|&id| {
                let s = &self.symbols[id];
                s.start_line <= line_1based && line_1based <= s.end_line
            })
            .min_by_key(|&id| {
                let s = &self.symbols[id];
                (s.end_line.saturating_sub(s.start_line), !s.kind.is_callable())
            })
    }

    /// Early-cutoff invalidation: given `old` graph and a set of `changed_files`,
    /// return the minimal set of files requiring re-verification. If a changed file's
    /// `interface_hash` is unchanged (body-only edit), its downstream dependents are
    /// **early-cut-off** and excluded!
    pub fn early_cutoff_affected(&self, old: &RepoGraph, changed_files: &[&str]) -> Vec<String> {
        let mut affected: HashSet<String> = HashSet::new();
        let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        for &rel in changed_files {
            affected.insert(rel.to_owned());
            let old_ih = old.file_by_rel.get(rel).map(|&i| old.files[i].interface_hash);
            let new_ih = self.file_by_rel.get(rel).map(|&i| self.files[i].interface_hash);
            // Propagate downstream ONLY if interface_hash actually changed (or file is new/deleted).
            if old_ih != new_ih {
                queue.push_back(rel.to_owned());
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(rdeps) = self.file_rdeps.get(&cur) {
                for dep in rdeps {
                    if affected.insert(dep.clone()) {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }
        let mut out: Vec<String> = affected.into_iter().collect();
        out.sort();
        out
    }
}
