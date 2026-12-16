use crate::canon::{canonical, hash_hex};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub seq: i64,
    pub id: String,
    pub parent: Option<String>,
    pub kind: String,
    pub agent: Option<String>,
    pub payload: Value,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RunInfo {
    pub run_id: String,
    pub started_ms: i64,
    pub replay_of: Option<String>,
    pub status: String,
    pub head: Option<String>,
    pub resumed_from: Option<String>,
    pub fork_seq: Option<i64>,
}

pub struct Log {
    conn: Connection,
}

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS runs (
  run_id     TEXT PRIMARY KEY,
  started_ms INTEGER NOT NULL,
  config     TEXT NOT NULL,
  replay_of  TEXT,
  status     TEXT NOT NULL DEFAULT 'running',
  head       TEXT
);
CREATE TABLE IF NOT EXISTS events (
  run_id  TEXT NOT NULL,
  seq     INTEGER NOT NULL,
  id      TEXT NOT NULL,
  parent  TEXT,
  kind    TEXT NOT NULL,
  agent   TEXT,
  payload TEXT NOT NULL,
  ts_ms   INTEGER NOT NULL,
  PRIMARY KEY (run_id, seq)
);";

static RUN_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Hash of the chain position and content. Never includes seq, time or run ID.
pub fn event_id(parent: Option<&str>, kind: &str, agent: Option<&str>, payload: &Value) -> String {
    hash_hex(&[
        parent.unwrap_or("").as_bytes(),
        kind.as_bytes(),
        agent.unwrap_or("").as_bytes(),
        canonical(payload).as_bytes(),
    ])
}

fn run_info(r: &rusqlite::Row) -> rusqlite::Result<RunInfo> {
    Ok(RunInfo {
        run_id: r.get(0)?,
        started_ms: r.get(1)?,
        replay_of: r.get(2)?,
        status: r.get(3)?,
        head: r.get(4)?,
        resumed_from: r.get(5)?,
        fork_seq: r.get(6)?,
    })
}

impl Log {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("open in-memory log")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA).context("create schema")?;
        // Added after v0; databases created by v0 lack these columns.
        if conn.prepare("SELECT resumed_from FROM runs LIMIT 0").is_err() {
            conn.execute("ALTER TABLE runs ADD COLUMN resumed_from TEXT", []).context("add runs.resumed_from")?;
        }
        if conn.prepare("SELECT fork_seq FROM runs LIMIT 0").is_err() {
            conn.execute("ALTER TABLE runs ADD COLUMN fork_seq INTEGER", []).context("add runs.fork_seq")?;
        }
        Ok(Self { conn })
    }

    pub fn start_run(&self, config_text: &str, replay_of: Option<&str>) -> Result<String> {
        self.insert_run(config_text, replay_of, None, None)
    }

    /// A new run that continues `from` from its end (see `scheduler::resume`).
    pub fn start_resumed_run(&self, config_text: &str, from: &str) -> Result<String> {
        self.insert_run(config_text, None, Some(from), None)
    }

    /// A new run forked from `from` at event sequence `at_seq` (see `scheduler::fork`).
    pub fn start_forked_run(&self, config_text: &str, from: &str, at_seq: i64) -> Result<String> {
        self.insert_run(config_text, None, Some(from), Some(at_seq))
    }

    fn insert_run(
        &self,
        config_text: &str,
        replay_of: Option<&str>,
        resumed_from: Option<&str>,
        fork_seq: Option<i64>,
    ) -> Result<String> {
        let started = now_ms();
        let nonce = format!("{started}:{}:{}", std::process::id(), RUN_COUNTER.fetch_add(1, Ordering::Relaxed));
        let run_id = hash_hex(&[config_text.as_bytes(), nonce.as_bytes()])[..16].to_string();
        self.conn.execute(
            "INSERT INTO runs (run_id, started_ms, config, replay_of, resumed_from, fork_seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![run_id, started, config_text, replay_of, resumed_from, fork_seq],
        )?;
        Ok(run_id)
    }

    /// Appends an event chained to the run's head.
    pub fn append(&self, run_id: &str, kind: &str, agent: Option<&str>, payload: Value) -> Result<Event> {
        let tx = self.conn.unchecked_transaction()?;
        let head: Option<String> = tx
            .query_row("SELECT head FROM runs WHERE run_id = ?1", [run_id], |r| r.get(0))
            .with_context(|| format!("no run `{run_id}`"))?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )?;
        let id = event_id(head.as_deref(), kind, agent, &payload);
        let ts_ms = now_ms();
        tx.execute(
            "INSERT INTO events (run_id, seq, id, parent, kind, agent, payload, ts_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![run_id, seq, id, head, kind, agent, canonical(&payload), ts_ms],
        )?;
        tx.execute("UPDATE runs SET head = ?1 WHERE run_id = ?2", params![id, run_id])?;
        tx.commit()?;
        Ok(Event { seq, id, parent: head, kind: kind.to_string(), agent: agent.map(str::to_string), payload, ts_ms })
    }

    pub fn events(&self, run_id: &str, after_seq: i64) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, id, parent, kind, agent, payload, ts_ms FROM events
             WHERE run_id = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![run_id, after_seq], |r| {
            let payload: String = r.get(5)?;
            // A corrupt payload must fail loudly: read as `Null` it would silently vanish from a replay.
            let payload = serde_json::from_str(&payload)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e)))?;
            Ok(Event {
                seq: r.get(0)?,
                id: r.get(1)?,
                parent: r.get(2)?,
                kind: r.get(3)?,
                agent: r.get(4)?,
                payload,
                ts_ms: r.get(6)?,
            })
        })?;
        let events = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(events)
    }

    pub fn finish(&self, run_id: &str, status: &str) -> Result<()> {
        self.conn.execute("UPDATE runs SET status = ?1 WHERE run_id = ?2", params![status, run_id])?;
        Ok(())
    }

    /// Run metadata plus the config text it ran with.
    pub fn run(&self, run_id: &str) -> Result<Option<(RunInfo, String)>> {
        let found = self
            .conn
            .query_row(
                "SELECT run_id, started_ms, replay_of, status, head, resumed_from, fork_seq, config FROM runs WHERE run_id = ?1",
                [run_id],
                |r| Ok((run_info(r)?, r.get::<_, String>(7)?)),
            )
            .optional()?;
        Ok(found)
    }

    pub fn runs(&self) -> Result<Vec<RunInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT run_id, started_ms, replay_of, status, head, resumed_from, fork_seq FROM runs ORDER BY started_ms DESC, run_id",
        )?;
        let rows = stmt.query_map([], run_info)?;
        let runs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(runs)
    }
}

#[cfg(test)]
#[path = "tests/log.rs"]
mod tests;
