//! Every firing of every session, in `agent_dir/guards.db`: the stats per
//! guard are sums over it, and "this was wrong" marks one firing. It also
//! keeps the user's marks on backtest hits (helpful / false alarm), the
//! corrections the user made and the guards suggested from them
//! ([`super::learn`]).

use std::path::Path;

use anyhow::Context as _;
use dove_agent_model::{GuardFiring, GuardResponse, GuardStats, GuardTrigger};
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS firings (
    id TEXT PRIMARY KEY,
    guard TEXT NOT NULL,
    session TEXT,
    response TEXT NOT NULL,
    tokens_saved INTEGER NOT NULL DEFAULT 0,
    tokens_wasted INTEGER NOT NULL DEFAULT 0,
    judge_cost_usd REAL NOT NULL DEFAULT 0,
    false_alarm INTEGER NOT NULL DEFAULT 0,
    auto_continue INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS firings_guard ON firings (guard);
CREATE TABLE IF NOT EXISTS backtest_marks (
    guard TEXT NOT NULL,
    hit TEXT NOT NULL,
    helpful INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (guard, hit)
);
CREATE TABLE IF NOT EXISTS corrections (
    key TEXT NOT NULL,
    cwd TEXT,
    session TEXT,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS corrections_key ON corrections (key);
CREATE TABLE IF NOT EXISTS suggestions (
    id TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    cwd TEXT,
    status TEXT NOT NULL,
    body TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS suggestions_key ON suggestions (key);
";

pub(crate) fn open(agent_dir: &Path) -> anyhow::Result<Connection> {
    let path = agent_dir.join("guards.db");
    let db = Connection::open(&path).with_context(|| format!("can't open {}", path.display()))?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    db.execute_batch(SCHEMA)?;
    let has_auto_continue: bool = {
        let mut stmt = db.prepare("PRAGMA table_info(firings)")?;
        let mut rows = stmt.query([])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            if row.get::<_, String>(1)?.eq_ignore_ascii_case("auto_continue") {
                found = true;
                break;
            }
        }
        found
    };
    if !has_auto_continue {
        db.execute("ALTER TABLE firings ADD COLUMN auto_continue INTEGER NOT NULL DEFAULT 0", [])?;
    }
    Ok(db)
}

fn response_key(response: GuardResponse) -> &'static str {
    super::spec::response_name(response)
}

/// Record a firing (again with the same id: its pause answered, it is
/// replaced).
pub(crate) fn record(agent_dir: &Path, session: Option<&str>, firing: &GuardFiring) -> anyhow::Result<()> {
    let db = open(agent_dir)?;
    let judge = match &firing.trigger {
        GuardTrigger::Judge { cost_usd, .. } => *cost_usd,
        _ => 0.0,
    };
    let auto_continue = i64::from(firing.auto_continued_secs.is_some());
    db.execute(
        "INSERT INTO firings (id, guard, session, response, tokens_saved, tokens_wasted, judge_cost_usd, auto_continue, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (id) DO UPDATE SET response = ?4, tokens_saved = ?5, tokens_wasted = ?6, judge_cost_usd = ?7, auto_continue = ?8",
        params![
            &*firing.id,
            &*firing.guard,
            session,
            response_key(firing.response),
            firing.tokens_saved.unwrap_or(0) as i64,
            firing.tokens_wasted as i64,
            judge,
            auto_continue,
            firing.at
        ],
    )?;
    // Guards another firing acted for: fires, not nudges or pauses.
    for also in &firing.also {
        db.execute(
            "INSERT INTO firings (id, guard, session, response, at) VALUES (?1, ?2, ?3, 'also', ?4)
             ON CONFLICT (id) DO NOTHING",
            params![&*also.id, &*also.guard, session, firing.at],
        )?;
    }
    Ok(())
}

/// Each guard's totals (firings, and its backtest hits the user marked),
/// newest firing first.
pub fn stats(agent_dir: &Path) -> Vec<GuardStats> {
    let read = || -> anyhow::Result<Vec<GuardStats>> {
        let db = open(agent_dir)?;
        let mut statement = db.prepare(
            "SELECT guard, COUNT(*),
                    SUM(response = 'nudge'), SUM(response = 'rewind'), SUM(response = 'pause'),
                    SUM(auto_continue), SUM(false_alarm), SUM(tokens_saved), SUM(tokens_wasted), SUM(judge_cost_usd), MAX(at)
             FROM firings GROUP BY guard ORDER BY MAX(at) DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(GuardStats {
                guard: row.get::<_, String>(0)?.into(),
                fires: row.get::<_, i64>(1)? as u64,
                nudges: row.get::<_, i64>(2)? as u64,
                rewinds: row.get::<_, i64>(3)? as u64,
                pauses: row.get::<_, i64>(4)? as u64,
                auto_continues: row.get::<_, i64>(5)? as u64,
                false_alarms: row.get::<_, i64>(6)? as u64,
                tokens_saved: row.get::<_, i64>(7)? as u64,
                tokens_wasted: row.get::<_, i64>(8)? as u64,
                judge_cost_usd: row.get(9)?,
                last_at: row.get(10)?,
                ..GuardStats::default()
            })
        })?;
        let mut all: Vec<GuardStats> = rows.collect::<Result<_, _>>()?;
        let mut statement = db.prepare("SELECT guard, SUM(helpful), SUM(NOT helpful) FROM backtest_marks GROUP BY guard")?;
        let marks =
            statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64, row.get::<_, i64>(2)? as u64)))?;
        for mark in marks {
            let (guard, helpful, wrong) = mark?;
            let at = match all.iter().position(|stats| *stats.guard == *guard) {
                Some(at) => at,
                None => {
                    all.push(GuardStats { guard: guard.into(), ..GuardStats::default() });
                    all.len() - 1
                }
            };
            all[at].backtest_helpful = helpful;
            all[at].backtest_false_alarms = wrong;
        }
        Ok(all)
    };
    read().unwrap_or_else(|error| {
        log::warn!("can't read the guard stats: {error:#}");
        Vec::new()
    })
}

/// Mark backtest hit `hit` of `guard` helpful (`Some(true)`), a false alarm
/// (`Some(false)`), or neither.
pub fn mark_backtest_hit(agent_dir: &Path, guard: &str, hit: &str, verdict: Option<bool>) -> anyhow::Result<()> {
    let db = open(agent_dir)?;
    match verdict {
        Some(helpful) => db.execute(
            "INSERT INTO backtest_marks (guard, hit, helpful, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (guard, hit) DO UPDATE SET helpful = ?3, at = ?4",
            params![guard, hit, helpful as i64, crate::agent_loop::now_ms()],
        )?,
        None => db.execute("DELETE FROM backtest_marks WHERE guard = ?1 AND hit = ?2", params![guard, hit])?,
    };
    Ok(())
}

/// The marks on `guard`'s backtest hits, by hit.
pub(crate) fn backtest_marks(agent_dir: &Path, guard: &str) -> std::collections::HashMap<String, bool> {
    let read = || -> anyhow::Result<std::collections::HashMap<String, bool>> {
        let db = open(agent_dir)?;
        let mut statement = db.prepare("SELECT hit, helpful FROM backtest_marks WHERE guard = ?1")?;
        let rows = statement.query_map([guard], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    read().unwrap_or_default()
}

/// Mark firing `firing` a false alarm ("this was wrong"), or not.
pub fn mark_false_alarm(agent_dir: &Path, firing: &str, wrong: bool) -> anyhow::Result<()> {
    let db = open(agent_dir)?;
    let changed = db.execute("UPDATE firings SET false_alarm = ?2 WHERE id = ?1", params![firing, wrong as i64])?;
    anyhow::ensure!(changed == 1, "there is no guard firing `{firing}`");
    Ok(())
}

/// Whether firing `firing` was marked a false alarm.
pub fn is_false_alarm(agent_dir: &Path, firing: &str) -> bool {
    open(agent_dir)
        .and_then(|db| {
            Ok(db.query_row("SELECT false_alarm FROM firings WHERE id = ?1", [firing], |row| row.get::<_, i64>(0)).optional()?)
        })
        .ok()
        .flatten()
        .is_some_and(|flag| flag != 0)
}
