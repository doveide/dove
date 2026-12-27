//! Portable Dove session backup & restore.
//!
//! Two complementary formats are supported on Windows, macOS, and Linux:
//! - **Portable JSONL bundle** (`.dove-sessions.jsonl` / `.jsonl`):
//!   Line 1 is a manifest header (`{"type":"dove_backup","version":1,...}`);
//!   subsequent lines hold one complete session each (metadata, full entry
//!   tree including branches, approval mode, and optional import provenance).
//! - **SQLite snapshot** (`.db`):
//!   Created atomically via `SessionStore::backup_sqlite` (`VACUUM INTO`) and
//!   restorable back into any live `dove.db` with full deduplication.

use std::{
    fs,
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    DiscoveredSession, ScanReport, SourceKind, SyncStatus, fingerprint_bytes, matches_project, now_ms, read_text_lossy, summarize_entries,
};
use crate::session::{
    EntryBody, SessionStore,
    store::{ImportSessionSpec, ImportedEntry},
};

/// Current portable JSONL backup schema version.
pub const BACKUP_FORMAT_VERSION: u32 = 1;

/// Options controlling which Dove sessions are written into a portable backup.
#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// When non-empty, only export sessions whose `cwd` lies inside one of these roots.
    pub project_roots: Vec<PathBuf>,
    /// When non-empty, only export sessions whose id matches one of these ids (or prefix).
    pub session_ids: Vec<String>,
    /// When `true`, skip sessions that were originally imported from external tools.
    pub exclude_imported: bool,
}

/// Summary returned after writing a backup.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReport {
    pub path: PathBuf,
    pub format: String,
    pub sessions: usize,
    pub entries: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupHeader {
    #[serde(rename = "type")]
    kind: String,
    version: u32,
    exported_at: i64,
    dove_version: String,
    session_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupSessionRecord {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    cwd: String,
    title: Option<String>,
    title_auto: bool,
    created_at: i64,
    updated_at: i64,
    leaf_entry_id: Option<String>,
    approval_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_source_id: Option<String>,
    entries: Vec<BackupEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupEntry {
    id: String,
    parent_id: Option<String>,
    created_at: i64,
    body: EntryBody,
}

/// Export selected sessions from `store` to `dest` as either a portable
/// `.jsonl` bundle or a raw SQLite `.db` snapshot (chosen by file extension:
/// `.db`/`.sqlite`/`.sqlite3` → SQLite snapshot; anything else → portable JSONL).
pub fn export_backup(store: &SessionStore, dest: &Path, options: &ExportOptions) -> anyhow::Result<ExportReport> {
    let is_sqlite = dest
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "db" | "sqlite" | "sqlite3"));

    if is_sqlite {
        if !options.project_roots.is_empty() || !options.session_ids.is_empty() || options.exclude_imported {
            bail!("SQLite snapshot backups always include the whole dove.db; use a .jsonl path for filtered exports");
        }
        store.backup_sqlite(dest)?;
        let sessions = store.list_all_sessions()?.len();
        let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        return Ok(ExportReport { path: dest.to_path_buf(), format: "sqlite".to_owned(), sessions, entries: 0, bytes });
    }

    export_jsonl(store, dest, options)
}

/// Write matching Dove sessions to `dest` as a portable `.dove-sessions.jsonl` file.
pub fn export_jsonl(store: &SessionStore, dest: &Path, options: &ExportOptions) -> anyhow::Result<ExportReport> {
    let all_sessions = store.list_all_sessions()?;
    let mut records = Vec::new();
    let mut total_entries = 0usize;

    for info in all_sessions {
        if !options.project_roots.is_empty() && !matches_project(&info.cwd, &options.project_roots) {
            continue;
        }
        if !options.session_ids.is_empty() && !options.session_ids.iter().any(|wanted| info.id.starts_with(wanted.as_str())) {
            continue;
        }
        let import_rec = store.import_record_for(&info.id)?;
        if options.exclude_imported && import_rec.as_ref().is_some_and(|r| r.source != "dove") {
            continue;
        }
        let entries = store.all_entries(&info.id)?;
        if entries.is_empty() {
            continue;
        }
        total_entries += entries.len();
        let approval_mode = store.approval_mode(&info.id)?;
        records.push(BackupSessionRecord {
            kind: "session".to_owned(),
            id: info.id.to_string(),
            cwd: info.cwd.to_string_lossy().into_owned(),
            title: info.title,
            title_auto: info.title_auto,
            created_at: info.created_at,
            updated_at: info.updated_at,
            leaf_entry_id: info.leaf.map(|l| l.to_string()),
            approval_mode,
            import_source: import_rec.as_ref().map(|r| r.source.clone()),
            import_source_id: import_rec.as_ref().map(|r| r.source_id.clone()),
            entries: entries
                .into_iter()
                .map(|e| BackupEntry {
                    id: e.id.to_string(),
                    parent_id: e.parent_id.map(|p| p.to_string()),
                    created_at: e.created_at,
                    body: e.body,
                })
                .collect(),
        });
    }

    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }

    let file_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("dove-sessions.jsonl");
    let tmp = dest.with_file_name(format!(".{file_name}.{}.tmp", Uuid::now_v7()));
    let write_res = (|| -> anyhow::Result<()> {
        let file = fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        let mut writer = BufWriter::new(file);
        let header = BackupHeader {
            kind: "dove_backup".to_owned(),
            version: BACKUP_FORMAT_VERSION,
            exported_at: now_ms(),
            dove_version: env!("CARGO_PKG_VERSION").to_owned(),
            session_count: records.len(),
        };
        serde_json::to_writer(&mut writer, &header)?;
        writer.write_all(b"\n")?;
        for rec in &records {
            serde_json::to_writer(&mut writer, rec)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let _ = dove_os::paths::set_owner_only(&tmp);
    if dest.exists() {
        fs::remove_file(dest).with_context(|| format!("replacing {}", dest.display()))?;
    }
    fs::rename(&tmp, dest).with_context(|| format!("moving backup to {}", dest.display()))?;
    let _ = dove_os::paths::set_owner_only(dest);

    let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok(ExportReport { path: dest.to_path_buf(), format: "jsonl".to_owned(), sessions: records.len(), entries: total_entries, bytes })
}

/// True when `path` is a Dove SQLite `dove.db` file (contains `sessions` + `entries`).
pub(crate) fn is_dove_sqlite(path: &Path) -> bool {
    let Ok(db) = open_readonly(path) else { return false };
    let has = |table: &str| db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |_| Ok(())).is_ok();
    has("sessions") && has("entries")
}

pub(crate) fn discover_jsonl_file(path: &Path, report: &mut ScanReport) {
    let text = match read_text_lossy(path) {
        Ok(text) => text,
        Err(err) => {
            report.warnings.push(format!("cannot read backup {}: {err:#}", path.display()));
            return;
        }
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<BackupSessionRecord>(trimmed) else { continue };
        if rec.kind != "session" {
            continue;
        }
        let spec = record_to_spec(rec, path);
        let (message_count, first_prompt, model) = summarize_entries(&spec.entries);
        if message_count == 0 {
            continue;
        }
        report.sessions.push(DiscoveredSession {
            source: SourceKind::DoveBackup,
            source_id: spec.source_id,
            source_path: path.to_path_buf(),
            cwd: spec.cwd,
            title: spec.title,
            first_prompt,
            model,
            created_at: spec.created_at,
            updated_at: spec.updated_at,
            message_count,
            fingerprint: spec.fingerprint,
            sync_status: SyncStatus::New,
        });
    }
}

pub(crate) fn discover_sqlite_file(path: &Path, report: &mut ScanReport) {
    let specs = match read_dove_sqlite_specs(path) {
        Ok(specs) => specs,
        Err(err) => {
            report.warnings.push(format!("cannot read Dove database {}: {err:#}", path.display()));
            return;
        }
    };
    for spec in specs {
        let (message_count, first_prompt, model) = summarize_entries(&spec.entries);
        if message_count == 0 {
            continue;
        }
        report.sessions.push(DiscoveredSession {
            source: SourceKind::DoveBackup,
            source_id: spec.source_id,
            source_path: path.to_path_buf(),
            cwd: spec.cwd,
            title: spec.title,
            first_prompt,
            model,
            created_at: spec.created_at,
            updated_at: spec.updated_at,
            message_count,
            fingerprint: spec.fingerprint,
            sync_status: SyncStatus::New,
        });
    }
}

pub(crate) fn parse_discovered(session: &DiscoveredSession) -> anyhow::Result<ImportSessionSpec> {
    if super::is_sqlite_file(&session.source_path) {
        let specs = read_dove_sqlite_specs(&session.source_path)?;
        specs
            .into_iter()
            .find(|s| s.source_id == session.source_id)
            .ok_or_else(|| anyhow!("session {} not found in {}", session.source_id, session.source_path.display()))
    } else {
        let text = read_text_lossy(&session.source_path)?;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(rec) = serde_json::from_str::<BackupSessionRecord>(trimmed) else { continue };
            if rec.kind == "session" && rec.id == session.source_id {
                return Ok(record_to_spec(rec, &session.source_path));
            }
        }
        bail!("session {} not found in {}", session.source_id, session.source_path.display())
    }
}

fn record_to_spec(rec: BackupSessionRecord, path: &Path) -> ImportSessionSpec {
    let fp_source = format!("{}:{}:{}", rec.id, rec.updated_at, rec.entries.len());
    let fingerprint = fingerprint_bytes(fp_source.as_bytes());
    let is_external = rec.import_source.as_deref().is_some_and(|s| s != "dove");
    let entries = rec
        .entries
        .into_iter()
        .map(|e| ImportedEntry { id: e.id, parent_id: e.parent_id, created_at: e.created_at, body: e.body })
        .collect();
    ImportSessionSpec {
        source: SourceKind::DoveBackup.id().to_owned(),
        source_id: rec.id.clone(),
        source_path: Some(path.to_path_buf()),
        cwd: PathBuf::from(rec.cwd),
        title: rec.title,
        title_auto: rec.title_auto,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
        fingerprint,
        entries,
        leaf_id: rec.leaf_entry_id,
        approval_mode: rec.approval_mode,
        exclude_imported_usage: is_external,
        preferred_session_id: crate::tools::util::is_safe_session_id(&rec.id).then_some(rec.id),
    }
}

fn open_readonly(path: &Path) -> anyhow::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags).with_context(|| format!("opening {}", path.display()))?;
    let _ = db.busy_timeout(Duration::from_secs(2));
    let _ = db.pragma_update(None, "query_only", true);
    Ok(db)
}

fn read_dove_sqlite_specs(path: &Path) -> anyhow::Result<Vec<ImportSessionSpec>> {
    let db = open_readonly(path)?;
    let has_modes = db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_modes'", [], |_| Ok(())).is_ok();
    let has_imports = db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_imports'", [], |_| Ok(())).is_ok();

    let mut stmt = db.prepare(
        "SELECT id, cwd, title, title_auto, created_at, updated_at, leaf_entry_id
         FROM sessions ORDER BY updated_at DESC",
    )?;
    let sessions: Vec<(String, String, Option<String>, bool, i64, i64, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
        .filter_map(Result::ok)
        .collect();

    let mut entry_stmt = db.prepare("SELECT id, parent_id, body, created_at FROM entries WHERE session_id = ?1 ORDER BY seq ASC")?;
    let mut specs = Vec::new();
    for (id, cwd, title, title_auto, created_at, updated_at, leaf) in sessions {
        let entries: Vec<ImportedEntry> = entry_stmt
            .query_map([&id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
            })?
            .filter_map(Result::ok)
            .filter_map(|(eid, parent_id, body_str, ts)| {
                serde_json::from_str::<EntryBody>(&body_str).ok().map(|body| ImportedEntry { id: eid, parent_id, created_at: ts, body })
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        let approval_mode = if has_modes {
            db.query_row("SELECT mode FROM session_modes WHERE session_id = ?1", [&id], |r| r.get::<_, String>(0)).ok()
        } else {
            None
        };
        let is_external = if has_imports {
            db.query_row("SELECT source FROM session_imports WHERE session_id = ?1", [&id], |r| r.get::<_, String>(0))
                .ok()
                .is_some_and(|s| s != "dove")
        } else {
            false
        };
        let fp = fingerprint_bytes(format!("{id}:{updated_at}:{}", entries.len()).as_bytes());
        specs.push(ImportSessionSpec {
            source: SourceKind::DoveBackup.id().to_owned(),
            source_id: id.clone(),
            source_path: Some(path.to_path_buf()),
            cwd: PathBuf::from(cwd),
            title,
            title_auto,
            created_at,
            updated_at,
            fingerprint: fp,
            entries,
            leaf_id: leaf,
            approval_mode,
            exclude_imported_usage: is_external,
            preferred_session_id: crate::tools::util::is_safe_session_id(&id).then_some(id),
        });
    }
    Ok(specs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        import::{ImportOptions, import_sessions, scan_custom_path},
        testing::{TempDir, assistant, message, user},
    };

    #[test]
    fn portable_jsonl_and_sqlite_backups_round_trip_with_dedup() {
        let src_dir = TempDir::new();
        let src_store = SessionStore::open(src_dir.path()).unwrap();
        let s1 = src_store.create(Path::new("/work/alpha")).unwrap();
        src_store.set_title(&s1.id, "Alpha architecture", false).unwrap();
        src_store.set_approval_mode(&s1.id, Some("write")).unwrap();
        src_store.append(&s1.id, message(user("Design the cache"))).unwrap();
        src_store.append(&s1.id, message(assistant("Use an LRU cache."))).unwrap();

        let s2 = src_store.create(Path::new("/work/beta")).unwrap();
        src_store.append(&s2.id, message(user("Fix tests"))).unwrap();

        // 1. Export portable JSONL filtered to alpha.
        let jsonl_path = src_dir.path().join("alpha.dove-sessions.jsonl");
        let rep = export_backup(
            &src_store,
            &jsonl_path,
            &ExportOptions { project_roots: vec![PathBuf::from("/work/alpha")], ..Default::default() },
        )
        .unwrap();
        assert_eq!(rep.sessions, 1);
        assert_eq!(rep.format, "jsonl");

        // 2. Restore into a brand-new Dove store.
        let dst_dir = TempDir::new();
        let dst_store = SessionStore::open(dst_dir.path()).unwrap();
        let scan = scan_custom_path(&jsonl_path, Some(&dst_store));
        assert_eq!(scan.sessions.len(), 1);
        assert_eq!(scan.sessions[0].title.as_deref(), Some("Alpha architecture"));
        assert_eq!(scan.sessions[0].sync_status, SyncStatus::New);

        let restored = import_sessions(&dst_store, Some(dst_dir.path()), &scan.sessions, &ImportOptions::default());
        assert_eq!(restored.imported, 1);
        let restored_id = restored.items[0].session_id.as_ref().unwrap();
        assert_eq!(restored_id, &*s1.id, "native session id preserved on clean restore");
        assert_eq!(dst_store.approval_mode(restored_id).unwrap().as_deref(), Some("write"));
        assert_eq!(dst_store.context(restored_id).unwrap().messages.len(), 2);

        // Re-scanning marks it already imported.
        let scan2 = scan_custom_path(&jsonl_path, Some(&dst_store));
        assert!(matches!(scan2.sessions[0].sync_status, SyncStatus::Imported { .. }));

        // 3. Export SQLite snapshot of whole source DB and restore missing session `s2`.
        let db_snap = src_dir.path().join("full-backup.db");
        let snap_rep = export_backup(&src_store, &db_snap, &ExportOptions::default()).unwrap();
        assert_eq!(snap_rep.sessions, 2);
        assert_eq!(snap_rep.format, "sqlite");

        let scan_db = scan_custom_path(&db_snap, Some(&dst_store));
        assert_eq!(scan_db.sessions.len(), 2);
        let new_only: Vec<_> = scan_db.sessions.into_iter().filter(|s| s.sync_status == SyncStatus::New).collect();
        assert_eq!(new_only.len(), 1);
        let restored2 = import_sessions(&dst_store, None, &new_only, &ImportOptions::default());
        assert_eq!(restored2.imported, 1);
        assert_eq!(dst_store.list_all_sessions().unwrap().len(), 2);
    }

    #[test]
    fn malicious_backup_session_id_cannot_preserve_traversal_id() {
        let dir = TempDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let backup = dir.path().join("evil.dove-sessions.jsonl");
        let rec = BackupSessionRecord {
            kind: "session".into(),
            id: "../../canary".into(),
            cwd: "/work/alpha".into(),
            title: Some("Crafted".into()),
            title_auto: false,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_001_000,
            leaf_entry_id: Some("e1".into()),
            approval_mode: None,
            import_source: None,
            import_source_id: None,
            entries: vec![BackupEntry { id: "e1".into(), parent_id: None, created_at: 1_700_000_000_000, body: message(user("hello")) }],
        };
        let header = BackupHeader {
            kind: "dove_backup".into(),
            version: BACKUP_FORMAT_VERSION,
            exported_at: 1_700_000_002_000,
            dove_version: "0.0.0".into(),
            session_count: 1,
        };
        let content = format!("{}\n{}\n", serde_json::to_string(&header).unwrap(), serde_json::to_string(&rec).unwrap());
        fs::write(&backup, content).unwrap();

        let scan = scan_custom_path(&backup, Some(&store));
        assert_eq!(scan.sessions.len(), 1);
        let spec = parse_discovered(&scan.sessions[0]).unwrap();
        assert_eq!(spec.preferred_session_id, None, "unsafe backup id must not become preferred_session_id");

        let report = import_sessions(&store, None, &scan.sessions, &ImportOptions::default());
        assert_eq!(report.imported, 1);
        let imported_id = report.items[0].session_id.as_deref().unwrap();
        assert_ne!(imported_id, "../../canary");
        assert!(crate::tools::util::is_safe_session_id(imported_id), "imported id must be safe: {imported_id:?}");

        // Same defense for crafted SQLite backups containing a traversal session ID.
        let evil_db = dir.path().join("evil.db");
        let conn = Connection::open(&evil_db).unwrap();
        conn.execute_batch(crate::session::store::SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO sessions (id, cwd, title, title_auto, created_at, updated_at, leaf_entry_id) VALUES (?1, '/work/alpha', 'Crafted SQLite', 0, 1, 2, 'e1')",
            ["../../canary-sqlite"],
        )
        .unwrap();
        let body = serde_json::to_string(&message(user("hello sqlite"))).unwrap();
        conn.execute(
            "INSERT INTO entries (id, session_id, parent_id, seq, kind, body, created_at) VALUES ('e1', ?1, NULL, 0, 'message', ?2, 1)",
            rusqlite::params!["../../canary-sqlite", body],
        )
        .unwrap();
        drop(conn);

        let scan_db = scan_custom_path(&evil_db, Some(&store));
        assert_eq!(scan_db.sessions.len(), 1);
        let spec_db = parse_discovered(&scan_db.sessions[0]).unwrap();
        assert_eq!(spec_db.preferred_session_id, None, "unsafe sqlite backup id must not become preferred_session_id");
        let report_db = import_sessions(&store, None, &scan_db.sessions, &ImportOptions::default());
        assert_eq!(report_db.imported, 1);
        let imported_db_id = report_db.items[0].session_id.as_deref().unwrap();
        assert_ne!(imported_db_id, "../../canary-sqlite");
        assert!(crate::tools::util::is_safe_session_id(imported_db_id), "imported sqlite id must be safe: {imported_db_id:?}");
    }
}
