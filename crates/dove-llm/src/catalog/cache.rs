//! `models.db` in the agent directory: the last models each local server
//! and signed-in provider reported, so a restart starts from them instead
//! of the bundled snapshot alone.

use std::{collections::BTreeMap, path::Path, time::Duration};

use anyhow::Context as _;
use rusqlite::{Connection, params};

use crate::types::Model;

/// Rows written by another layout are ignored (and replaced on refresh).
const VERSION: i64 = 1;
/// Every row's source; an earlier build's catalog download rows
/// (`models.dev`) are dropped on open.
const SOURCE_DISCOVERY: &str = "discovery";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS model_cache (
    provider_id TEXT NOT NULL,
    source TEXT NOT NULL,
    version INTEGER NOT NULL,
    models TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (provider_id, source)
);
";

pub struct ModelCache {
    db: Connection,
}

impl ModelCache {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let db = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(SCHEMA)?;
        db.execute("DELETE FROM model_cache WHERE source != ?1", params![SOURCE_DISCOVERY])?;
        Ok(Self { db })
    }

    /// The last models each local server reported.
    pub fn discovered(&self) -> anyhow::Result<BTreeMap<String, Vec<Model>>> {
        let mut statement =
            self.db.prepare("SELECT provider_id, models FROM model_cache WHERE source = ?1 AND version = ?2")?;
        let rows = statement.query_map(params![SOURCE_DISCOVERY, VERSION], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut discovered = BTreeMap::new();
        for row in rows {
            let (provider, json) = row?;
            match serde_json::from_str::<Vec<Model>>(&json) {
                Ok(models) => {
                    discovered.insert(provider, models);
                }
                Err(err) => log::warn!("models.db: dropping the cached {provider} models: {err}"),
            }
        }
        Ok(discovered)
    }

    pub fn store_discovered(&self, provider: &str, models: &[Model], now_ms: i64) -> anyhow::Result<()> {
        self.put(provider, SOURCE_DISCOVERY, &serde_json::to_string(models)?, now_ms)
    }

    fn put(&self, provider: &str, source: &str, json: &str, now_ms: i64) -> anyhow::Result<()> {
        self.db.execute(
            "INSERT INTO model_cache (provider_id, source, version, models, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (provider_id, source) DO UPDATE SET version = ?3, models = ?4, updated_at = ?5",
            params![provider, source, VERSION, json, now_ms],
        )?;
        Ok(())
    }

    /// When `provider` was last written from `source` (tests).
    #[cfg(test)]
    fn updated_at(&self, provider: &str, source: &str) -> Option<i64> {
        use rusqlite::OptionalExtension as _;
        self.db
            .query_row(
                "SELECT updated_at FROM model_cache WHERE provider_id = ?1 AND source = ?2",
                params![provider, source],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::bundled;

    #[test]
    fn round_trips_discovered_models() {
        let dir = std::env::temp_dir().join(format!("dove-llm-cache-{}", std::process::id()));
        let path = dir.join("models.db");
        let _ = std::fs::remove_file(&path);
        let cache = ModelCache::open(&path).unwrap();
        let models = bundled::map_provider(&bundled::snapshot()["anthropic"]);
        cache.store_discovered("ollama", &models[..2], 2_000).unwrap();
        drop(cache);

        let cache = ModelCache::open(&path).unwrap();
        assert_eq!(cache.discovered().unwrap()["ollama"], models[..2].to_vec());
        assert_eq!(cache.updated_at("ollama", SOURCE_DISCOVERY), Some(2_000));
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
