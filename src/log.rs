use crate::canon::{canonical, hash_hex};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, PartialEq)]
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
    })
}

impl Log {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.execute_batch(SCHEMA).context("create schema")?;
        // Added after v0; databases created by v0 lack it.
        if conn.prepare("SELECT resumed_from FROM runs LIMIT 0").is_err() {
            conn.execute("ALTER TABLE runs ADD COLUMN resumed_from TEXT", []).context("add runs.resumed_from")?;
        }
        Ok(Self { conn })
    }

    pub fn start_run(&self, config_text: &str, replay_of: Option<&str>) -> Result<String> {
        self.insert_run(config_text, replay_of, None)
    }

    /// A new run that continues `from` (see `scheduler::resume`).
    pub fn start_resumed_run(&self, config_text: &str, from: &str) -> Result<String> {
        self.insert_run(config_text, None, Some(from))
    }

    fn insert_run(&self, config_text: &str, replay_of: Option<&str>, resumed_from: Option<&str>) -> Result<String> {
        let started = now_ms();
        let nonce = format!("{started}:{}:{}", std::process::id(), RUN_COUNTER.fetch_add(1, Ordering::Relaxed));
        let run_id = hash_hex(&[config_text.as_bytes(), nonce.as_bytes()])[..16].to_string();
        self.conn.execute(
            "INSERT INTO runs (run_id, started_ms, config, replay_of, resumed_from) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run_id, started, config_text, replay_of, resumed_from],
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
            Ok(Event {
                seq: r.get(0)?,
                id: r.get(1)?,
                parent: r.get(2)?,
                kind: r.get(3)?,
                agent: r.get(4)?,
                payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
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
                "SELECT run_id, started_ms, replay_of, status, head, resumed_from, config FROM runs WHERE run_id = ?1",
                [run_id],
                |r| Ok((run_info(r)?, r.get::<_, String>(6)?)),
            )
            .optional()?;
        Ok(found)
    }

    pub fn runs(&self) -> Result<Vec<RunInfo>> {
        let mut stmt = self
            .conn
            .prepare("SELECT run_id, started_ms, replay_of, status, head, resumed_from FROM runs ORDER BY started_ms DESC, run_id")?;
        let rows = stmt.query_map([], run_info)?;
        let runs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_log() -> (tempfile::TempDir, Log) {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        (dir, log)
    }

    #[test]
    fn identical_runs_have_identical_ids_and_heads() {
        let (_dir, log) = temp_log();
        let r1 = log.start_run("cfg", None).unwrap();
        let r2 = log.start_run("cfg", Some(r1.as_str())).unwrap();
        assert_ne!(r1, r2);
        for r in [r1.as_str(), r2.as_str()] {
            log.append(r, "run.start", None, json!({})).unwrap();
            log.append(r, "board.write", Some("a"), json!({"kind": "q", "data": {"text": "hi"}})).unwrap();
        }
        let ids = |r: &str| log.events(r, 0).unwrap().into_iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids(r1.as_str()), ids(r2.as_str()));
        let (i1, _) = log.run(&r1).unwrap().unwrap();
        let (i2, _) = log.run(&r2).unwrap().unwrap();
        assert_eq!(i1.head, i2.head);
        assert_eq!(i2.replay_of.as_deref(), Some(r1.as_str()));
    }

    #[test]
    fn events_chain_and_filter_by_seq() {
        let (_dir, log) = temp_log();
        let r = log.start_run("cfg", None).unwrap();
        let a = log.append(&r, "x", None, json!({"n": 1})).unwrap();
        let b = log.append(&r, "y", Some("ag"), json!({"n": 2})).unwrap();
        assert_eq!(a.parent, None);
        assert_eq!(b.parent.as_deref(), Some(a.id.as_str()));
        assert_eq!((a.seq, b.seq), (1, 2));
        let after = log.events(&r, 1).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].payload, json!({"n": 2}));
        assert_eq!(after[0].agent.as_deref(), Some("ag"));
    }

    #[test]
    fn payload_and_agent_change_the_id() {
        assert_ne!(event_id(None, "k", None, &json!({"a": 1})), event_id(None, "k", None, &json!({"a": 2})));
        assert_ne!(event_id(None, "k", Some("x"), &json!({})), event_id(None, "k", Some("y"), &json!({})));
    }

    #[test]
    fn resumed_runs_record_where_they_came_from() {
        let (_dir, log) = temp_log();
        let r1 = log.start_run("cfg", None).unwrap();
        let r2 = log.start_resumed_run("cfg", &r1).unwrap();
        let (info, _) = log.run(&r2).unwrap().unwrap();
        assert_eq!((info.resumed_from.as_deref(), info.replay_of), (Some(r1.as_str()), None));
    }

    #[test]
    fn opening_a_v0_database_adds_the_resumed_from_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        Connection::open(&path).unwrap().execute_batch(SCHEMA).unwrap();
        let log = Log::open(&path).unwrap();
        let r = log.start_resumed_run("cfg", "older").unwrap();
        assert_eq!(log.run(&r).unwrap().unwrap().0.resumed_from.as_deref(), Some("older"));
    }

    #[test]
    fn finish_and_list_runs() {
        let (_dir, log) = temp_log();
        let r = log.start_run("cfg text", None).unwrap();
        log.finish(&r, "done").unwrap();
        let runs = log.runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "done");
        let (_, cfg) = log.run(&r).unwrap().unwrap();
        assert_eq!(cfg, "cfg text");
        assert!(log.run("missing").unwrap().is_none());
    }
}
