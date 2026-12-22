//! Persistent incremental SQLite cache for the Tier 1 Tree-sitter Code Graph IR.
//!
//! Stores per-file parsed symbols and imports under `<dove_data_root>/graph_cache/<repo_hash>.sqlite`
//! keyed by `(rel_path, mtime_ns, size)` so subsequent sessions and queries load in milliseconds
//! and incrementally re-parse ONLY modified files without ever writing inside the target repo.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::index::{CallSite, ParsedFile, SymKind, Symbol};
use crate::guards::ast::Lang;

/// Bump whenever AST extraction changes so stale rows auto-rebuild cleanly.
const SCHEMA_VERSION: &str = "6";

#[derive(Serialize, Deserialize)]
struct CachedSymbol {
    name: String,
    qualified: String,
    container: Option<String>,
    kind: SymKind,
    lang: u8,
    start_line: u32,
    end_line: u32,
    name_line: u32,
    name_col: u32,
    signature: String,
    doc: Option<String>,
    is_test: bool,
    implements: Vec<String>,
    interface_methods: Vec<String>,
    calls: Vec<CallSite>,
    type_refs: Vec<String>,
}

pub(crate) struct CachedRow {
    pub mtime_ns: i64,
    pub size: i64,
    pub lang: Lang,
    pub hash: u64,
    pub interface_hash: u64,
    pub imports_json: String,
    pub symbols_json: String,
}

pub(crate) struct GraphCache {
    conn: Connection,
}

pub(crate) fn lang_to_u8(lang: Lang) -> u8 {
    match lang {
        Lang::Rust => 1,
        Lang::TypeScript => 2,
        Lang::Tsx => 3,
        Lang::JavaScript => 4,
        Lang::Python => 5,
        Lang::Go => 6,
        Lang::C => 7,
        Lang::Cpp => 8,
        Lang::Bash => 9,
    }
}

pub(crate) fn lang_from_u8(v: u8) -> Option<Lang> {
    Some(match v {
        1 => Lang::Rust,
        2 => Lang::TypeScript,
        3 => Lang::Tsx,
        4 => Lang::JavaScript,
        5 => Lang::Python,
        6 => Lang::Go,
        7 => Lang::C,
        8 => Lang::Cpp,
        9 => Lang::Bash,
        _ => return None,
    })
}

pub(crate) fn lang_label(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust => "Rust",
        Lang::TypeScript => "TS",
        Lang::Tsx => "TSX",
        Lang::JavaScript => "JS",
        Lang::Python => "Python",
        Lang::Go => "Go",
        Lang::C => "C",
        Lang::Cpp => "C++",
        Lang::Bash => "Bash",
    }
}

pub(crate) fn cache_disabled() -> bool {
    matches!(std::env::var("DOVE_EXP_GRAPH_NO_CACHE").ok().as_deref(), Some("1" | "true" | "yes"))
}

pub(crate) fn cache_db_path(canonical_root: &Path) -> Option<PathBuf> {
    let base = if cfg!(test) && dove_home::overridden().is_none() {
        std::env::temp_dir().join("dove-graph-cache-test")
    } else {
        dove_home::dove_data_root().map(|d| d.join("graph_cache")).unwrap_or_else(|| std::env::temp_dir().join("dove-graph-cache"))
    };
    let root_str = canonical_root.to_string_lossy();
    let hash = xxhash_rust::xxh64::xxh64(root_str.as_bytes(), 0);
    Some(base.join(format!("{hash:016x}.sqlite")))
}

pub(crate) fn file_stat(path: &Path) -> Option<(i64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    let size = meta.len().min(i64::MAX as u64) as i64;
    Some((mtime_ns, size))
}

impl GraphCache {
    pub(crate) fn open(canonical_root: &Path) -> Option<Self> {
        if cache_disabled() {
            return None;
        }
        let db_path = cache_db_path(canonical_root)?;
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        let conn = Connection::open(&db_path).ok()?;
        conn.busy_timeout(std::time::Duration::from_millis(500)).ok();
        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS files (
                 rel_path TEXT PRIMARY KEY,
                 lang INTEGER NOT NULL,
                 mtime_ns INTEGER NOT NULL,
                 size INTEGER NOT NULL,
                 hash INTEGER NOT NULL,
                 interface_hash INTEGER NOT NULL DEFAULT 0,
                 imports_json TEXT NOT NULL,
                 symbols_json TEXT NOT NULL
             );",
        );
        let cur_ver: Option<String> = conn.query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |r| r.get(0)).ok();
        if cur_ver.as_deref() != Some(SCHEMA_VERSION) {
            let _ = conn.execute_batch(
                "DROP TABLE IF EXISTS files;
                 CREATE TABLE files (
                     rel_path TEXT PRIMARY KEY,
                     lang INTEGER NOT NULL,
                     mtime_ns INTEGER NOT NULL,
                     size INTEGER NOT NULL,
                     hash INTEGER NOT NULL,
                     interface_hash INTEGER NOT NULL DEFAULT 0,
                     imports_json TEXT NOT NULL,
                     symbols_json TEXT NOT NULL
                 );",
            );
            let _ = conn.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)", params![SCHEMA_VERSION]);
            let _ = conn
                .execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('root', ?1)", params![canonical_root.to_string_lossy().as_ref()]);
        }
        Some(Self { conn })
    }

    /// Load cached rows (optionally restricted to `scope_dir/`).
    pub(crate) fn load_rows(&self, scope_dir: Option<&str>) -> HashMap<String, CachedRow> {
        let mut out = HashMap::new();
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(String, CachedRow)> {
            let rel_path: String = row.get(0)?;
            let lang_u8: u8 = row.get::<_, i64>(1)? as u8;
            let mtime_ns: i64 = row.get(2)?;
            let size: i64 = row.get(3)?;
            let hash_i64: i64 = row.get(4)?;
            let iface_i64: i64 = row.get(5)?;
            let imports_json: String = row.get(6)?;
            let symbols_json: String = row.get(7)?;
            Ok((
                rel_path,
                CachedRow {
                    mtime_ns,
                    size,
                    lang: lang_from_u8(lang_u8).unwrap_or(Lang::Cpp),
                    hash: hash_i64 as u64,
                    interface_hash: iface_i64 as u64,
                    imports_json,
                    symbols_json,
                },
            ))
        };

        if let Some(sub) = scope_dir.map(|s| s.trim_matches('/')).filter(|s| !s.is_empty()) {
            // Exact binary prefix range scan (`'/'` is 0x2F, `'0'` is 0x30): avoids SQLite LIKE
            // wildcard (`_`, `%`) false matches and ASCII case-insensitivity while using the PK index.
            let lo = format!("{sub}/");
            let hi = format!("{sub}0");
            if let Ok(mut stmt) = self.conn.prepare(
                "SELECT rel_path, lang, mtime_ns, size, hash, interface_hash, imports_json, symbols_json
                 FROM files WHERE rel_path = ?1 OR (rel_path >= ?2 AND rel_path < ?3)",
            ) && let Ok(rows) = stmt.query_map(params![sub, lo, hi], map_row)
            {
                for (k, v) in rows.flatten() {
                    out.insert(k, v);
                }
            }
        } else if let Ok(mut stmt) =
            self.conn.prepare("SELECT rel_path, lang, mtime_ns, size, hash, interface_hash, imports_json, symbols_json FROM files")
            && let Ok(rows) = stmt.query_map([], map_row)
        {
            for (k, v) in rows.flatten() {
                out.insert(k, v);
            }
        }
        out
    }

    /// Deserialize a cached row back into a [`ParsedFile`].
    pub(crate) fn decode_row(root: &Path, rel_path: &str, row: &CachedRow) -> Option<ParsedFile> {
        let imports: Vec<String> = serde_json::from_str(&row.imports_json).ok()?;
        let cached_syms: Vec<CachedSymbol> = serde_json::from_str(&row.symbols_json).ok()?;
        let abs_path = root.join(rel_path);
        let symbols = cached_syms
            .into_iter()
            .map(|c| Symbol {
                id: 0,
                name: c.name,
                qualified: c.qualified,
                container: c.container,
                kind: c.kind,
                lang: lang_from_u8(c.lang).unwrap_or(row.lang),
                rel_path: rel_path.to_owned(),
                abs_path: abs_path.clone(),
                start_line: c.start_line,
                end_line: c.end_line,
                name_line: c.name_line,
                name_col: c.name_col,
                signature: c.signature,
                doc: c.doc,
                is_test: c.is_test,
                implements: c.implements,
                interface_methods: c.interface_methods,
                calls: c.calls,
                type_refs: c.type_refs,
            })
            .collect();
        Some(ParsedFile {
            rel_path: rel_path.to_owned(),
            abs_path,
            lang: row.lang,
            hash: row.hash,
            interface_hash: row.interface_hash,
            imports,
            symbols,
        })
    }

    /// Persist newly parsed files and optionally prune deleted paths (for unscoped builds).
    pub(crate) fn upsert_and_prune(
        &mut self,
        parsed: &[(&ParsedFile, i64, i64)],
        live_paths: Option<&HashSet<String>>,
        stale_keys: &[String],
    ) {
        if parsed.is_empty() && stale_keys.is_empty() {
            return;
        }
        let Ok(tx) = self.conn.transaction() else { return };
        if !parsed.is_empty()
            && let Ok(mut stmt) = tx.prepare(
                "INSERT OR REPLACE INTO files(rel_path, lang, mtime_ns, size, hash, interface_hash, imports_json, symbols_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
        {
            for &(pf, mtime_ns, size) in parsed {
                let cached_syms: Vec<CachedSymbol> = pf
                    .symbols
                    .iter()
                    .map(|s| CachedSymbol {
                        name: s.name.clone(),
                        qualified: s.qualified.clone(),
                        container: s.container.clone(),
                        kind: s.kind,
                        lang: lang_to_u8(s.lang),
                        start_line: s.start_line,
                        end_line: s.end_line,
                        name_line: s.name_line,
                        name_col: s.name_col,
                        signature: s.signature.clone(),
                        doc: s.doc.clone(),
                        is_test: s.is_test,
                        implements: s.implements.clone(),
                        interface_methods: s.interface_methods.clone(),
                        calls: s.calls.clone(),
                        type_refs: s.type_refs.clone(),
                    })
                    .collect();
                let Ok(imports_json) = serde_json::to_string(&pf.imports) else { continue };
                let Ok(symbols_json) = serde_json::to_string(&cached_syms) else { continue };
                let _ = stmt.execute(params![
                    pf.rel_path,
                    lang_to_u8(pf.lang) as i64,
                    mtime_ns,
                    size,
                    pf.hash as i64,
                    pf.interface_hash as i64,
                    imports_json,
                    symbols_json
                ]);
            }
        }
        if let Some(live) = live_paths
            && !stale_keys.is_empty()
            && let Ok(mut del) = tx.prepare("DELETE FROM files WHERE rel_path = ?1")
        {
            for rel in stale_keys {
                if !live.contains(rel) {
                    let _ = del.execute(params![rel]);
                }
            }
        }
        let _ = tx.commit();
    }
}
