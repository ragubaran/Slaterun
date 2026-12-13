# Slaterun v0 Implementation Plan

_Status: shipped, 2026-10-29. All 14 tasks implemented, final-review fixes and the review's Recommendations applied, 53 tests passing at ship (56 as of 2026-11-07), merged to `main`. This file is kept as the historical build record; it is not re-executed. Post-ship changes are recorded as addenda on the task they touch. Upcoming work, including [proposal-feature.md](proposal-feature.md), is tracked under [After v0](#after-v0)._

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `slaterun` v0 ("easy mode"): one Rust binary that runs YAML-defined agents on a shared board, records every event in a hash-chained SQLite log, replays any run exactly with zero outside calls, caps spend, stops loops, and shows runs in a local web viewer.

**Architecture:**
- **Shape:** a single crate (library plus `slaterun` binary) on tokio.
- **State:** `log.rs` is the only writer of state.
- **Side effects:** `effects.rs` is the only place that decides whether an outside action happens. Live mode performs it; replay mode pops the recorded result.
- **Flow:** the scheduler runs one wake at a time, so v0 is deterministic. The flow is: board scan → wake queue → model or script step → end checks.

**Tech Stack:**
- Rust (edition 2024, MSRV 1.89) on tokio. The plan first said 1.85; `30028ae` corrected it because the locked `rusqlite` needs 1.89. Task 1's code below keeps the original value.
- `serde`, `serde_json`, `serde_yaml_ng` for config and JSON
- `rusqlite` (bundled) for storage, `blake3` for hashing
- `reqwest` (rustls) for HTTP, `rmcp` for MCP
- `axum` for the viewer, `clap` for the CLI, `anyhow` for errors
- Tests: `tempfile`, `tower`

**Spec:**
- [design.md](design.md): behaviour and contracts.
- [architecture.md](architecture.md): modules and storage.
- [product.md](product.md): context.

Read design.md before starting any task.

## Global Constraints
- **Crate:** a single crate `slaterun` (lib and bin). Rust edition 2024, `rust-version = "1.89"` (originally 1.85, see Tech Stack), `license = "Apache-2.0"`.
- **Licenses:** no GPL or LGPL dependencies.
- **No Docker** anywhere.
- **Platforms:** Unix only in v0 (Linux and macOS; Windows via WSL2). The shell is `sh -c`.
- **Canonical JSON** is our own implementation: object keys sorted bytewise, no whitespace. Never rely on serde_json's map order.
- **Event ID** = BLAKE3 over the length-prefixed parts `parent`, `kind`, `agent` and the canonical `payload`.
  - Never hash `seq`, `ts_ms` or the run ID.
- **Effect requests** never contain run IDs, timestamps, absolute paths or API keys.
- **`prompt_cache_key`** = the agent name.
- **API keys** are read from the environment when a request is sent, and only ever go in HTTP headers.
- **The UI** binds `127.0.0.1` only and renders payloads with `textContent` only.
- **Defaults:**
  - `max_tokens` 16000
  - `max_turns` 20
  - `loop_threshold` 3
  - script and function timeout 30 s
  - shell timeout 120 s
  - output cap 50,000 characters
  - HTTP timeout 600 s
  - 3 retries on 429 and 5xx
- **Dependency majors:** use the ones given in Task 1. If one no longer resolves, take the newest major and fix the compile errors without changing behaviour.

## Review Focus
1. **Replay after the responses file is deleted, and with no absolute paths in events, must still be identical.** Pinned in Task 12, `research_run_finishes_and_replays_identically_without_responses`.
2. **A model returns tool-call arguments that are not JSON.** It should get an error result, and the run should continue without panicking. Pinned in Task 6 (parse) and Task 12, `malformed_tool_arguments_are_rejected_and_the_run_continues`.
3. **Non-English (CJK) prompts must still be reserved pessimistically by the budget.** Pinned in Task 8, `cjk_input_is_overestimated`.
4. **Model output containing HTML must show as text in the viewer, never as markup.** Pinned in Task 13, `page_never_injects_html`.
5. **A script or function that hangs must be killed at its timeout,** and the run must continue with `script.error`. Pinned in Task 9, `hanging_command_times_out`, and Task 12, `script_participants_write_entries_and_survive_timeouts`.

---

### Task 1: Scaffold the crate and canonical JSON

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `src/lib.rs`, `src/main.rs`, `src/canon.rs`

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `canon::canonical(v: &serde_json::Value) -> String`
  - `canon::hash_hex(parts: &[&[u8]]) -> String`, which returns 64 lowercase hex characters.

- [x] **Step 1: Initialise the repo and crate**

```bash
cd /Users/ragu/Code/Slaterun
git init
cargo init --name slaterun --bin
cargo add anyhow blake3 futures serde_json serde_yaml_ng
cargo add serde --features derive
cargo add tokio --features full
cargo add clap --features derive
cargo add axum@0.8
cargo add reqwest@0.12 --no-default-features --features json,rustls-tls
cargo add rusqlite --features bundled
cargo add rmcp --features client,transport-child-process
cargo add --dev tempfile
cargo add --dev tower --features util
```

Then make the `[package]` section of `Cargo.toml` read:

```toml
[package]
name = "slaterun"
version = "0.0.1"
edition = "2024"
rust-version = "1.85"
license = "Apache-2.0"
description = "Slaterun: agent runtime with a built-in flight recorder"
```

Write `.gitignore`:

```gitignore
/target
*.db
*.db-wal
*.db-shm
```

Write `src/main.rs` (replaced in Task 14):

```rust
fn main() {
    println!("slaterun {}", env!("CARGO_PKG_VERSION"));
}
```

Write `src/lib.rs`:

```rust
pub mod canon;
```

- [x] **Step 2: Write the failing tests**

Create `src/canon.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn key_order_does_not_change_canonical_form() {
        let a: Value = serde_json::from_str(r#"{"b":1,"a":{"d":[2,{"y":1,"x":0}],"c":"é"}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a":{"c":"é","d":[2,{"x":0,"y":1}]},"b":1}"#).unwrap();
        assert_eq!(canonical(&a), canonical(&b));
        assert_eq!(canonical(&a), r#"{"a":{"c":"é","d":[2,{"x":0,"y":1}]},"b":1}"#);
    }

    #[test]
    fn scalars_and_empty_containers() {
        assert_eq!(canonical(&json!({})), "{}");
        assert_eq!(canonical(&json!([])), "[]");
        assert_eq!(canonical(&json!(null)), "null");
        assert_eq!(canonical(&json!("a\"b")), r#""a\"b""#);
    }

    #[test]
    fn hash_separates_parts_and_is_hex() {
        assert_ne!(hash_hex(&[b"ab", b"c"]), hash_hex(&[b"a", b"bc"]));
        let h = hash_hex(&[b"x"]);
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(h, hash_hex(&[b"x"]));
    }
}
```

- [x] **Step 3: Run the tests to verify they fail**

Run: `cargo test canon`
Expected: compile error `cannot find function canonical`.

- [x] **Step 4: Implement**

Insert above the test module in `src/canon.rs`:

```rust
use serde_json::Value;

/// Canonical JSON: object keys sorted bytewise, no whitespace.
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).expect("string serializes"));
                out.push(':');
                write_canonical(&map[k.as_str()], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&serde_json::to_string(scalar).expect("scalar serializes")),
    }
}

/// BLAKE3 over length-prefixed parts, as 64 lowercase hex characters.
pub fn hash_hex(parts: &[&[u8]]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().to_hex().to_string()
}
```

- [x] **Step 5: Run the tests to verify they pass**

Run: `cargo test canon`
Expected: 3 passed.

- [x] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock .gitignore src/ *.md
git commit -m "feat: scaffold slaterun crate with canonical JSON and hashing"
```

---

### Task 2: Event log

**Files:**
- Create: `src/log.rs`
- Modify: `src/lib.rs` (add `pub mod log;`)

**Interfaces:**
- Consumes: `canon::{canonical, hash_hex}`.
- Produces:
  - `log::Event { seq: i64, id: String, parent: Option<String>, kind: String, agent: Option<String>, payload: Value, ts_ms: i64 }`. Derives `Serialize`, `Clone`, `Debug` and `PartialEq`.
  - `log::RunInfo { run_id, started_ms, replay_of: Option<String>, status, head: Option<String> }`. Derives `Serialize`.
  - `log::event_id(parent: Option<&str>, kind: &str, agent: Option<&str>, payload: &Value) -> String`
  - `log::Log` with these methods:
    - `Log::open(&Path) -> Result<Log>`
    - `start_run(&self, config_text: &str, replay_of: Option<&str>) -> Result<String>`
    - `append(&self, run_id: &str, kind: &str, agent: Option<&str>, payload: Value) -> Result<Event>`
    - `events(&self, run_id: &str, after_seq: i64) -> Result<Vec<Event>>`
    - `finish(&self, run_id: &str, status: &str) -> Result<()>`
    - `run(&self, run_id: &str) -> Result<Option<(RunInfo, String)>>`, where the `String` is the config text.
    - `runs(&self) -> Result<Vec<RunInfo>>`

- [x] **Step 1: Write the failing tests**

Add `pub mod log;` to `src/lib.rs`. Create `src/log.rs` containing only:

```rust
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
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test log::`
Expected: compile error `cannot find type Log`.

- [x] **Step 3: Implement**

Insert above the test module in `src/log.rs`:

```rust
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
    Ok(RunInfo { run_id: r.get(0)?, started_ms: r.get(1)?, replay_of: r.get(2)?, status: r.get(3)?, head: r.get(4)? })
}

impl Log {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.execute_batch(SCHEMA).context("create schema")?;
        Ok(Self { conn })
    }

    pub fn start_run(&self, config_text: &str, replay_of: Option<&str>) -> Result<String> {
        let started = now_ms();
        let nonce = format!("{started}:{}:{}", std::process::id(), RUN_COUNTER.fetch_add(1, Ordering::Relaxed));
        let run_id = hash_hex(&[config_text.as_bytes(), nonce.as_bytes()])[..16].to_string();
        self.conn.execute(
            "INSERT INTO runs (run_id, started_ms, config, replay_of) VALUES (?1, ?2, ?3, ?4)",
            params![run_id, started, config_text, replay_of],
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
                "SELECT run_id, started_ms, replay_of, status, head, config FROM runs WHERE run_id = ?1",
                [run_id],
                |r| Ok((run_info(r)?, r.get::<_, String>(5)?)),
            )
            .optional()?;
        Ok(found)
    }

    pub fn runs(&self) -> Result<Vec<RunInfo>> {
        let mut stmt = self
            .conn
            .prepare("SELECT run_id, started_ms, replay_of, status, head FROM runs ORDER BY started_ms DESC, run_id")?;
        let rows = stmt.query_map([], run_info)?;
        let runs = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(runs)
    }
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test log::`
Expected: 4 passed.

- [x] **Step 5: Commit**

```bash
git add src/log.rs src/lib.rs
git commit -m "feat: hash-chained SQLite event log"
```

---

### Task 3: Board

**Files:**
- Create: `src/board.rs`
- Modify: `src/lib.rs` (add `pub mod board;`)

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `board::FieldType`, with variants `String`, `Number`, `Integer`, `Boolean`, `Object` and `Array`. It deserializes from lowercase names and has `json_type(self) -> &'static str`.
  - `board::Fields = BTreeMap<String, FieldType>`
  - `board::Kinds = BTreeMap<String, Fields>`
  - `board::check_fields(&Fields, &Value) -> Result<(), String>`
  - `board::validate(&Kinds, kind: &str, data: &Value) -> Result<(), String>`
  - `board::schema_for(&Fields) -> Value`
  - `board::Entry { n: u64, kind: String, data: Value, by: String }`. Derives `Serialize`, `Deserialize` and `Clone`.
  - `board::Board { pub entries: Vec<Entry> }` with these methods:
    - `push(&mut self, kind: &str, data: Value, by: &str) -> Entry`
    - `count_upto(&self, kind: &str, idx: usize) -> usize`
    - `view(&self, kinds: &[String]) -> Vec<&Entry>`

- [x] **Step 1: Write the failing tests**

Add `pub mod board;` to `src/lib.rs`. Create `src/board.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kinds() -> Kinds {
        let mut f = Fields::new();
        f.insert("claim".into(), FieldType::String);
        f.insert("score".into(), FieldType::Integer);
        BTreeMap::from([("finding".to_string(), f)])
    }

    #[test]
    fn validates_fields() {
        let k = kinds();
        assert!(validate(&k, "finding", &json!({"claim": "x", "score": 3})).is_ok());
        assert_eq!(validate(&k, "finding", &json!({"claim": "x"})).unwrap_err(), "missing field `score`");
        assert_eq!(validate(&k, "finding", &json!({"claim": 1, "score": 3})).unwrap_err(), "field `claim` must be string");
        assert_eq!(validate(&k, "finding", &json!({"claim": "x", "score": 1.5})).unwrap_err(), "field `score` must be integer");
        assert_eq!(validate(&k, "finding", &json!({"claim": "x", "score": 3, "z": 0})).unwrap_err(), "unknown field `z`");
        assert_eq!(validate(&k, "nope", &json!({})).unwrap_err(), "unknown kind `nope`");
        assert_eq!(validate(&k, "finding", &json!("text")).unwrap_err(), "data must be a JSON object");
    }

    #[test]
    fn schema_lists_required_fields() {
        let s = schema_for(&kinds()["finding"]);
        assert_eq!(s["properties"]["score"]["type"], "integer");
        assert_eq!(s["required"], json!(["claim", "score"]));
        assert_eq!(s["additionalProperties"], false);
    }

    #[test]
    fn board_counts_and_views_in_order() {
        let mut b = Board::default();
        b.push("q", json!({}), "run");
        b.push("f", json!({"i": 1}), "a");
        let last = b.push("f", json!({"i": 2}), "a");
        assert_eq!(last.n, 3);
        assert_eq!(b.count_upto("f", 1), 1);
        assert_eq!(b.count_upto("f", 2), 2);
        let v = b.view(&["f".to_string()]);
        assert_eq!(v.iter().map(|e| e.n).collect::<Vec<_>>(), vec![2, 3]);
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test board::`
Expected: compile error `cannot find type Kinds`.

- [x] **Step 3: Implement**

Insert above the test module in `src/board.rs`:

```rust
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
}

impl FieldType {
    pub fn json_type(self) -> &'static str {
        match self {
            FieldType::String => "string",
            FieldType::Number => "number",
            FieldType::Integer => "integer",
            FieldType::Boolean => "boolean",
            FieldType::Object => "object",
            FieldType::Array => "array",
        }
    }

    fn matches(self, v: &Value) -> bool {
        match self {
            FieldType::String => v.is_string(),
            FieldType::Number => v.is_number(),
            FieldType::Integer => v.is_i64() || v.is_u64(),
            FieldType::Boolean => v.is_boolean(),
            FieldType::Object => v.is_object(),
            FieldType::Array => v.is_array(),
        }
    }
}

pub type Fields = BTreeMap<String, FieldType>;
pub type Kinds = BTreeMap<String, Fields>;

/// Every declared field present with the right type, and nothing undeclared.
pub fn check_fields(fields: &Fields, data: &Value) -> Result<(), String> {
    let obj = data.as_object().ok_or("data must be a JSON object")?;
    for (name, ty) in fields {
        let v = obj.get(name).ok_or_else(|| format!("missing field `{name}`"))?;
        if !ty.matches(v) {
            return Err(format!("field `{name}` must be {}", ty.json_type()));
        }
    }
    if let Some(extra) = obj.keys().find(|k| !fields.contains_key(*k)) {
        return Err(format!("unknown field `{extra}`"));
    }
    Ok(())
}

pub fn validate(kinds: &Kinds, kind: &str, data: &Value) -> Result<(), String> {
    let fields = kinds.get(kind).ok_or_else(|| format!("unknown kind `{kind}`"))?;
    check_fields(fields, data)
}

/// JSON Schema for a field map, used in prompts and tool definitions.
pub fn schema_for(fields: &Fields) -> Value {
    let props: serde_json::Map<String, Value> =
        fields.iter().map(|(n, t)| (n.clone(), json!({"type": t.json_type()}))).collect();
    json!({
        "type": "object",
        "properties": props,
        "required": fields.keys().collect::<Vec<_>>(),
        "additionalProperties": false,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub n: u64,
    pub kind: String,
    pub data: Value,
    pub by: String,
}

#[derive(Debug, Default)]
pub struct Board {
    pub entries: Vec<Entry>,
}

impl Board {
    pub fn push(&mut self, kind: &str, data: Value, by: &str) -> Entry {
        let entry = Entry { n: self.entries.len() as u64 + 1, kind: kind.to_string(), data, by: by.to_string() };
        self.entries.push(entry.clone());
        entry
    }

    /// Entries of `kind` among the first `idx + 1` entries.
    pub fn count_upto(&self, kind: &str, idx: usize) -> usize {
        self.entries.iter().take(idx + 1).filter(|e| e.kind == kind).count()
    }

    /// Entries of the given kinds, oldest first.
    pub fn view(&self, kinds: &[String]) -> Vec<&Entry> {
        self.entries.iter().filter(|e| kinds.iter().any(|k| *k == e.kind)).collect()
    }
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test board::`
Expected: 3 passed.

- [x] **Step 5: Commit**

```bash
git add src/board.rs src/lib.rs
git commit -m "feat: board entries, field validation and kind schemas"
```

---

### Task 4: Config

> **Post-ship addendum, 2026-10-29:** the review's Recommendations hardened validation: `Trigger` moved to `#[serde(untagged, deny_unknown_fields)]` so a typo'd key in `on: {kind, min}` is rejected instead of silently ignored; model prices (`input`, `output`, `cached_input`, `cache_write`) must be non-negative; `max_tokens`, `max_turns`, `loop_threshold` and `timeout_secs` must each be at least 1 (design.md §2). New test: `rejects_negative_prices_and_zero_numeric_bounds`.

**Files:**
- Create: `src/config.rs`
- Modify: `src/lib.rs` (add `pub mod config;`)

**Interfaces:**
- Consumes: `board::{self, Kinds, Fields, validate}`.
- Produces:
  - `config::BUILTIN_PROVIDERS: [&str; 4]`
  - `config::Config { models: BTreeMap<String, Price>, providers: BTreeMap<String, ProviderCfg>, board: Kinds, functions: BTreeMap<String, FunctionCfg>, agents: BTreeMap<String, AgentCfg>, run: RunCfg, base_dir: PathBuf }`
  - `Price { input: f64, output: f64, cached_input: Option<f64>, cache_write: Option<f64> }`. Derives `Copy`.
  - `ProviderCfg { kind: ProviderKind, base_url: Option<String>, api_key_env: Option<String>, responses: Option<PathBuf> }`
  - `ProviderKind`, with variants `Openai`, `Anthropic` and `Script`.
  - `Approve`, with variants `Ask` (default), `Auto` and `Deny`.
  - `FunctionCfg { description, input: Fields, run: Vec<String>, approve: Approve, timeout_secs: u64 }`
  - `Trigger`, with variants `Kind(String)` and `Min { kind, min }`, plus `kind(&self) -> &str` and `min(&self) -> usize`.
  - `Toolset`, with variants `Think`, `Fs { approve }`, `Shell { approve }` and `Mcp { command, args, approve }`.
  - `AgentCfg { model: Option<String>, run: Option<Vec<String>>, instruction: String, on: Trigger, reads: Vec<String>, writes: Vec<String>, toolsets: Vec<Toolset>, functions: Vec<String>, max_tokens: u32, max_turns: u32, loop_threshold: u32, timeout_secs: u64, extra: Map<String, Value> }`. Derives `Clone`.
  - `RunCfg { post: BTreeMap<String, Value>, until: Option<String>, budget: BudgetCfg }`
  - `BudgetCfg { usd: Option<f64>, steps: Option<u32> }`. Derives `Default` and `Copy`.
  - `config::load(&Path) -> Result<(Config, String)>`. `base_dir` is the file's directory, and the `String` is the raw YAML.
  - `config::parse(text: &str, base_dir: &Path) -> Result<Config>`
  - `config::validate(&Config) -> Vec<String>`

- [x] **Step 1: Write the failing tests**

Add `pub mod config;` to `src/lib.rs`. Create `src/config.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
models:
  anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }
board:
  question: { text: string }
  finding: { claim: string, source: string }
  answer: { text: string }
functions:
  lookup: { description: Look up., input: { email: string }, run: [./lookup] }
agents:
  researcher:
    model: anthropic/claude-sonnet-5-5
    on: question
    reads: [question, finding]
    writes: [finding]
    toolsets: [{ type: think }, { type: shell, approve: auto }, { type: mcp, command: npx, args: [srv] }]
    functions: [lookup]
  writer:
    model: anthropic/claude-sonnet-5-5
    on: { kind: finding, min: 3 }
    writes: [answer]
  validator:
    run: [python3, v.py]
    on: answer
    writes: [question]
run:
  post: { question: { text: "why?" } }
  until: answer
  budget: { usd: 1.5, steps: 10 }
"#;

    fn errors_of(yaml: &str) -> String {
        format!("{:#}", parse(yaml, Path::new(".")).unwrap_err())
    }

    #[test]
    fn parses_a_full_config_with_defaults() {
        let cfg = parse(GOOD, Path::new("/proj")).unwrap();
        let r = &cfg.agents["researcher"];
        assert_eq!(r.on, Trigger::Kind("question".into()));
        assert_eq!((r.max_tokens, r.max_turns, r.loop_threshold, r.timeout_secs), (16_000, 20, 3, 30));
        assert_eq!(r.toolsets[1], Toolset::Shell { approve: Approve::Auto });
        assert_eq!(r.toolsets[2], Toolset::Mcp { command: "npx".into(), args: vec!["srv".into()], approve: Approve::Ask });
        let w = &cfg.agents["writer"];
        assert_eq!((w.on.kind(), w.on.min()), ("finding", 3));
        assert_eq!(cfg.functions["lookup"].approve, Approve::Auto);
        assert_eq!(cfg.run.budget.usd, Some(1.5));
        assert_eq!(cfg.base_dir, PathBuf::from("/proj"));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(errors_of(&GOOD.replace("reads: [question, finding]", "raeds: [question]")).contains("unknown field `raeds`"));
        assert!(errors_of(&GOOD.replace("{ type: shell, approve: auto }", "{ type: shell, aprove: auto }")).contains("unknown field `aprove`"));
    }

    #[test]
    fn reports_semantic_errors_together() {
        let bad = GOOD
            .replace("    run: [python3, v.py]\n", "    run: [python3, v.py]\n    model: anthropic/claude-sonnet-5-5\n")
            .replace("writes: [answer]", "writes: [answr]")
            .replace("model: anthropic/claude-sonnet-5-5\n    on: question", "model: nope-model\n    on: question");
        let e = errors_of(&bad);
        assert!(e.contains("agent `validator`: set exactly one of `model` and `run`"), "{e}");
        assert!(e.contains("agent `writer`: unknown kind `answr`"), "{e}");
        assert!(e.contains("model `nope-model` must look like provider/model-id"), "{e}");
    }

    #[test]
    fn budget_needs_prices_and_post_must_match_its_kind() {
        let no_prices = GOOD.replace(
            "models:\n  anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }\n",
            "models: {}\n",
        );
        assert!(errors_of(&no_prices).contains("no price for `anthropic/claude-sonnet-5-5`"));
        let bad_post = GOOD.replace("question: { text: \"why?\" }", "question: { txt: \"why?\" }");
        assert!(errors_of(&bad_post).contains("run.post `question`"));
    }

    #[test]
    fn configured_providers_need_their_fields() {
        let yaml = format!("providers:\n  local: {{ kind: openai }}\n  fake: {{ kind: script }}\n{GOOD}");
        let e = errors_of(&yaml);
        assert!(e.contains("provider `local`: kind openai needs base_url"), "{e}");
        assert!(e.contains("provider `fake`: kind script needs responses"), "{e}");
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test config::`
Expected: compile error `cannot find function parse`.

- [x] **Step 3: Implement**

Insert above the test module in `src/config.rs`:

```rust
use crate::board::{self, Fields, Kinds};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const BUILTIN_PROVIDERS: [&str; 4] = ["openai", "anthropic", "ollama", "fireworks"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub models: BTreeMap<String, Price>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderCfg>,
    pub board: Kinds,
    #[serde(default)]
    pub functions: BTreeMap<String, FunctionCfg>,
    pub agents: BTreeMap<String, AgentCfg>,
    pub run: RunCfg,
    #[serde(skip)]
    pub base_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cached_input: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Openai,
    Anthropic,
    Script,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCfg {
    pub kind: ProviderKind,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub responses: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approve {
    #[default]
    Ask,
    Auto,
    Deny,
}

fn approve_auto() -> Approve {
    Approve::Auto
}
fn default_timeout() -> u64 {
    30
}
fn default_max_tokens() -> u32 {
    16_000
}
fn default_max_turns() -> u32 {
    20
}
fn default_loop_threshold() -> u32 {
    3
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionCfg {
    pub description: String,
    #[serde(default)]
    pub input: Fields,
    pub run: Vec<String>,
    #[serde(default = "approve_auto")]
    pub approve: Approve,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Trigger {
    Kind(String),
    Min { kind: String, min: usize },
}

impl Trigger {
    pub fn kind(&self) -> &str {
        match self {
            Trigger::Kind(k) | Trigger::Min { kind: k, .. } => k,
        }
    }
    pub fn min(&self) -> usize {
        match self {
            Trigger::Kind(_) => 1,
            Trigger::Min { min, .. } => *min,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Toolset {
    Think,
    Fs {
        #[serde(default)]
        approve: Approve,
    },
    Shell {
        #[serde(default)]
        approve: Approve,
    },
    Mcp {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        approve: Approve,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCfg {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub run: Option<Vec<String>>,
    #[serde(default)]
    pub instruction: String,
    pub on: Trigger,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub writes: Vec<String>,
    #[serde(default)]
    pub toolsets: Vec<Toolset>,
    #[serde(default)]
    pub functions: Vec<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    #[serde(default = "default_loop_threshold")]
    pub loop_threshold: u32,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCfg {
    #[serde(default)]
    pub post: BTreeMap<String, Value>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub budget: BudgetCfg,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetCfg {
    #[serde(default)]
    pub usd: Option<f64>,
    #[serde(default)]
    pub steps: Option<u32>,
}

/// Loads a config file; relative paths in it resolve against its directory.
pub fn load(path: &Path) -> Result<(Config, String)> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let base = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    Ok((parse(&text, base)?, text))
}

pub fn parse(text: &str, base_dir: &Path) -> Result<Config> {
    let mut cfg: Config = serde_yaml_ng::from_str(text).context("invalid config")?;
    cfg.base_dir = base_dir.to_path_buf();
    let errors = validate(&cfg);
    if !errors.is_empty() {
        bail!("config errors:\n  - {}", errors.join("\n  - "));
    }
    Ok(cfg)
}

/// All semantic errors at once; empty means valid.
pub fn validate(cfg: &Config) -> Vec<String> {
    let mut errs = Vec::new();
    let known = |k: &str| cfg.board.contains_key(k);
    for (name, a) in &cfg.agents {
        if a.model.is_some() == a.run.is_some() {
            errs.push(format!("agent `{name}`: set exactly one of `model` and `run`"));
        }
        if a.run.as_ref().is_some_and(Vec::is_empty) {
            errs.push(format!("agent `{name}`: `run` is empty"));
        }
        if a.on.min() == 0 {
            errs.push(format!("agent `{name}`: `on.min` must be at least 1"));
        }
        let kinds = std::iter::once(a.on.kind())
            .chain(a.reads.iter().map(String::as_str))
            .chain(a.writes.iter().map(String::as_str));
        for k in kinds {
            if !known(k) {
                errs.push(format!("agent `{name}`: unknown kind `{k}`"));
            }
        }
        for f in &a.functions {
            if !cfg.functions.contains_key(f) {
                errs.push(format!("agent `{name}`: unknown function `{f}`"));
            }
        }
        if let Some(model) = &a.model {
            match model.split_once('/') {
                Some((prefix, id)) if !id.is_empty() => {
                    if !BUILTIN_PROVIDERS.contains(&prefix) && !cfg.providers.contains_key(prefix) {
                        errs.push(format!("agent `{name}`: unknown provider `{prefix}`"));
                    }
                    if cfg.run.budget.usd.is_some() && !cfg.models.contains_key(model) {
                        errs.push(format!("agent `{name}`: budget.usd is set but `models` has no price for `{model}`"));
                    }
                }
                _ => errs.push(format!("agent `{name}`: model `{model}` must look like provider/model-id")),
            }
        }
    }
    for (name, f) in &cfg.functions {
        if f.run.is_empty() {
            errs.push(format!("function `{name}`: `run` is empty"));
        }
    }
    for (name, p) in &cfg.providers {
        match p.kind {
            ProviderKind::Openai if p.base_url.is_none() => {
                errs.push(format!("provider `{name}`: kind openai needs base_url"))
            }
            ProviderKind::Script if p.responses.is_none() => {
                errs.push(format!("provider `{name}`: kind script needs responses"))
            }
            _ => {}
        }
    }
    for (kind, data) in &cfg.run.post {
        if let Err(e) = board::validate(&cfg.board, kind, data) {
            errs.push(format!("run.post `{kind}`: {e}"));
        }
    }
    if let Some(u) = &cfg.run.until {
        if !known(u) {
            errs.push(format!("run.until: unknown kind `{u}`"));
        }
    }
    errs
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test config::`
Expected: 5 passed. If `rejects_unknown_keys` fails only on the `aprove` case because your serde version ignores `deny_unknown_fields` on internally tagged enums, switch `Toolset` to `#[serde(tag = "type")]` struct variants that each carry `#[serde(deny_unknown_fields)]` via helper structs. Keep the test.

- [x] **Step 5: Commit**

```bash
git add src/config.rs src/lib.rs
git commit -m "feat: YAML config with strict validation"
```

---

### Task 5: `check`: trigger table and warnings

> **Post-ship addendum, 2026-10-29:** `check` gained a warning for a function whose name collides with a built-in tool name (`post`, `think`, `read_file`, `write_file`, `shell`), backed by the `tools::BUILTIN_TOOL_NAMES` const added in Task 11 (design.md §12). New test: `function_named_after_a_builtin_tool_is_a_warning`.

> **Post-ship addendum, 2026-11-07 ([proposal-feature.md](proposal-feature.md) F1):** `check` warns for each model agent whose `writes` includes the `run.until` kind, because that agent can end the run without any check: ``model agent `writer` can end the run by writing `answer`; let a script participant write it to verify completion``. It fires even when a script participant also writes the kind (design.md §12). New test: `model_agent_that_writes_the_until_kind_is_a_warning`. `finds_each_cycle_once_and_unwritten_kinds` now asserts the absence of the specific unwritten-kind warning for `answer`, since the new warning also names `answer`.

**Files:**
- Create: `src/check.rs`
- Modify: `src/lib.rs` (add `pub mod check;`)

**Interfaces:**
- Consumes: `config::{Config, parse}`.
- Produces:
  - `check::Report { pub table: Vec<String>, pub warnings: Vec<String> }`
  - `check::check(&Config) -> Report`

- [x] **Step 1: Write the failing tests**

Add `pub mod check;` to `src/lib.rs`. Create `src/check.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;
    use std::path::Path;

    const CFG: &str = r#"
board:
  question: { text: string }
  finding: { claim: string }
  answer: { text: string }
  orphan: { x: string }
agents:
  researcher: { model: ollama/m, on: question, writes: [finding] }
  critic: { model: ollama/m, on: finding, writes: [question] }
  writer: { model: ollama/m, on: { kind: finding, min: 2 }, writes: [answer] }
  lonely: { model: ollama/m, on: orphan, writes: [] }
run:
  post: { question: { text: "q" } }
  until: answer
"#;

    #[test]
    fn finds_each_cycle_once_and_unwritten_kinds() {
        let r = check(&parse(CFG, Path::new(".")).unwrap());
        let cycles: Vec<_> = r.warnings.iter().filter(|w| w.starts_with("cycle:")).collect();
        assert_eq!(cycles.len(), 1, "{:?}", r.warnings);
        assert!(cycles[0].contains("critic -> researcher -> critic"), "{}", cycles[0]);
        assert!(r.warnings.contains(&"kind `orphan` is needed but nothing writes it".to_string()));
        assert!(!r.warnings.iter().any(|w| w.contains("`answer`")));
    }

    #[test]
    fn table_shows_writers_and_woken_agents() {
        let r = check(&parse(CFG, Path::new(".")).unwrap());
        let finding = r.table.iter().find(|l| l.starts_with("finding")).unwrap();
        assert!(finding.contains("<- [researcher]") && finding.contains("-> [critic, writer]"), "{finding}");
        let question = r.table.iter().find(|l| l.starts_with("question")).unwrap();
        assert!(question.contains("<- [run, critic]"), "{question}");
    }

    #[test]
    fn self_loop_is_a_cycle() {
        let yaml = "board: {a: {}}\nagents:\n  echo: { model: ollama/m, on: a, writes: [a] }\nrun: {}\n";
        let r = check(&parse(yaml, Path::new(".")).unwrap());
        assert!(r.warnings.iter().any(|w| w.contains("echo -> echo")), "{:?}", r.warnings);
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test check::`
Expected: compile error `cannot find function check`.

- [x] **Step 3: Implement**

Insert above the test module in `src/check.rs`:

```rust
use crate::config::Config;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub table: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn check(cfg: &Config) -> Report {
    let mut report = Report::default();
    for kind in cfg.board.keys() {
        let mut writers: Vec<&str> =
            cfg.agents.iter().filter(|(_, a)| a.writes.contains(kind)).map(|(n, _)| n.as_str()).collect();
        if cfg.run.post.contains_key(kind) {
            writers.insert(0, "run");
        }
        let woken: Vec<&str> =
            cfg.agents.iter().filter(|(_, a)| a.on.kind() == kind).map(|(n, _)| n.as_str()).collect();
        report.table.push(format!("{kind:<16} <- [{}]  -> [{}]", writers.join(", "), woken.join(", ")));
        let needed = !woken.is_empty() || cfg.run.until.as_deref() == Some(kind.as_str());
        if needed && writers.is_empty() {
            report.warnings.push(format!("kind `{kind}` is needed but nothing writes it"));
        }
    }
    let graph: BTreeMap<String, Vec<String>> = cfg
        .agents
        .iter()
        .map(|(a, ac)| {
            let next = cfg
                .agents
                .iter()
                .filter(|(_, bc)| ac.writes.iter().any(|k| k == bc.on.kind()))
                .map(|(b, _)| b.clone())
                .collect();
            (a.clone(), next)
        })
        .collect();
    let mut seen_cycles = BTreeSet::new();
    for start in graph.keys() {
        if let Some(path) = cycle_from(start, &graph) {
            let members: BTreeSet<String> = path.iter().cloned().collect();
            if seen_cycles.insert(members) {
                report
                    .warnings
                    .push(format!("cycle: {} (bounded only by budget and loop detection)", path.join(" -> ")));
            }
        }
    }
    report
}

/// Shortest path from `start` back to itself, if any.
fn cycle_from(start: &str, graph: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    let mut prev: BTreeMap<String, String> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::from([start.to_string()]);
    let mut queue = VecDeque::from([start.to_string()]);
    while let Some(node) = queue.pop_front() {
        for next in &graph[&node] {
            if next == start {
                let mut path = vec![node.clone()];
                let mut cur = node.clone();
                while cur != start {
                    cur = prev[&cur].clone();
                    path.push(cur.clone());
                }
                path.reverse();
                path.push(start.to_string());
                return Some(path);
            }
            if seen.insert(next.clone()) {
                prev.insert(next.clone(), node.clone());
                queue.push_back(next.clone());
            }
        }
    }
    None
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test check::`
Expected: 3 passed.

- [x] **Step 5: Commit**

```bash
git add src/check.rs src/lib.rs
git commit -m "feat: static trigger table with cycle and unwritten-kind warnings"
```

---

### Task 6: Providers

> **Post-ship addendum, 2026-10-29:** `parse_openai` now accepts `arguments` as either a JSON-encoded string (the common case) or an already-decoded object (some non-compliant servers send it directly); anything else — invalid JSON, or valid JSON that isn't an object — falls back to `{"_invalid_json": "<text>"}` instead of panicking (design.md §4). New test: `openai_parse_accepts_object_arguments_and_rejects_non_object_json`.

**Files:**
- Create: `src/provider.rs`
- Modify: `src/lib.rs` (add `pub mod provider;`)

**Interfaces:**
- Consumes: `config::{Config, ProviderCfg, ProviderKind, parse}`.
- Produces:
  - `provider::ToolDef { name: String, description: String, schema: Value }`. Derives `Serialize`, `Deserialize` and `Clone`.
  - `provider::ToolCall { id: String, name: String, args: Value }`
  - `provider::Msg`, with variants:
    - `User(String)`
    - `Assistant { raw: Value }`, where `raw` is the provider's own payload, echoed back verbatim.
    - `ToolResult { id: String, output: String, is_error: bool }`
  - `provider::Usage { input: u64 /* uncached */, output: u64, cache_read: u64, cache_write: u64 }`
  - `provider::Reply { text: String, calls: Vec<ToolCall>, usage: Usage, raw_assistant: Value }`
  - `provider::Request<'a> { model: &'a str, system: &'a str, msgs: &'a [Msg], tools: &'a [ToolDef], max_tokens: u32, extra: &'a Map<String, Value>, cache_key: &'a str }`
  - `provider::Provider`, with variants `OpenAi { .. }`, `Anthropic { .. }` and `Script { .. }`, and these methods:
    - `render(&self, &Request) -> (String, Value)`
    - `parse(&self, &Value) -> Result<Reply>`
    - `async send(&self, &reqwest::Client, url: &str, body: &Value) -> Result<Value>`
  - `provider::Providers` with these methods:
    - `Providers::new(&Config) -> Providers`
    - `get(&self, model: &str) -> Result<(&Provider, &str)>`

- [x] **Step 1: Write the failing tests**

Add `pub mod provider;` to `src/lib.rs`. Create `src/provider.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn req<'a>(msgs: &'a [Msg], tools: &'a [ToolDef], extra: &'a Map<String, Value>) -> Request<'a> {
        Request { model: "m-1", system: "sys", msgs, tools, max_tokens: 100, extra, cache_key: "researcher" }
    }
    fn tool() -> ToolDef {
        ToolDef { name: "think".into(), description: "Think.".into(), schema: json!({"type": "object"}) }
    }
    fn openai(cache_key: bool, field: &'static str) -> Provider {
        Provider::OpenAi { base_url: "http://x/v1/".into(), api_key_env: None, cache_key, max_tokens_field: field }
    }

    #[test]
    fn openai_render_orders_messages_and_merges_extra() {
        let msgs = vec![
            Msg::User("board".into()),
            Msg::Assistant { raw: json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1"}]}) },
            Msg::ToolResult { id: "c1".into(), output: "ok".into(), is_error: false },
        ];
        let extra = Map::from_iter([("temperature".to_string(), json!(0.2))]);
        let (url, body) = openai(true, "max_completion_tokens").render(&req(&msgs, &[tool()], &extra));
        assert_eq!(url, "http://x/v1/chat/completions");
        assert_eq!(body["messages"][0], json!({"role": "system", "content": "sys"}));
        assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "c1");
        assert_eq!(body["messages"][3], json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}));
        assert_eq!(body["tools"][0]["function"]["name"], "think");
        assert_eq!(body["max_completion_tokens"], 100);
        assert_eq!(body["prompt_cache_key"], "researcher");
        assert_eq!(body["temperature"], 0.2);
        let (_, plain) = openai(false, "max_tokens").render(&req(&msgs, &[], &Map::new()));
        assert!(plain.get("prompt_cache_key").is_none() && plain.get("tools").is_none());
        assert_eq!(plain["max_tokens"], 100);
    }

    #[test]
    fn openai_parse_normalises_usage_and_bad_arguments() {
        let raw = json!({"choices": [{"message": {"role": "assistant", "content": null, "refusal": null, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"finding\"}"}},
            {"id": "c2", "type": "function", "function": {"name": "think", "arguments": "not json"}}]}}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 7, "prompt_tokens_details": {"cached_tokens": 40}}});
        let r = openai(false, "max_tokens").parse(&raw).unwrap();
        assert_eq!(r.calls[0].args, json!({"kind": "finding"}));
        assert_eq!(r.calls[1].args, json!({"_invalid_json": "not json"}));
        assert_eq!(r.usage, Usage { input: 60, output: 7, cache_read: 40, cache_write: 0 });
        assert!(r.raw_assistant.get("refusal").is_none());
        assert!(openai(false, "max_tokens").parse(&json!({"error": "x"})).is_err());
    }

    #[test]
    fn anthropic_render_echoes_content_and_merges_tool_results() {
        let content = json!([
            {"type": "thinking", "thinking": "", "signature": "sig"},
            {"type": "tool_use", "id": "t1", "name": "think", "input": {}},
            {"type": "tool_use", "id": "t2", "name": "think", "input": {}}]);
        let msgs = vec![
            Msg::User("board".into()),
            Msg::Assistant { raw: content.clone() },
            Msg::ToolResult { id: "t1".into(), output: "ok".into(), is_error: false },
            Msg::ToolResult { id: "t2".into(), output: "bad".into(), is_error: true },
        ];
        let p = Provider::Anthropic { base_url: "https://a.test".into(), api_key_env: "K".into() };
        let (url, body) = p.render(&req(&msgs, &[tool()], &Map::new()));
        assert_eq!(url, "https://a.test/v1/messages");
        assert_eq!(body["messages"][1]["content"], content);
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        assert_eq!(
            body["messages"][2]["content"][1],
            json!({"type": "tool_result", "tool_use_id": "t2", "content": "bad", "is_error": true})
        );
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["input_schema"], json!({"type": "object"}));
        assert!(body.get("temperature").is_none() && body.get("tool_choice").is_none());
    }

    #[test]
    fn anthropic_parse_reads_blocks_and_cache_usage() {
        let raw = json!({"id": "msg_1", "content": [
            {"type": "thinking", "thinking": "", "signature": "s"},
            {"type": "text", "text": "hi"},
            {"type": "tool_use", "id": "t1", "name": "post", "input": {"kind": "a"}}],
            "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 50}});
        let p = Provider::Anthropic { base_url: "x".into(), api_key_env: "K".into() };
        let r = p.parse(&raw).unwrap();
        assert_eq!(r.text, "hi");
        assert_eq!(r.calls[0].args, json!({"kind": "a"}));
        assert_eq!(r.usage, Usage { input: 10, output: 5, cache_read: 900, cache_write: 50 });
        assert_eq!(r.raw_assistant, raw["content"]);
    }

    #[tokio::test]
    async fn script_provider_pops_in_order_then_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.jsonl");
        std::fs::write(&path, "{\"n\":1}\n\n{\"n\":2}\n").unwrap();
        let p = Provider::Script { name: "fake".into(), path, queue: Default::default() };
        let c = reqwest::Client::new();
        assert_eq!(p.send(&c, "script://fake", &json!({})).await.unwrap(), json!({"n": 1}));
        assert_eq!(p.send(&c, "script://fake", &json!({})).await.unwrap(), json!({"n": 2}));
        assert!(p.send(&c, "script://fake", &json!({})).await.unwrap_err().to_string().contains("ran out"));
    }

    #[test]
    fn providers_resolve_builtins_and_configured() {
        let cfg = crate::config::parse(
            "board: {a: {}}\nagents: {}\nrun: {}\nproviders:\n  fake: { kind: script, responses: r.jsonl }\n",
            std::path::Path::new("/p"),
        )
        .unwrap();
        let ps = Providers::new(&cfg);
        let (p, id) = ps.get("fireworks/accounts/f/models/m").unwrap();
        assert_eq!(id, "accounts/f/models/m");
        assert!(matches!(p, Provider::OpenAi { max_tokens_field: "max_tokens", cache_key: true, .. }));
        let (p, _) = ps.get("fake/m").unwrap();
        assert_eq!(p.render(&req(&[], &[], &Map::new())).0, "script://fake");
        assert!(ps.get("nope/m").is_err());
        assert!(ps.get("noslash").is_err());
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test provider::`
Expected: compile error `cannot find type Msg`.

- [x] **Step 3: Implement**

Insert above the test module in `src/provider.rs`:

```rust
use crate::config::{Config, ProviderCfg, ProviderKind};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    User(String),
    /// The provider's own assistant payload, sent back verbatim (keeps thinking blocks intact).
    Assistant { raw: Value },
    ToolResult { id: String, output: String, is_error: bool },
}

/// Token counts; `input` excludes cached tokens.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    pub raw_assistant: Value,
}

pub struct Request<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub msgs: &'a [Msg],
    pub tools: &'a [ToolDef],
    pub max_tokens: u32,
    pub extra: &'a Map<String, Value>,
    pub cache_key: &'a str,
}

#[derive(Debug, Clone)]
pub enum Provider {
    OpenAi { base_url: String, api_key_env: Option<String>, cache_key: bool, max_tokens_field: &'static str },
    Anthropic { base_url: String, api_key_env: String },
    /// Test provider: pops OpenAI-shaped responses from a JSONL file, loaded on first send.
    Script { name: String, path: PathBuf, queue: Arc<Mutex<Option<VecDeque<Value>>>> },
}

pub struct Providers {
    map: BTreeMap<String, Provider>,
}

impl Providers {
    pub fn new(cfg: &Config) -> Self {
        let openai = |base: &str, key: Option<&str>, cache_key: bool, field: &'static str| Provider::OpenAi {
            base_url: base.to_string(),
            api_key_env: key.map(str::to_string),
            cache_key,
            max_tokens_field: field,
        };
        let mut map = BTreeMap::from([
            ("openai".to_string(), openai("https://api.openai.com/v1", Some("OPENAI_API_KEY"), true, "max_completion_tokens")),
            ("fireworks".to_string(), openai("https://api.fireworks.ai/inference/v1", Some("FIREWORKS_API_KEY"), true, "max_tokens")),
            ("ollama".to_string(), openai("http://localhost:11434/v1", None, false, "max_tokens")),
            (
                "anthropic".to_string(),
                Provider::Anthropic { base_url: "https://api.anthropic.com".into(), api_key_env: "ANTHROPIC_API_KEY".into() },
            ),
        ]);
        for (name, p) in &cfg.providers {
            map.insert(name.clone(), Provider::from_cfg(name, p, &cfg.base_dir));
        }
        Self { map }
    }

    /// Splits `provider/model-id` at the first `/`.
    pub fn get<'a>(&'a self, model: &'a str) -> Result<(&'a Provider, &'a str)> {
        let (prefix, id) =
            model.split_once('/').ok_or_else(|| anyhow!("model `{model}` must look like provider/model-id"))?;
        let p = self.map.get(prefix).ok_or_else(|| anyhow!("unknown provider `{prefix}`"))?;
        Ok((p, id))
    }
}

impl Provider {
    fn from_cfg(name: &str, p: &ProviderCfg, base_dir: &Path) -> Self {
        match p.kind {
            ProviderKind::Openai => Provider::OpenAi {
                base_url: p.base_url.clone().unwrap_or_default(),
                api_key_env: p.api_key_env.clone(),
                cache_key: false,
                max_tokens_field: "max_tokens",
            },
            ProviderKind::Anthropic => Provider::Anthropic {
                base_url: p.base_url.clone().unwrap_or_else(|| "https://api.anthropic.com".into()),
                api_key_env: p.api_key_env.clone().unwrap_or_else(|| "ANTHROPIC_API_KEY".into()),
            },
            ProviderKind::Script => Provider::Script {
                name: name.to_string(),
                path: base_dir.join(p.responses.clone().unwrap_or_default()),
                queue: Arc::new(Mutex::new(None)),
            },
        }
    }

    /// URL and body. Deterministic, and contains no run IDs, paths or keys.
    pub fn render(&self, req: &Request) -> (String, Value) {
        match self {
            Provider::OpenAi { base_url, cache_key, max_tokens_field, .. } => (
                format!("{}/chat/completions", base_url.trim_end_matches('/')),
                openai_body(req, *cache_key, max_tokens_field),
            ),
            Provider::Script { name, .. } => (format!("script://{name}"), openai_body(req, false, "max_tokens")),
            Provider::Anthropic { base_url, .. } => {
                (format!("{}/v1/messages", base_url.trim_end_matches('/')), anthropic_body(req))
            }
        }
    }

    pub fn parse(&self, raw: &Value) -> Result<Reply> {
        match self {
            Provider::Anthropic { .. } => parse_anthropic(raw),
            _ => parse_openai(raw),
        }
    }

    pub async fn send(&self, client: &reqwest::Client, url: &str, body: &Value) -> Result<Value> {
        match self {
            Provider::Script { path, queue, .. } => {
                let mut q = queue.lock().expect("script queue lock");
                if q.is_none() {
                    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
                    let lines = text
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .map(serde_json::from_str::<Value>)
                        .collect::<Result<VecDeque<Value>, _>>()
                        .with_context(|| format!("parse {}", path.display()))?;
                    *q = Some(lines);
                }
                q.as_mut()
                    .and_then(VecDeque::pop_front)
                    .ok_or_else(|| anyhow!("script provider {} ran out of responses", path.display()))
            }
            Provider::OpenAi { api_key_env, .. } => {
                let mut headers = Vec::new();
                if let Some(Ok(key)) = api_key_env.as_ref().map(std::env::var) {
                    headers.push(("authorization", format!("Bearer {key}")));
                }
                post_json(client, url, body, &headers).await
            }
            Provider::Anthropic { api_key_env, .. } => {
                let key = std::env::var(api_key_env).with_context(|| format!("set {api_key_env}"))?;
                post_json(client, url, body, &[("x-api-key", key), ("anthropic-version", "2023-06-01".to_string())]).await
            }
        }
    }
}

fn openai_body(req: &Request, cache_key: bool, max_field: &str) -> Value {
    let mut messages = vec![json!({"role": "system", "content": req.system})];
    for m in req.msgs {
        messages.push(match m {
            Msg::User(text) => json!({"role": "user", "content": text}),
            Msg::Assistant { raw } => raw.clone(),
            Msg::ToolResult { id, output, .. } => json!({"role": "tool", "tool_call_id": id, "content": output}),
        });
    }
    let mut body = json!({"model": req.model, "messages": messages});
    body[max_field] = json!(req.max_tokens);
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}}))
            .collect();
    }
    if cache_key {
        body["prompt_cache_key"] = json!(req.cache_key);
    }
    for (k, v) in req.extra {
        body[k.as_str()] = v.clone();
    }
    body
}

fn anthropic_body(req: &Request) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for m in req.msgs {
        match m {
            Msg::User(text) => messages.push(json!({"role": "user", "content": [{"type": "text", "text": text}]})),
            Msg::Assistant { raw } => messages.push(json!({"role": "assistant", "content": raw})),
            Msg::ToolResult { id, output, is_error } => {
                let block = json!({"type": "tool_result", "tool_use_id": id, "content": output, "is_error": is_error});
                let merge = messages
                    .last()
                    .is_some_and(|last| last["role"] == "user" && last["content"][0]["type"] == "tool_result");
                if merge {
                    messages.last_mut().expect("checked").get_mut("content").and_then(Value::as_array_mut).expect("array").push(block);
                } else {
                    messages.push(json!({"role": "user", "content": [block]}));
                }
            }
        }
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "system": [{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}],
        "messages": messages,
        "cache_control": {"type": "ephemeral"},
    });
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema}))
            .collect();
    }
    for (k, v) in req.extra {
        body[k.as_str()] = v.clone();
    }
    body
}

fn parse_openai(raw: &Value) -> Result<Reply> {
    let msg = &raw["choices"][0]["message"];
    if !msg.is_object() {
        bail!("response has no choices[0].message: {raw}");
    }
    let calls = msg["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .map(|c| {
                    let text = c["function"]["arguments"].as_str().unwrap_or("{}");
                    ToolCall {
                        id: c["id"].as_str().unwrap_or_default().to_string(),
                        name: c["function"]["name"].as_str().unwrap_or_default().to_string(),
                        args: serde_json::from_str(text).unwrap_or_else(|_| json!({"_invalid_json": text})),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut raw_assistant = json!({"role": "assistant", "content": msg["content"]});
    if msg["tool_calls"].is_array() {
        raw_assistant["tool_calls"] = msg["tool_calls"].clone();
    }
    let u = &raw["usage"];
    let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
    let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
    Ok(Reply {
        text: msg["content"].as_str().unwrap_or_default().to_string(),
        calls,
        usage: Usage {
            input: prompt.saturating_sub(cached),
            output: u["completion_tokens"].as_u64().unwrap_or(0),
            cache_read: cached,
            cache_write: 0,
        },
        raw_assistant,
    })
}

fn parse_anthropic(raw: &Value) -> Result<Reply> {
    let Some(content) = raw["content"].as_array() else { bail!("response has no content: {raw}") };
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
            Some("tool_use") => calls.push(ToolCall {
                id: block["id"].as_str().unwrap_or_default().into(),
                name: block["name"].as_str().unwrap_or_default().into(),
                args: block["input"].clone(),
            }),
            _ => {}
        }
    }
    let u = &raw["usage"];
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    Ok(Reply {
        text,
        calls,
        usage: Usage {
            input: n("input_tokens"),
            output: n("output_tokens"),
            cache_read: n("cache_read_input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
        },
        raw_assistant: Value::Array(content.clone()),
    })
}

/// POST with up to 3 retries on 429 and 5xx, honouring `retry-after`.
async fn post_json(client: &reqwest::Client, url: &str, body: &Value, headers: &[(&str, String)]) -> Result<Value> {
    let mut attempt = 0u32;
    loop {
        let mut rb = client.post(url).json(body);
        for (k, v) in headers {
            rb = rb.header(*k, v);
        }
        let resp = rb.send().await.with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if status.is_success() {
            return resp.json::<Value>().await.with_context(|| format!("decode response from {url}"));
        }
        let retryable = status.as_u16() == 429 || status.is_server_error();
        let wait = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1u64 << attempt);
        let text = resp.text().await.unwrap_or_default();
        if !retryable || attempt == 3 {
            bail!("{url} returned {status}: {text}");
        }
        tokio::time::sleep(Duration::from_secs(wait.min(60))).await;
        attempt += 1;
    }
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test provider::`
Expected: 6 passed.

- [x] **Step 5: Commit**

```bash
git add src/provider.rs src/lib.rs
git commit -m "feat: OpenAI-compatible, Anthropic and script providers with opaque payloads"
```

---

### Task 7: Effects (live and replay)

> **Post-ship addendum, 2026-10-29:** turned on `serde_json`'s `float_roundtrip` Cargo feature so a float parsed from a recorded event re-serializes to the exact canonical form it was hashed with — without it, a small fraction of float literals silently diverge the hash chain on replay (design.md §7, `Cargo.toml`).

**Files:**
- Create: `src/effects.rs`
- Modify: `src/lib.rs` (add `pub mod effects;`)

**Interfaces:**
- Consumes:
  - `log::{Log, Event}`
  - `canon::{canonical, hash_hex}`
- Produces:
  - `effects::Recorded::from_events(&[Event]) -> Recorded`
  - `effects::Mode`, with variants `Live` and `Replay(Recorded)`.
  - `effects::effect_key(kind: &str, request: &Value) -> String`
  - `effects::Effects { pub mode: Mode }` with these methods:
    - `Effects::new(Mode)`
    - `async run<F, Fut>(&mut self, log: &Log, run_id: &str, kind: &str, agent: Option<&str>, request: Value, live: F) -> Result<(String /* key */, Value /* result */)>`, where `F: FnOnce() -> Fut` and `Fut: Future<Output = Result<Value>>`. It appends `{effect_key, request, result}` as an event of type `kind`.

- [x] **Step 1: Write the failing test**

Add `pub mod effects;` to `src/lib.rs`. Create `src/effects.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_records_and_replay_serves_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let r1 = log.start_run("c", None).unwrap();
        let mut live = Effects::new(Mode::Live);
        for n in [1, 2] {
            let (_, v) = live
                .run(&log, &r1, "tool.call", Some("a"), json!({"tool": "date"}), || async move {
                    Ok::<Value, anyhow::Error>(json!({"n": n}))
                })
                .await
                .unwrap();
            assert_eq!(v, json!({"n": n}));
        }
        let rec = Recorded::from_events(&log.events(&r1, 0).unwrap());
        let r2 = log.start_run("c", Some(r1.as_str())).unwrap();
        let mut replay = Effects::new(Mode::Replay(rec));
        for n in [1, 2] {
            let (_, v) = replay
                .run(&log, &r2, "tool.call", Some("a"), json!({"tool": "date"}), || async {
                    Err::<Value, anyhow::Error>(anyhow!("replay must not run live effects"))
                })
                .await
                .unwrap();
            assert_eq!(v, json!({"n": n}));
        }
        let err = replay
            .run(&log, &r2, "tool.call", Some("a"), json!({"tool": "date"}), || async {
                Ok::<Value, anyhow::Error>(json!(null))
            })
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("replay diverged"), "{err}");
        let head = |r: &str| log.run(r).unwrap().unwrap().0.head;
        assert_eq!(head(r1.as_str()), head(r2.as_str()));
    }
}
```

- [x] **Step 2: Run the test to verify it fails**

Run: `cargo test effects::`
Expected: compile error `cannot find type Effects`.

- [x] **Step 3: Implement**

Insert above the test module in `src/effects.rs`:

```rust
use crate::canon::{canonical, hash_hex};
use crate::log::{Event, Log};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::future::Future;

/// Recorded effect results per request key, in original order.
#[derive(Debug, Default)]
pub struct Recorded {
    by_key: HashMap<String, VecDeque<Value>>,
}

impl Recorded {
    pub fn from_events(events: &[Event]) -> Self {
        let mut rec = Recorded::default();
        for e in events {
            let key = e.payload.get("effect_key").and_then(Value::as_str);
            if let (Some(key), Some(result)) = (key, e.payload.get("result")) {
                rec.by_key.entry(key.to_string()).or_default().push_back(result.clone());
            }
        }
        rec
    }
}

#[derive(Debug)]
pub enum Mode {
    Live,
    Replay(Recorded),
}

pub fn effect_key(kind: &str, request: &Value) -> String {
    hash_hex(&[kind.as_bytes(), canonical(request).as_bytes()])
}

/// The only place that decides whether an outside action happens.
#[derive(Debug)]
pub struct Effects {
    pub mode: Mode,
}

impl Effects {
    pub fn new(mode: Mode) -> Self {
        Self { mode }
    }

    /// Live: run `live`. Replay: serve the next recorded result for this request. Either way, record it.
    pub async fn run<F, Fut>(
        &mut self,
        log: &Log,
        run_id: &str,
        kind: &str,
        agent: Option<&str>,
        request: Value,
        live: F,
    ) -> Result<(String, Value)>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value>>,
    {
        let key = effect_key(kind, &request);
        let result = match &mut self.mode {
            Mode::Live => live().await?,
            Mode::Replay(rec) => rec
                .by_key
                .get_mut(&key)
                .and_then(VecDeque::pop_front)
                .ok_or_else(|| anyhow!("replay diverged: no recorded `{kind}` result for request {}", &key[..12]))?,
        };
        log.append(run_id, kind, agent, json!({"effect_key": key, "request": request, "result": result}))?;
        Ok((key, result))
    }
}
```

- [x] **Step 4: Run the test to verify it passes**

Run: `cargo test effects::`
Expected: 1 passed.

- [x] **Step 5: Commit**

```bash
git add src/effects.rs src/lib.rs
git commit -m "feat: effect boundary with live recording and exact replay"
```

---

### Task 8: Budget and loop detection

> **Post-ship addendum, 2026-10-29:** added `reserve_allows_worst_case_exactly_at_the_limit`, a boundary test proving a reservation exactly equal to the remaining budget is allowed (the check is `>`, not `>=`); no production code changed (design.md §9).

**Files:**
- Create: `src/budget.rs`, `src/loops.rs`
- Modify: `src/lib.rs` (add `pub mod budget;` and `pub mod loops;`)

**Interfaces:**
- Consumes:
  - `config::{BudgetCfg, Price}`
  - `provider::Usage`
  - `canon::{canonical, hash_hex}`
- Produces:
  - `budget::Budget` with these methods:
    - `Budget::new(&BudgetCfg)`
    - `spent(&self) -> f64`
    - `reserve(&self, price: Option<&Price>, request_bytes: usize, max_tokens: u32) -> Result<(), String>`
    - `settle(&mut self, price: Option<&Price>, &Usage) -> f64`
    - `step(&mut self) -> Result<(), String>`
  - `loops::LoopDetector` (derives `Default`) with `observe(&mut self, agent: &str, effect_key: &str, result: &Value, threshold: u32) -> Result<(), String>`.

- [x] **Step 1: Write the failing tests**

Add `pub mod budget;` and `pub mod loops;` to `src/lib.rs`. Create `src/budget.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    const P: Price = Price { input: 2.0, output: 10.0, cached_input: Some(0.2), cache_write: None };

    #[test]
    fn reserve_uses_worst_case() {
        let b = Budget::new(&BudgetCfg { usd: Some(0.01), steps: None });
        // 2000 bytes -> 1000 tokens x $2/M = $0.002, plus 500 out x $10/M = $0.005 -> $0.007 fits
        assert!(b.reserve(Some(&P), 2000, 500).is_ok());
        // 1000 out -> $0.002 + $0.010 = $0.012 > $0.01
        assert!(b.reserve(Some(&P), 2000, 1000).is_err());
        assert!(Budget::new(&BudgetCfg::default()).reserve(None, 10_000_000, 100_000).is_ok());
        assert!(b.reserve(None, 1, 1).is_err());
    }

    #[test]
    fn cjk_input_is_overestimated() {
        let text = "数".repeat(1000); // about 1000 real tokens, 3000 UTF-8 bytes
        let b = Budget::new(&BudgetCfg { usd: Some(0.0025), steps: None });
        // real cost 1000 x $2/M = $0.002 would fit, but the reservation counts 1500 tokens = $0.003
        assert!(b.reserve(Some(&P), text.len(), 0).is_err());
    }

    #[test]
    fn settle_prices_cache_separately() {
        let mut b = Budget::new(&BudgetCfg { usd: Some(1.0), steps: None });
        let u = Usage { input: 1_000_000, output: 100_000, cache_read: 1_000_000, cache_write: 1_000_000 };
        let cost = b.settle(Some(&P), &u);
        // 2.0 input + 1.0 output + 0.2 cache read + 2.5 cache write (1.25 x input)
        assert!((cost - 5.7).abs() < 1e-9, "{cost}");
        assert!((b.spent() - 5.7).abs() < 1e-9);
    }

    #[test]
    fn steps_limit() {
        let mut b = Budget::new(&BudgetCfg { usd: None, steps: Some(2) });
        assert!(b.step().is_ok());
        assert!(b.step().is_ok());
        assert!(b.step().is_err());
    }
}
```

Create `src/loops.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn third_identical_repeat_stops() {
        let mut d = LoopDetector::default();
        assert!(d.observe("a", "k", &json!("ok"), 3).is_ok());
        assert!(d.observe("a", "k", &json!("ok"), 3).is_ok());
        assert!(d.observe("b", "k", &json!("ok"), 3).is_ok());
        assert!(d.observe("a", "k", &json!("other"), 3).is_ok());
        assert!(d.observe("a", "k", &json!("ok"), 3).unwrap_err().contains("3 times"));
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test budget:: loops::`
Expected: compile errors `cannot find type Budget` and `cannot find type LoopDetector`.

- [x] **Step 3: Implement**

Insert above the test module in `src/budget.rs`:

```rust
use crate::config::{BudgetCfg, Price};
use crate::provider::Usage;

#[derive(Debug)]
pub struct Budget {
    usd: Option<f64>,
    steps: Option<u32>,
    spent: f64,
    taken: u32,
}

impl Budget {
    pub fn new(cfg: &BudgetCfg) -> Self {
        Self { usd: cfg.usd, steps: cfg.steps, spent: 0.0, taken: 0 }
    }

    pub fn spent(&self) -> f64 {
        self.spent
    }

    /// Refuses a call whose worst case would pass the limit. Tokens are deliberately estimated as bytes / 2.
    pub fn reserve(&self, price: Option<&Price>, request_bytes: usize, max_tokens: u32) -> Result<(), String> {
        let Some(limit) = self.usd else { return Ok(()) };
        let Some(p) = price else { return Err("budget.usd is set but the model has no price".into()) };
        let worst = ((request_bytes as f64 / 2.0).ceil() * p.input + max_tokens as f64 * p.output) / 1e6;
        if self.spent + worst > limit {
            Err(format!(
                "budget: ${:.4} spent + ${:.4} worst case for the next call > ${limit:.2} limit",
                self.spent, worst
            ))
        } else {
            Ok(())
        }
    }

    /// Adds the real cost of a call; prices are per 1M tokens.
    pub fn settle(&mut self, price: Option<&Price>, u: &Usage) -> f64 {
        let Some(p) = price else { return 0.0 };
        let cost = (u.input as f64 * p.input
            + u.output as f64 * p.output
            + u.cache_read as f64 * p.cached_input.unwrap_or(p.input)
            + u.cache_write as f64 * p.cache_write.unwrap_or(p.input * 1.25))
            / 1e6;
        self.spent += cost;
        cost
    }

    /// Counts one wake against `budget.steps`.
    pub fn step(&mut self) -> Result<(), String> {
        self.taken += 1;
        match self.steps {
            Some(max) if self.taken > max => Err(format!("budget: step {} > {max} steps", self.taken)),
            _ => Ok(()),
        }
    }
}
```

Insert above the test module in `src/loops.rs`:

```rust
use crate::canon::{canonical, hash_hex};
use serde_json::Value;
use std::collections::HashMap;

/// Counts identical (agent, request, result) repeats.
#[derive(Debug, Default)]
pub struct LoopDetector {
    counts: HashMap<(String, String), u32>,
}

impl LoopDetector {
    pub fn observe(&mut self, agent: &str, effect_key: &str, result: &Value, threshold: u32) -> Result<(), String> {
        let fingerprint = hash_hex(&[effect_key.as_bytes(), canonical(result).as_bytes()]);
        let count = self.counts.entry((agent.to_string(), fingerprint)).or_insert(0);
        *count += 1;
        if *count >= threshold {
            Err(format!("loop: `{agent}` repeated the same call with the same result {count} times"))
        } else {
            Ok(())
        }
    }
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test budget:: loops::`
Expected: 5 passed.

- [x] **Step 5: Commit**

```bash
git add src/budget.rs src/loops.rs src/lib.rs
git commit -m "feat: pessimistic dollar budget and exact loop detection"
```

---

### Task 9: Command runner

**Files:**
- Create: `src/script.rs`
- Modify: `src/lib.rs` (add `pub mod script;`)

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `script::OUTPUT_CAP: usize = 50_000`
  - `script::run_cmd(cmd: &[String], cwd: &Path, stdin: Option<String>, timeout_secs: u64) -> (String, bool)`. It never fails: a spawn error, non-zero exit or timeout comes back as `(message, true)`.

- [x] **Step 1: Write the failing tests**

Add `pub mod script;` to `src/lib.rs`. Create `src/script.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn sh(s: &str) -> Vec<String> {
        vec!["sh".into(), "-c".into(), s.into()]
    }

    #[tokio::test]
    async fn echoes_stdin_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            run_cmd(&sh("cat"), dir.path(), Some("{\"a\":1}".into()), 5).await,
            ("{\"a\":1}".to_string(), false)
        );
        let (out, err) = run_cmd(&sh("echo boom >&2; exit 3"), dir.path(), None, 5).await;
        assert!(err && out.contains("boom") && out.contains('3'), "{out}");
        let (out, err) = run_cmd(&["/no/such/bin".to_string()], dir.path(), None, 5).await;
        assert!(err && out.contains("cannot start"), "{out}");
        let (out, err) = run_cmd(&[], dir.path(), None, 5).await;
        assert!(err && out == "empty command");
    }

    #[tokio::test]
    async fn hanging_command_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let (out, err) = run_cmd(&sh("sleep 5"), dir.path(), None, 1).await;
        assert!(err && out.contains("timed out"), "{out}");
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[tokio::test]
    async fn caps_huge_output() {
        let dir = tempfile::tempdir().unwrap();
        let (out, err) = run_cmd(&sh("head -c 60000 /dev/zero | tr '\\0' a"), dir.path(), None, 5).await;
        assert!(!err && out.ends_with("[truncated to 50000 characters]"));
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test script::`
Expected: compile error `cannot find function run_cmd`.

- [x] **Step 3: Implement**

Insert above the test module in `src/script.rs`:

```rust
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub const OUTPUT_CAP: usize = 50_000;

/// Runs `cmd` in `cwd` with `stdin`. Never fails: errors and timeouts return `(message, true)`.
/// The child is killed when the timeout drops it (`kill_on_drop`).
pub async fn run_cmd(cmd: &[String], cwd: &Path, stdin: Option<String>, timeout_secs: u64) -> (String, bool) {
    let Some((program, args)) = cmd.split_first() else { return ("empty command".into(), true) };
    let spawned = tokio::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return (format!("cannot start {program}: {e}"), true),
    };
    let work = async move {
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(stdin.unwrap_or_default().as_bytes()).await;
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), work).await {
        Err(_) => (format!("timed out after {timeout_secs}s"), true),
        Ok(Err(e)) => (format!("wait failed: {e}"), true),
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if out.status.success() {
                (cap(&stdout), false)
            } else {
                (cap(&format!("{}\n{stdout}{}", out.status, String::from_utf8_lossy(&out.stderr))), true)
            }
        }
    }
}

fn cap(s: &str) -> String {
    if s.chars().count() <= OUTPUT_CAP {
        return s.to_string();
    }
    let head: String = s.chars().take(OUTPUT_CAP).collect();
    format!("{head}\n[truncated to {OUTPUT_CAP} characters]")
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test script::`
Expected: 3 passed.

- [x] **Step 5: Commit**

```bash
git add src/script.rs src/lib.rs
git commit -m "feat: command runner with stdin, timeout and output cap"
```

---

### Task 10: MCP client

**Files:**
- Create: `src/mcp.rs`
- Modify: `src/lib.rs` (add `pub mod mcp;`)

**Interfaces:**
- Consumes: `provider::ToolDef`.
- Produces:
  - `mcp::Mcp` (derives `Default`) with these methods:
    - `reserve(&mut self) -> usize`
    - `async connect(&mut self, slot: usize, command: &str, args: &[String], cwd: &Path) -> Result<Value>`, which returns a JSON array of `ToolDef`.
    - `async call(&self, slot: usize, name: &str, args: &Value) -> Result<(String, bool)>`
  - `mcp::tool_def(name: &str, description: &str, schema: Map<String, Value>) -> ToolDef`
  - `mcp::content_text(content: &Value, is_error: bool) -> (String, bool)`

The rmcp calls below follow the crate's documented client example: `().serve(TokioChildProcess::new(cmd)?)`, `list_all_tools()` and `call_tool(CallToolRequestParam { .. })`. If the installed rmcp major renamed any of them, fix the names using docs.rs/rmcp. Keep `Mcp`'s public signatures exactly as above.

- [x] **Step 1: Write the failing tests**

Add `pub mod mcp;` to `src/lib.rs`. Create `src/mcp.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_tool_and_content() {
        let mut schema = Map::new();
        schema.insert("type".into(), json!("object"));
        let d = tool_def("search", "Search.", schema);
        assert_eq!(d.schema, json!({"type": "object"}));
        let c = json!([{"type": "text", "text": "a"}, {"type": "image", "data": "x"}]);
        let (text, err) = content_text(&c, true);
        assert!(err && text.starts_with("a\n{") && text.contains("image"), "{text}");
    }

    #[test]
    fn slots_are_reserved_in_order() {
        let mut m = Mcp::default();
        let a = m.reserve();
        let b = m.reserve();
        assert_eq!((a, b), (0, 1));
    }

    /// Runs only when SLATERUN_MCP_TEST_CMD is set, e.g. "npx -y @modelcontextprotocol/server-everything".
    #[tokio::test]
    async fn lists_and_calls_a_real_server_when_configured() {
        let Ok(cmd) = std::env::var("SLATERUN_MCP_TEST_CMD") else { return };
        let parts: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
        let mut m = Mcp::default();
        let slot = m.reserve();
        let listed = m.connect(slot, &parts[0], &parts[1..], Path::new(".")).await.unwrap();
        let defs: Vec<ToolDef> = serde_json::from_value(listed).unwrap();
        let echo = defs.iter().find(|d| d.name == "echo").expect("server-everything has an echo tool");
        let (out, err) = m.call(slot, &echo.name, &json!({"message": "hi"})).await.unwrap();
        assert!(!err && out.contains("hi"), "{out}");
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test mcp::`
Expected: compile error `cannot find type Mcp`.

- [x] **Step 3: Implement**

Insert above the test module in `src/mcp.rs`:

```rust
use crate::provider::ToolDef;
use anyhow::{Context, Result, anyhow};
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParam;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use serde_json::{Map, Value};
use std::path::Path;

/// MCP servers for one run. Slots are reserved in config order so indices match in replay,
/// where nothing connects.
#[derive(Default)]
pub struct Mcp {
    servers: Vec<Option<RunningService<RoleClient, ()>>>,
}

impl Mcp {
    pub fn reserve(&mut self) -> usize {
        self.servers.push(None);
        self.servers.len() - 1
    }

    /// Starts the server for `slot` and returns its tools as a JSON array of `ToolDef`.
    pub async fn connect(&mut self, slot: usize, command: &str, args: &[String], cwd: &Path) -> Result<Value> {
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args).current_dir(cwd);
        let transport = TokioChildProcess::new(cmd).with_context(|| format!("start MCP server {command}"))?;
        let service = ().serve(transport).await.with_context(|| format!("initialize MCP server {command}"))?;
        let tools = service.list_all_tools().await.context("list MCP tools")?;
        let defs: Vec<ToolDef> = tools
            .into_iter()
            .map(|t| tool_def(&t.name, t.description.as_deref().unwrap_or_default(), (*t.input_schema).clone()))
            .collect();
        self.servers[slot] = Some(service);
        Ok(serde_json::to_value(defs)?)
    }

    pub async fn call(&self, slot: usize, name: &str, args: &Value) -> Result<(String, bool)> {
        let service = self
            .servers
            .get(slot)
            .and_then(Option::as_ref)
            .ok_or_else(|| anyhow!("MCP server {slot} is not connected"))?;
        let result = service
            .call_tool(CallToolRequestParam { name: name.to_string().into(), arguments: args.as_object().cloned() })
            .await
            .with_context(|| format!("MCP call {name}"))?;
        Ok(content_text(&serde_json::to_value(&result.content)?, result.is_error.unwrap_or(false)))
    }
}

pub fn tool_def(name: &str, description: &str, schema: Map<String, Value>) -> ToolDef {
    ToolDef { name: name.to_string(), description: description.to_string(), schema: Value::Object(schema) }
}

/// Joins text parts; non-text parts are kept as JSON.
pub fn content_text(content: &Value, is_error: bool) -> (String, bool) {
    let parts: Vec<String> = content
        .as_array()
        .map(|items| items.iter().map(|c| c["text"].as_str().map(str::to_string).unwrap_or_else(|| c.to_string())).collect())
        .unwrap_or_default();
    (parts.join("\n"), is_error)
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test mcp::`
Expected: 3 passed. The live test returns early unless `SLATERUN_MCP_TEST_CMD` is set. Run it once by hand:

```bash
SLATERUN_MCP_TEST_CMD="npx -y @modelcontextprotocol/server-everything" cargo test mcp::tests::lists_and_calls_a_real_server_when_configured
```

- [x] **Step 5: Commit**

```bash
git add src/mcp.rs src/lib.rs
git commit -m "feat: MCP stdio client with slot-stable listing"
```

---

### Task 11: Tools and approvals

**Files:**
- Create: `src/tools.rs`
- Modify: `src/lib.rs` (add `pub mod tools;`)

**Interfaces:**
- Consumes:
  - `config::{Config, AgentCfg, Approve, FunctionCfg, Toolset, parse}`
  - `board::{schema_for, Fields}`
  - `provider::ToolDef`
  - `script::run_cmd`
  - `mcp::Mcp`
  - `canon::canonical`
- Produces:
  - `tools::ListedMcp { pub slot: usize, pub approve: Approve, pub tools: Vec<ToolDef> }`
  - `tools::AgentTools { pub defs: Vec<ToolDef>, .. }` with `async exec(&self, mcp: &Mcp, base: &Path, name: &str, args: &Value) -> Result<Value>`. `exec` returns `{output, is_error, approved_by}`.
  - `tools::build(cfg: &Config, agent: &AgentCfg, mcp: &[ListedMcp]) -> Result<AgentTools>`
  - `tools::post_def(writes: &[String]) -> ToolDef`
  - `tools::scoped(base: &Path, rel: &str) -> Result<PathBuf, String>`

- [x] **Step 1: Write the failing tests**

Add `pub mod tools;` to `src/lib.rs`. Create `src/tools.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    const CFG: &str = r#"
board: { finding: { claim: string } }
functions:
  echo: { description: Echo args., input: { msg: string }, run: [sh, -c, cat] }
  blocked: { description: No., run: [sh, -c, "echo never"], approve: deny }
agents:
  a:
    model: ollama/m
    on: finding
    writes: [finding]
    toolsets: [{ type: think }, { type: fs, approve: auto }, { type: shell, approve: auto }]
    functions: [echo, blocked]
run: {}
"#;

    fn setup() -> (tempfile::TempDir, Config, AgentTools) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = parse(CFG, dir.path()).unwrap();
        let tools = build(&cfg, &cfg.agents["a"], &[]).unwrap();
        (dir, cfg, tools)
    }

    #[test]
    fn builds_defs_in_order() {
        let (_d, _c, t) = setup();
        let names: Vec<_> = t.defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["post", "think", "read_file", "write_file", "shell", "echo", "blocked"]);
        assert_eq!(t.defs[0].schema["properties"]["kind"]["enum"], json!(["finding"]));
        assert_eq!(t.defs[5].schema["required"], json!(["msg"]));
    }

    #[tokio::test]
    async fn runs_builtins_functions_and_policies() {
        let (dir, _c, t) = setup();
        let m = Mcp::default();
        let base = dir.path();
        let r = t.exec(&m, base, "think", &json!({"thought": "x"})).await.unwrap();
        assert_eq!(r, json!({"output": "ok", "is_error": false, "approved_by": "policy"}));
        let r = t.exec(&m, base, "write_file", &json!({"path": "out/a.txt", "content": "hello"})).await.unwrap();
        assert_eq!(r["is_error"], false);
        let r = t.exec(&m, base, "read_file", &json!({"path": "out/a.txt"})).await.unwrap();
        assert_eq!(r["output"], "hello");
        for bad in ["../etc/passwd", "/etc/passwd", ""] {
            let r = t.exec(&m, base, "read_file", &json!({"path": bad})).await.unwrap();
            assert_eq!(r["is_error"], true, "{bad}");
        }
        let r = t.exec(&m, base, "shell", &json!({"command": "printf hi"})).await.unwrap();
        assert_eq!(r["output"], "hi");
        let r = t.exec(&m, base, "echo", &json!({"msg": "yo"})).await.unwrap();
        assert_eq!(r["output"], "{\"msg\":\"yo\"}");
        let r = t.exec(&m, base, "blocked", &json!({})).await.unwrap();
        assert_eq!(r, json!({"output": "denied by policy", "is_error": true, "approved_by": "policy"}));
        let r = t.exec(&m, base, "nope", &json!({})).await.unwrap();
        assert_eq!(r["is_error"], true);
        let r = t.exec(&m, base, "think", &json!({"_invalid_json": "x"})).await.unwrap();
        assert_eq!(r["output"], "arguments were not valid JSON");
    }

    #[test]
    fn duplicate_tool_names_fail() {
        let (_d, cfg, _t) = setup();
        let dup = ListedMcp {
            slot: 0,
            approve: Approve::Auto,
            tools: vec![ToolDef { name: "think".into(), description: String::new(), schema: json!({}) }],
        };
        let mut agent = cfg.agents["a"].clone();
        agent.toolsets.push(Toolset::Mcp { command: "x".into(), args: vec![], approve: Approve::Auto });
        assert!(build(&cfg, &agent, &[dup]).unwrap_err().to_string().contains("duplicate tool name `think`"));
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test tools::`
Expected: compile error `cannot find type AgentTools`.

- [x] **Step 3: Implement**

Insert above the test module in `src/tools.rs`:

```rust
use crate::board::{Fields, schema_for};
use crate::canon::canonical;
use crate::config::{AgentCfg, Approve, Config, FunctionCfg, Toolset};
use crate::mcp::Mcp;
use crate::provider::ToolDef;
use crate::script::run_cmd;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

const SHELL_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone)]
enum ToolImpl {
    Think,
    ReadFile,
    WriteFile(Approve),
    Shell(Approve),
    Function(FunctionCfg),
    Mcp { slot: usize, approve: Approve },
}

impl ToolImpl {
    fn approve(&self) -> Approve {
        match self {
            ToolImpl::Think | ToolImpl::ReadFile => Approve::Auto,
            ToolImpl::WriteFile(a) | ToolImpl::Shell(a) | ToolImpl::Mcp { approve: a, .. } => *a,
            ToolImpl::Function(f) => f.approve,
        }
    }
}

/// One MCP toolset already listed: its slot, approval policy and tools.
pub struct ListedMcp {
    pub slot: usize,
    pub approve: Approve,
    pub tools: Vec<ToolDef>,
}

#[derive(Debug, Default)]
pub struct AgentTools {
    pub defs: Vec<ToolDef>,
    impls: BTreeMap<String, ToolImpl>,
}

pub fn post_def(writes: &[String]) -> ToolDef {
    ToolDef {
        name: "post".into(),
        description: format!(
            "Add an entry to the shared board. `kind` must be one of: {}. `data` must have exactly that kind's fields.",
            writes.join(", ")
        ),
        schema: json!({
            "type": "object",
            "properties": {"kind": {"type": "string", "enum": writes}, "data": {"type": "object"}},
            "required": ["kind", "data"],
        }),
    }
}

fn def(name: &str, description: &str, fields: Value) -> ToolDef {
    let fields: Fields = serde_json::from_value(fields).expect("built-in tool fields");
    ToolDef { name: name.into(), description: description.into(), schema: schema_for(&fields) }
}

/// Tool list for one model agent: `post`, then toolsets in config order, then functions.
pub fn build(cfg: &Config, agent: &AgentCfg, mcp: &[ListedMcp]) -> Result<AgentTools> {
    let mut t = AgentTools::default();
    t.add(post_def(&agent.writes), None)?;
    let mut listed = mcp.iter();
    for ts in &agent.toolsets {
        match ts {
            Toolset::Think => t.add(
                def("think", "Think step by step. Returns ok.", json!({"thought": "string"})),
                Some(ToolImpl::Think),
            )?,
            Toolset::Fs { approve } => {
                t.add(def("read_file", "Read a text file inside the project.", json!({"path": "string"})), Some(ToolImpl::ReadFile))?;
                t.add(
                    def("write_file", "Write a text file inside the project.", json!({"path": "string", "content": "string"})),
                    Some(ToolImpl::WriteFile(*approve)),
                )?;
            }
            Toolset::Shell { approve } => t.add(
                def("shell", "Run a shell command in the project directory.", json!({"command": "string"})),
                Some(ToolImpl::Shell(*approve)),
            )?,
            Toolset::Mcp { .. } => {
                let Some(server) = listed.next() else { bail!("MCP toolset was not listed") };
                for d in &server.tools {
                    t.add(d.clone(), Some(ToolImpl::Mcp { slot: server.slot, approve: server.approve }))?;
                }
            }
        }
    }
    for name in &agent.functions {
        let f = &cfg.functions[name];
        t.add(
            ToolDef { name: name.clone(), description: f.description.clone(), schema: schema_for(&f.input) },
            Some(ToolImpl::Function(f.clone())),
        )?;
    }
    Ok(t)
}

impl AgentTools {
    fn add(&mut self, d: ToolDef, imp: Option<ToolImpl>) -> Result<()> {
        if self.defs.iter().any(|x| x.name == d.name) {
            bail!("duplicate tool name `{}`", d.name);
        }
        if let Some(i) = imp {
            self.impls.insert(d.name.clone(), i);
        }
        self.defs.push(d);
        Ok(())
    }

    /// Runs a tool after its approval check. Returns `{output, is_error, approved_by}`.
    pub async fn exec(&self, mcp: &Mcp, base: &Path, name: &str, args: &Value) -> Result<Value> {
        let Some(imp) = self.impls.get(name) else {
            return Ok(result(format!("unknown tool `{name}`"), true, "none"));
        };
        if args.get("_invalid_json").is_some() {
            return Ok(result("arguments were not valid JSON".into(), true, "none"));
        }
        let approved_by = match imp.approve() {
            Approve::Deny => return Ok(result("denied by policy".into(), true, "policy")),
            Approve::Auto => "policy",
            Approve::Ask => {
                if !ask_user(name, args).await {
                    return Ok(result("denied by user".into(), true, "user"));
                }
                "user"
            }
        };
        let s = |k: &str| args[k].as_str().unwrap_or_default().to_string();
        let (output, is_error) = match imp {
            ToolImpl::Think => ("ok".to_string(), false),
            ToolImpl::ReadFile => match scoped(base, &s("path")) {
                Err(e) => (e, true),
                Ok(p) => match tokio::fs::read_to_string(&p).await {
                    Ok(text) => (text, false),
                    Err(e) => (format!("read failed: {e}"), true),
                },
            },
            ToolImpl::WriteFile(_) => match scoped(base, &s("path")) {
                Err(e) => (e, true),
                Ok(p) => {
                    if let Some(dir) = p.parent() {
                        let _ = tokio::fs::create_dir_all(dir).await;
                    }
                    match tokio::fs::write(&p, s("content")).await {
                        Ok(()) => ("written".to_string(), false),
                        Err(e) => (format!("write failed: {e}"), true),
                    }
                }
            },
            ToolImpl::Shell(_) => {
                run_cmd(&["sh".to_string(), "-c".to_string(), s("command")], base, None, SHELL_TIMEOUT_SECS).await
            }
            ToolImpl::Function(f) => run_cmd(&f.run, base, Some(canonical(args)), f.timeout_secs).await,
            ToolImpl::Mcp { slot, .. } => mcp.call(*slot, name, args).await.unwrap_or_else(|e| (format!("{e:#}"), true)),
        };
        Ok(result(output, is_error, approved_by))
    }
}

fn result(output: String, is_error: bool, approved_by: &str) -> Value {
    json!({"output": output, "is_error": is_error, "approved_by": approved_by})
}

/// Relative paths without `..` only. Symlinks are not resolved; the OS sandbox closes that in v2.
pub fn scoped(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if rel.is_empty() || p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("path `{rel}` must be relative and stay inside the project"));
    }
    Ok(base.join(p))
}

/// `ask` policy: prompt on stderr, read y/N from stdin. No terminal means deny.
async fn ask_user(name: &str, args: &Value) -> bool {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    let prompt = format!("allow `{name}` {}? [y/N] ", canonical(args));
    tokio::task::spawn_blocking(move || {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        matches!(line.trim(), "y" | "Y" | "yes")
    })
    .await
    .unwrap_or(false)
}
```

- [x] **Step 4: Run the tests to verify they pass**

Run: `cargo test tools::`
Expected: 3 passed.

- [x] **Step 5: Commit**

```bash
git add src/tools.rs src/lib.rs
git commit -m "feat: built-in tools, script-backed functions and approval policies"
```

---

### Task 12: Agent steps, scheduler and replay

> **Post-ship addendum, 2026-11-09 ([proposal-feature.md](proposal-feature.md) F3):** `scheduler::run` now races `drive` against Ctrl-C (`biased`, signal first, so the handler exists before the first step) and ends the run `interrupted`. `scheduler::resume` starts a run with `resumed_from` set and `Mode::Resume(recorded)`: `Effects::run` serves recorded results until all are used, then goes live; `mcp.list` always runs live and must match its record. `Log::open` adds the `runs.resumed_from` column to v0 databases. New CLI command `slaterun resume <run> <file>`; the viewer tags resumed runs and colors `interrupted` as stopped (design.md §3, §7, §13, §14). New tests: three in `effects.rs`, two in `log.rs`, two in `tests/scheduler.rs`, one in `tests/cli.rs`.

> **Post-ship addendum, 2026-10-29:** added `replay_detects_divergence_when_a_recorded_result_is_tampered_with`, which tampers a stored `model.call` event's payload directly in the SQLite file and asserts `replay()` reports `identical == false`, proving divergence detection catches content drift and not only missing-key errors (design.md §3).

**Files:**
- Create: `src/agent.rs`, `src/scheduler.rs`, `tests/scheduler.rs`
- Modify: `src/lib.rs` (add `pub mod agent;` and `pub mod scheduler;`)

**Interfaces:**
- Consumes: everything from Tasks 1–11, with the exact signatures given there.
- Produces:
  - `agent::Ctx<'a> { cfg, log, run_id, providers, client, mcp, effects, budget, loops, board }`
  - `agent::StepEnd`, with variants `Done`, `Budget(String)` and `Loop(String)`.
  - `agent::system_prompt(&Config, &AgentCfg) -> String`
  - `agent::board_view(&Board, &AgentCfg, trigger: &Entry) -> Vec<Entry>`
  - `agent::render_view(&[Entry], trigger: &Entry) -> String`
  - `agent::post(&mut Ctx, writer: &str, &AgentCfg, args: &Value) -> Result<(String, bool)>`
  - `agent::model_step(&mut Ctx, name: &str, &AgentCfg, &AgentTools, trigger: &Entry) -> Result<StepEnd>`
  - `agent::script_step(&mut Ctx, name: &str, &AgentCfg, trigger: &Entry) -> Result<StepEnd>`
  - `scheduler::Outcome { run_id: String, status: String, head: Option<String> }`
  - `scheduler::run(cfg: &Config, config_text: &str, log: &Log, mode: Mode, replay_of: Option<&str>) -> Result<Outcome>`
  - `scheduler::replay(log: &Log, run_id: &str) -> Result<(Outcome, bool /* identical */)>`

- [x] **Step 1: Write the failing integration tests**

Add `pub mod agent;` and `pub mod scheduler;` to `src/lib.rs`. Create `tests/scheduler.rs`:

```rust
use slaterun::config;
use slaterun::effects::Mode;
use slaterun::log::Log;
use slaterun::scheduler::{replay, run};
use serde_json::{Value, json};

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": null,
        "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 10}})
}

fn say(text: &str) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": text}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 3}})
}

struct Fixture {
    dir: tempfile::TempDir,
    log: Log,
}

fn fixture(yaml: &str, responses: &[Value]) -> (Fixture, config::Config, String) {
    let dir = tempfile::tempdir().unwrap();
    let lines: Vec<String> = responses.iter().map(Value::to_string).collect();
    std::fs::write(dir.path().join("responses.jsonl"), lines.join("\n")).unwrap();
    std::fs::write(dir.path().join("agent.yaml"), yaml).unwrap();
    let (cfg, text) = config::load(&dir.path().join("agent.yaml")).unwrap();
    let log = Log::open(&dir.path().join("t.db")).unwrap();
    (Fixture { dir, log }, cfg, text)
}

const RESEARCH: &str = r#"
providers:
  fake: { kind: script, responses: responses.jsonl }
board:
  question: { text: string }
  finding: { claim: string, source: string }
  answer: { text: string }
agents:
  researcher:
    model: fake/m
    on: question
    reads: [question]
    writes: [finding]
  writer:
    model: fake/m
    on: { kind: finding, min: 1 }
    reads: [question, finding]
    writes: [answer]
run:
  post: { question: { text: "Is Rust fast?" } }
  until: answer
"#;

fn research_responses() -> Vec<Value> {
    vec![
        call("c1", "post", json!({"kind": "finding", "data": {"claim": "Rust is fast", "source": "bench"}})),
        say("done"),
        call("c2", "post", json!({"kind": "answer", "data": {"text": "Yes (bench)"}})),
        say("done"),
    ]
}

#[tokio::test]
async fn research_run_finishes_and_replays_identically_without_responses() {
    let (fx, cfg, text) = fixture(RESEARCH, &research_responses());
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "done");
    let events = fx.log.events(&out.run_id, 0).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "run.start", "board.write", "wake", "model.call", "cost", "board.write", "model.call", "cost",
            "wake", "model.call", "cost", "board.write", "model.call", "cost", "run.end"
        ]
    );
    let prompt = events[3].payload["request"]["body"]["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.contains("[#1 question by run] {\"text\":\"Is Rust fast?\"}"), "{prompt}");
    let all = serde_json::to_string(&events).unwrap();
    assert!(!all.contains(fx.dir.path().to_str().unwrap()), "absolute paths leaked into events");
    std::fs::remove_file(fx.dir.path().join("responses.jsonl")).unwrap();
    let (rep, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert!(identical, "replay {:?} vs original {:?}", rep.head, out.head);
    assert_eq!(rep.status, "done");
}

#[tokio::test]
async fn malformed_tool_arguments_are_rejected_and_the_run_continues() {
    let mut bad = call("c1", "post", json!({}));
    bad["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] = json!("{not json");
    let (fx, cfg, text) = fixture(RESEARCH, &[bad, say("gave up")]);
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "quiet");
    let rejects = fx.log.events(&out.run_id, 0).unwrap().into_iter().filter(|e| e.kind == "board.reject").count();
    assert_eq!(rejects, 1);
}

#[tokio::test]
async fn budget_stops_before_an_unaffordable_call() {
    let yaml = RESEARCH
        .replace("providers:", "models:\n  fake/m: { input: 1000.0, output: 1000.0 }\nproviders:")
        .replace("  until: answer", "  until: answer\n  budget: { usd: 0.5 }");
    let (fx, cfg, text) = fixture(&yaml, &research_responses());
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "budget");
    assert!(!fx.log.events(&out.run_id, 0).unwrap().iter().any(|e| e.kind == "model.call"));
}

#[tokio::test]
async fn repeated_identical_tool_calls_stop_the_run() {
    let yaml = RESEARCH.replace("    reads: [question]\n", "    reads: [question]\n    toolsets: [{ type: think }]\n");
    let think = || call("c1", "think", json!({"thought": "hmm"}));
    let (fx, cfg, text) = fixture(&yaml, &[think(), think(), think(), think()]);
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "loop");
    let (_, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert!(identical);
}

#[tokio::test]
async fn script_participants_write_entries_and_survive_timeouts() {
    let yaml = r#"
board:
  ticket: { text: string }
  label: { name: string }
  done: { ok: boolean }
agents:
  labeler:
    run: [sh, -c, "echo '{\"kind\":\"label\",\"data\":{\"name\":\"bug\"}}'"]
    on: ticket
    writes: [label]
  slow:
    run: [sh, -c, "sleep 5"]
    on: label
    writes: [done]
    timeout_secs: 1
run:
  post: { ticket: { text: "crash on start" } }
  until: done
"#;
    let (fx, cfg, text) = fixture(yaml, &[]);
    let out = run(&cfg, &text, &fx.log, Mode::Live, None).await.unwrap();
    assert_eq!(out.status, "quiet");
    let events = fx.log.events(&out.run_id, 0).unwrap();
    assert!(events.iter().any(|e| e.kind == "board.write" && e.payload["data"] == json!({"name": "bug"})));
    assert!(events.iter().any(|e| e.kind == "script.error" && e.payload["output"].as_str().unwrap().contains("timed out")));
    let (_, identical) = replay(&fx.log, &out.run_id).await.unwrap();
    assert!(identical);
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test --test scheduler`
Expected: compile error `could not find scheduler in slaterun`.

- [x] **Step 3: Implement `src/agent.rs`**

```rust
use crate::board::{self, Board, Entry, schema_for};
use crate::budget::Budget;
use crate::canon::canonical;
use crate::config::{AgentCfg, Config};
use crate::effects::Effects;
use crate::log::Log;
use crate::loops::LoopDetector;
use crate::mcp::Mcp;
use crate::provider::{Msg, Providers, Request};
use crate::script::run_cmd;
use crate::tools::AgentTools;
use anyhow::Result;
use serde_json::{Value, json};

/// Everything one run needs. Refs are shared; owned fields are the run's mutable state.
pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub log: &'a Log,
    pub run_id: &'a str,
    pub providers: &'a Providers,
    pub client: &'a reqwest::Client,
    pub mcp: &'a Mcp,
    pub effects: Effects,
    pub budget: Budget,
    pub loops: LoopDetector,
    pub board: Board,
}

#[derive(Debug, PartialEq)]
pub enum StepEnd {
    Done,
    Budget(String),
    Loop(String),
}

pub fn system_prompt(cfg: &Config, agent: &AgentCfg) -> String {
    let mut s = agent.instruction.trim().to_string();
    if !s.is_empty() {
        s.push_str("\n\n");
    }
    s.push_str("You work on a shared board. The user message lists the board entries you can see. Add entries with the `post` tool.\nKinds you may post:\n");
    for k in &agent.writes {
        s.push_str(&format!("- {k}: {}\n", canonical(&schema_for(&cfg.board[k]))));
    }
    s.push_str("When you have nothing more to post, reply with a short final message and no tool calls.");
    s
}

/// Entries of the agent's `reads` kinds plus the trigger's kind, oldest first.
pub fn board_view(board: &Board, agent: &AgentCfg, trigger: &Entry) -> Vec<Entry> {
    let mut kinds = agent.reads.clone();
    if !kinds.contains(&trigger.kind) {
        kinds.push(trigger.kind.clone());
    }
    board.view(&kinds).into_iter().cloned().collect()
}

pub fn render_view(view: &[Entry], trigger: &Entry) -> String {
    let mut s = String::from("Board (oldest first):\n");
    for e in view {
        s.push_str(&format!("[#{} {} by {}] {}\n", e.n, e.kind, e.by, canonical(&e.data)));
    }
    s.push_str(&format!("\nYou were woken by entry #{}.", trigger.n));
    s
}

/// Validates and writes one entry; a rejection is recorded and returned as an error result.
pub fn post(ctx: &mut Ctx<'_>, writer: &str, agent: &AgentCfg, args: &Value) -> Result<(String, bool)> {
    let kind = args["kind"].as_str().unwrap_or_default();
    let check = if agent.writes.iter().any(|k| k == kind) {
        board::validate(&ctx.cfg.board, kind, &args["data"])
    } else {
        Err(format!("you may only post: {}", agent.writes.join(", ")))
    };
    if let Err(why) = check {
        ctx.log.append(ctx.run_id, "board.reject", Some(writer), json!({"kind": kind, "data": args["data"], "why": why}))?;
        return Ok((format!("rejected: {why}"), true));
    }
    let entry = ctx.board.push(kind, args["data"].clone(), writer);
    ctx.log.append(ctx.run_id, "board.write", Some(writer), json!(entry))?;
    Ok((format!("posted #{}", entry.n), false))
}

pub async fn model_step(
    ctx: &mut Ctx<'_>,
    name: &str,
    agent: &AgentCfg,
    tools: &AgentTools,
    trigger: &Entry,
) -> Result<StepEnd> {
    let (cfg, log, run_id, client, providers, mcp) = (ctx.cfg, ctx.log, ctx.run_id, ctx.client, ctx.providers, ctx.mcp);
    let model = agent.model.as_deref().unwrap_or_default();
    let (provider, model_id) = providers.get(model)?;
    let price = cfg.models.get(model);
    let system = system_prompt(cfg, agent);
    let mut msgs = vec![Msg::User(render_view(&board_view(&ctx.board, agent, trigger), trigger))];
    for _ in 0..agent.max_turns {
        let req = Request {
            model: model_id,
            system: &system,
            msgs: &msgs,
            tools: &tools.defs,
            max_tokens: agent.max_tokens,
            extra: &agent.extra,
            cache_key: name,
        };
        let (url, body) = provider.render(&req);
        if let Err(why) = ctx.budget.reserve(price, canonical(&body).len(), agent.max_tokens) {
            return Ok(StepEnd::Budget(why));
        }
        let request = json!({"url": url, "body": body});
        let (u, b) = (&url, &body);
        let (key, raw) =
            ctx.effects.run(log, run_id, "model.call", Some(name), request, move || provider.send(client, u, b)).await?;
        let reply = provider.parse(&raw)?;
        let cost = ctx.budget.settle(price, &reply.usage);
        log.append(run_id, "cost", Some(name), json!({"usd": cost, "total": ctx.budget.spent()}))?;
        if let Err(why) = ctx.loops.observe(name, &key, &raw, agent.loop_threshold) {
            return Ok(StepEnd::Loop(why));
        }
        msgs.push(Msg::Assistant { raw: reply.raw_assistant });
        if reply.calls.is_empty() {
            return Ok(StepEnd::Done);
        }
        for call in &reply.calls {
            let (output, is_error) = if call.name == "post" {
                post(ctx, name, agent, &call.args)?
            } else {
                let base = cfg.base_dir.as_path();
                let (n, a) = (&call.name, &call.args);
                let request = json!({"tool": call.name, "args": call.args});
                let (key, res) = ctx
                    .effects
                    .run(log, run_id, "tool.call", Some(name), request, move || tools.exec(mcp, base, n, a))
                    .await?;
                if let Err(why) = ctx.loops.observe(name, &key, &res, agent.loop_threshold) {
                    return Ok(StepEnd::Loop(why));
                }
                (res["output"].as_str().unwrap_or_default().to_string(), res["is_error"].as_bool().unwrap_or(true))
            };
            msgs.push(Msg::ToolResult { id: call.id.clone(), output, is_error });
        }
    }
    log.append(run_id, "step.max_turns", Some(name), json!({"max_turns": agent.max_turns}))?;
    Ok(StepEnd::Done)
}

pub async fn script_step(ctx: &mut Ctx<'_>, name: &str, agent: &AgentCfg, trigger: &Entry) -> Result<StepEnd> {
    let (cfg, log, run_id) = (ctx.cfg, ctx.log, ctx.run_id);
    let cmd: &[String] = agent.run.as_deref().unwrap_or_default();
    let input = json!({"trigger": trigger, "board": board_view(&ctx.board, agent, trigger)});
    let stdin = canonical(&input);
    let (base, timeout) = (cfg.base_dir.as_path(), agent.timeout_secs);
    let request = json!({"run": cmd, "input": input});
    let (key, res) = ctx
        .effects
        .run(log, run_id, "script.run", Some(name), request, move || async move {
            let (output, is_error) = run_cmd(cmd, base, Some(stdin), timeout).await;
            Ok::<Value, anyhow::Error>(json!({"output": output, "is_error": is_error}))
        })
        .await?;
    if let Err(why) = ctx.loops.observe(name, &key, &res, agent.loop_threshold) {
        return Ok(StepEnd::Loop(why));
    }
    if res["is_error"].as_bool().unwrap_or(true) {
        log.append(run_id, "script.error", Some(name), json!({"output": res["output"]}))?;
        return Ok(StepEnd::Done);
    }
    let output = res["output"].as_str().unwrap_or_default().to_string();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(args) => {
                post(ctx, name, agent, &args)?;
            }
            Err(e) => {
                log.append(run_id, "board.reject", Some(name), json!({"line": line, "why": e.to_string()}))?;
            }
        }
    }
    Ok(StepEnd::Done)
}
```

- [x] **Step 4: Implement `src/scheduler.rs`**

```rust
use crate::agent::{Ctx, StepEnd, model_step, script_step};
use crate::board::Board;
use crate::budget::Budget;
use crate::config::{self, Config, Toolset};
use crate::effects::{Effects, Mode, Recorded};
use crate::log::Log;
use crate::loops::LoopDetector;
use crate::mcp::Mcp;
use crate::provider::{Providers, ToolDef};
use crate::tools::{self, AgentTools, ListedMcp};
use anyhow::{Result, anyhow};
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub run_id: String,
    pub status: String,
    pub head: Option<String>,
}

/// Runs a config to completion. Errors inside the run end it with status `error`.
pub async fn run(cfg: &Config, config_text: &str, log: &Log, mode: Mode, replay_of: Option<&str>) -> Result<Outcome> {
    let run_id = log.start_run(config_text, replay_of)?;
    let (status, error) = match drive(cfg, log, &run_id, mode).await {
        Ok(status) => (status, None),
        Err(e) => ("error".to_string(), Some(format!("{e:#}"))),
    };
    log.append(&run_id, "run.end", None, json!({"status": status, "error": error}))?;
    log.finish(&run_id, &status)?;
    let head = log.run(&run_id)?.and_then(|(info, _)| info.head);
    Ok(Outcome { run_id, status, head })
}

/// Re-runs a recorded run from its own events. Identical means the same head ID.
pub async fn replay(log: &Log, run_id: &str) -> Result<(Outcome, bool)> {
    let (original, text) = log.run(run_id)?.ok_or_else(|| anyhow!("no run `{run_id}`"))?;
    let cfg = config::parse(&text, Path::new("."))?;
    let recorded = Recorded::from_events(&log.events(run_id, 0)?);
    let outcome = run(&cfg, &text, log, Mode::Replay(recorded), Some(run_id)).await?;
    let identical = outcome.head.is_some() && outcome.head == original.head;
    Ok((outcome, identical))
}

async fn drive(cfg: &Config, log: &Log, run_id: &str, mode: Mode) -> Result<String> {
    log.append(run_id, "run.start", None, json!({}))?;
    let providers = Providers::new(cfg);
    let client = reqwest::Client::builder().timeout(Duration::from_secs(600)).build()?;
    let mut effects = Effects::new(mode);
    let mut mcp = Mcp::default();
    let mut agent_tools: BTreeMap<String, AgentTools> = BTreeMap::new();
    for (name, agent) in cfg.agents.iter().filter(|(_, a)| a.model.is_some()) {
        let mut listed = Vec::new();
        for ts in &agent.toolsets {
            if let Toolset::Mcp { command, args, approve } = ts {
                let slot = mcp.reserve();
                let base = cfg.base_dir.as_path();
                let m = &mut mcp;
                let request = json!({"command": command, "args": args});
                let (_, value) = effects
                    .run(log, run_id, "mcp.list", Some(name.as_str()), request, move || {
                        Mcp::connect(m, slot, command, args, base)
                    })
                    .await?;
                let tools: Vec<ToolDef> = serde_json::from_value(value)?;
                listed.push(ListedMcp { slot, approve: *approve, tools });
            }
        }
        agent_tools.insert(name.clone(), tools::build(cfg, agent, &listed)?);
    }
    let mut ctx = Ctx {
        cfg,
        log,
        run_id,
        providers: &providers,
        client: &client,
        mcp: &mcp,
        effects,
        budget: Budget::new(&cfg.run.budget),
        loops: LoopDetector::default(),
        board: Board::default(),
    };
    for (kind, data) in &cfg.run.post {
        let entry = ctx.board.push(kind, data.clone(), "run");
        log.append(run_id, "board.write", None, json!(entry))?;
    }
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut scanned = 0;
    loop {
        while scanned < ctx.board.entries.len() {
            let kind = ctx.board.entries[scanned].kind.clone();
            if cfg.run.until.as_deref() == Some(kind.as_str()) {
                return Ok("done".into());
            }
            for (name, agent) in &cfg.agents {
                if agent.on.kind() == kind && ctx.board.count_upto(&kind, scanned) >= agent.on.min() {
                    queue.push_back((name.clone(), scanned));
                }
            }
            scanned += 1;
        }
        let Some((name, idx)) = queue.pop_front() else { return Ok("quiet".into()) };
        if let Err(why) = ctx.budget.step() {
            log.append(run_id, "run.stop", None, json!({"reason": why}))?;
            return Ok("budget".into());
        }
        let trigger = ctx.board.entries[idx].clone();
        log.append(run_id, "wake", Some(name.as_str()), json!({"entry": trigger.n}))?;
        let agent = &cfg.agents[&name];
        let end = match agent.model {
            Some(_) => model_step(&mut ctx, &name, agent, &agent_tools[&name], &trigger).await?,
            None => script_step(&mut ctx, &name, agent, &trigger).await?,
        };
        let (status, why) = match end {
            StepEnd::Done => continue,
            StepEnd::Budget(why) => ("budget", why),
            StepEnd::Loop(why) => ("loop", why),
        };
        log.append(run_id, "run.stop", None, json!({"reason": why}))?;
        return Ok(status.into());
    }
}
```

- [x] **Step 5: Run the tests to verify they pass**

Run: `cargo test --test scheduler`
Expected: 5 passed. The script test takes about 1 s because of its timeout.

If the compiler rejects a closure passed to `Effects::run` with "captured variable cannot escape FnOnce closure body", make sure the closure is `move` and only captures references or owned values. The code above already follows that pattern.

- [x] **Step 6: Run the whole suite**

Run: `cargo test`
Expected: all unit and integration tests pass.

- [x] **Step 7: Commit**

```bash
git add src/agent.rs src/scheduler.rs src/lib.rs tests/scheduler.rs
git commit -m "feat: board scheduler with model and script steps, budget, loops and exact replay"
```

---

### Task 13: Trace viewer

> **Post-ship addendum, 2026-10-30:** after v0 shipped, the viewer gained a `GET /api/runs/{id}/budget` route (TDD'd the same way as the rest of this task), then two design passes. First: status LED/accent per run status, spend/step meters, a per-kind filter row, click-to-expand payloads. Second, a fuller redesign to match `docs/ui-mockup.html` (the design reference, kept in lockstep): a searchable run list, four stat cards (Cost/Steps/Duration/Agents), an accordion event list with syntax-highlighted JSON and a Copy button, live filter-chip counts with All/None, event search (`/` to focus), and a persisted light/dark theme toggle. Hand-rolled CSS (`light-dark()`, `:has()`, `color-mix()`), no utility framework; Google Fonts (Inter + JetBrains Mono) is the only network dependency (documented in design.md §14/§15). Steps below are the original v0 build; they were not rewritten.

**Files:**
- Create: `src/ui.rs`, `src/ui/index.html`
- Modify: `src/lib.rs` (add `pub mod ui;`)

**Interfaces:**
- Consumes: `log::Log` (`runs`, `events`).
- Produces:
  - `ui::app(log: Log) -> axum::Router`
  - `ui::serve(db: &Path, port: u16) -> Result<()>`, which binds `127.0.0.1:port`.
  - Routes:
    - `GET /`
    - `GET /api/runs`
    - `GET /api/runs/{id}/events`
    - `GET /api/runs/{id}/stream` (SSE; each message is a JSON array of new events; polls every 200 ms)

- [x] **Step 1: Write the failing tests**

Add `pub mod ui;` to `src/lib.rs`. Create `src/ui.rs` containing only:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    fn seeded() -> (tempfile::TempDir, Log, String) {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(&dir.path().join("t.db")).unwrap();
        let run = log.start_run("cfg", None).unwrap();
        log.append(&run, "board.write", Some("a"), json!({"kind": "q", "data": {"text": "<img src=x onerror=alert(1)>"}}))
            .unwrap();
        (dir, log, run)
    }

    async fn get_json(app: Router, uri: &str) -> Value {
        let resp = app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
        assert!(resp.status().is_success(), "{uri}: {}", resp.status());
        serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn serves_runs_and_events_as_json() {
        let (_dir, log, run) = seeded();
        let app = app(log);
        let runs = get_json(app.clone(), "/api/runs").await;
        assert_eq!(runs[0]["run_id"], run);
        let events = get_json(app, &format!("/api/runs/{run}/events")).await;
        assert_eq!(events[0]["kind"], "board.write");
    }

    #[test]
    fn page_never_injects_html() {
        let page = include_str!("ui/index.html");
        assert!(page.contains("textContent"));
        assert!(!page.contains("innerHTML") && !page.contains("insertAdjacentHTML") && !page.contains("document.write"));
    }
}
```

- [x] **Step 2: Run the tests to verify they fail**

Run: `cargo test ui::`
Expected: compile error `cannot find function app`, plus a missing `ui/index.html`.

- [x] **Step 3: Write `src/ui/index.html`**

```html
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Slaterun</title>
<style>
  :root { --bg: #fff; --fg: #1a1a1a; --muted: #666; --line: #e5e5e5; --accent: #2563eb; --warn: #b45309; }
  @media (prefers-color-scheme: dark) {
    :root { --bg: #111; --fg: #eee; --muted: #999; --line: #2a2a2a; --accent: #60a5fa; --warn: #f59e0b; }
  }
  body { margin: 0; font: 14px/1.4 system-ui, sans-serif; background: var(--bg); color: var(--fg);
         display: grid; grid-template-columns: 260px 1fr; height: 100vh; }
  nav { border-right: 1px solid var(--line); overflow: auto; }
  nav button { display: block; width: 100%; text-align: left; padding: 8px 12px; border: 0;
               border-bottom: 1px solid var(--line); background: none; color: inherit; font: inherit; cursor: pointer; }
  nav button.on { background: var(--line); }
  main { overflow: auto; padding: 12px 16px; }
  h1 { font-size: 16px; }
  table { border-collapse: collapse; width: 100%; font: 12px ui-monospace, monospace; }
  td { border-bottom: 1px solid var(--line); padding: 4px 6px; vertical-align: top; }
  td.payload { white-space: pre-wrap; word-break: break-word; }
  .muted { color: var(--muted); }
  tr.wake td:nth-child(2), tr.board\.write td:nth-child(2) { color: var(--accent); }
  tr.run\.stop td:nth-child(2), tr.board\.reject td:nth-child(2), tr.script\.error td:nth-child(2) { color: var(--warn); }
  tr.run\.end td:nth-child(2) { font-weight: 600; }
  @media (max-width: 700px) {
    body { grid-template-columns: 1fr; grid-template-rows: 30vh 1fr; }
    nav { border-right: 0; border-bottom: 1px solid var(--line); }
  }
</style>
</head>
<body>
<nav id="runs"></nav>
<main>
  <h1 id="title" class="muted">Pick a run</h1>
  <p id="total" class="muted"></p>
  <table><tbody id="events"></tbody></table>
</main>
<script>
// Payloads hold model output: build every node with textContent, never markup.
const $ = (id) => document.getElementById(id);
let source = null;
let current = null;

function cell(text, cls) {
  const td = document.createElement("td");
  td.textContent = text;
  if (cls) td.className = cls;
  return td;
}

function addEvents(events) {
  for (const e of events) {
    const tr = document.createElement("tr");
    tr.className = e.kind;
    tr.append(cell("#" + e.seq, "muted"), cell(e.kind), cell(e.agent || ""), cell(JSON.stringify(e.payload), "payload"));
    $("events").append(tr);
    if (e.kind === "cost") $("total").textContent = "spent $" + Number(e.payload.total).toFixed(4);
  }
}

function show(run) {
  if (source) source.close();
  current = run.run_id;
  $("events").replaceChildren();
  $("total").textContent = "";
  $("title").textContent = "run " + run.run_id + " · " + run.status;
  for (const b of $("runs").children) b.classList.toggle("on", b.dataset.id === current);
  source = new EventSource("/api/runs/" + encodeURIComponent(run.run_id) + "/stream");
  source.onmessage = (m) => addEvents(JSON.parse(m.data));
}

async function loadRuns() {
  const runs = await (await fetch("/api/runs")).json();
  $("runs").replaceChildren(...runs.map((r) => {
    const b = document.createElement("button");
    b.dataset.id = r.run_id;
    b.textContent = r.run_id + "  " + r.status + (r.replay_of ? "  (replay)" : "");
    b.classList.toggle("on", r.run_id === current);
    b.onclick = () => show(r);
    return b;
  }));
}

loadRuns();
setInterval(loadRuns, 3000);
</script>
</body>
</html>
```

- [x] **Step 4: Implement `src/ui.rs`**

Insert above the test module:

```rust
use crate::log::Log;
use anyhow::Result;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::get;
use futures::stream::{self, Stream};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Shared = Arc<Mutex<Log>>;

pub fn app(log: Log) -> Router {
    Router::new()
        .route("/", get(|| async { Html(include_str!("ui/index.html")) }))
        .route("/api/runs", get(runs))
        .route("/api/runs/{id}/events", get(events))
        .route("/api/runs/{id}/stream", get(stream))
        .with_state(Arc::new(Mutex::new(log)))
}

/// Serves the viewer on localhost only.
pub async fn serve(db: &std::path::Path, port: u16) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("slaterun ui: http://127.0.0.1:{port}");
    axum::serve(listener, app(Log::open(db)?)).await?;
    Ok(())
}

fn json_or_500<T: serde::Serialize>(r: Result<T>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response(),
    }
}

async fn runs(State(log): State<Shared>) -> Response {
    let result = log.lock().expect("log lock").runs();
    json_or_500(result)
}

async fn events(State(log): State<Shared>, Path(id): Path<String>) -> Response {
    let result = log.lock().expect("log lock").events(&id, 0);
    json_or_500(result)
}

/// Polls the log by `seq` and pushes each batch of new events as one SSE message.
async fn stream(State(log): State<Shared>, Path(id): Path<String>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let updates = stream::unfold((log, id, 0i64), |(log, id, last)| async move {
        loop {
            let batch = log.lock().expect("log lock").events(&id, last).unwrap_or_default();
            if let Some(newest) = batch.last().map(|e| e.seq) {
                let data = serde_json::to_string(&batch).unwrap_or_default();
                return Some((Ok(SseEvent::default().data(data)), (log, id, newest)));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    Sse::new(updates).keep_alive(KeepAlive::default())
}
```

- [x] **Step 5: Run the tests to verify they pass**

Run: `cargo test ui::`
Expected: 2 passed.

- [x] **Step 6: Commit**

```bash
git add src/ui.rs src/ui/index.html src/lib.rs
git commit -m "feat: localhost trace viewer with live SSE tail"
```

---

### Task 14: CLI, end-to-end test and README

> **Post-ship addendum, 2026-11-10 ([proposal-feature.md](proposal-feature.md) F4):** new `src/audit.rs` (`audit`, `audit_run`) and command `slaterun audit <run>` (design.md §17). It exits 1 on an unresolved failure or an incomplete or unverified finish. New tests: three in `audit.rs`, plus audit assertions in `tests/cli.rs`.

> **Post-ship addendum, 2026-11-07 ([proposal-feature.md](proposal-feature.md) F1):** the repo now ships `examples/verified-answer.yaml` with `examples/checks/verify.py`. Model agents research and draft; a script participant writes the `until` kind (`approved`) only when the draft cites two http(s) sources. The README quick start runs this example instead of a missing `agent.yaml`. New test in `tests/cli.rs`: `shipped_examples_pass_check_and_end_on_a_script_verdict` runs `slaterun check` on every `examples/*.yaml` and fails on the new model-can-end-the-run warning. The example was also run end to end offline with the fake provider swapped in (status `done`); a live Anthropic run is still open. Steps below are the original v0 build.

**Files:**
- Modify: `src/main.rs` (full replacement)
- Create: `tests/cli.rs`, `README.md`

**Interfaces:**
- Consumes:
  - `check::check`
  - `config::load`
  - `log::Log`
  - `scheduler::{run, replay}`
  - `ui::serve`
  - `effects::Mode`
- Produces: the `slaterun` binary, with these commands:
  - `check <file>`
  - `run <file>`
  - `replay <run_id>`
  - `runs`
  - `show <run_id>`
  - `ui [--port]`
  - the global option `--db <path>`

Exit codes are as in design.md §13.

- [x] **Step 1: Write the failing end-to-end test**

Create `tests/cli.rs`:

```rust
use std::process::Command;

#[test]
fn check_run_replay_and_show_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("agent.yaml");
    std::fs::write(
        &cfg,
        r#"
providers:
  fake: { kind: script, responses: responses.jsonl }
board:
  question: { text: string }
  answer: { text: string }
agents:
  solo:
    model: fake/m
    on: question
    writes: [answer]
run:
  post: { question: { text: "hi" } }
  until: answer
"#,
    )
    .unwrap();
    let post = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "post", "arguments": "{\"kind\":\"answer\",\"data\":{\"text\":\"hello\"}}"}}]}}]});
    let done = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": "done"}}]});
    std::fs::write(dir.path().join("responses.jsonl"), format!("{post}\n{done}\n")).unwrap();
    let bin = env!("CARGO_BIN_EXE_slaterun");
    let db = dir.path().join("t.db");

    let check = Command::new(bin).arg("check").arg(&cfg).output().unwrap();
    assert!(check.status.success(), "{}", String::from_utf8_lossy(&check.stderr));
    let check_out = String::from_utf8_lossy(&check.stdout);
    assert!(check_out.contains("answer") && check_out.contains("no sandbox"), "{check_out}");

    let run = Command::new(bin).arg("--db").arg(&db).arg("run").arg(&cfg).output().unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(run.status.success(), "{stdout}{}", String::from_utf8_lossy(&run.stderr));
    assert!(stdout.trim_end().ends_with(": done"), "{stdout}");
    let run_id = stdout.split_whitespace().nth(1).unwrap().trim_end_matches(':').to_string();

    let replay = Command::new(bin).arg("--db").arg(&db).args(["replay", &run_id]).output().unwrap();
    let replay_out = String::from_utf8_lossy(&replay.stdout).to_string();
    assert!(replay.status.success() && replay_out.starts_with("identical"), "{replay_out}");

    let show = Command::new(bin).arg("--db").arg(&db).args(["show", &run_id]).output().unwrap();
    assert!(String::from_utf8_lossy(&show.stdout).contains("board.write"));

    let runs = Command::new(bin).arg("--db").arg(&db).arg("runs").output().unwrap();
    assert!(String::from_utf8_lossy(&runs.stdout).contains("replay of"));

    let bad = Command::new(bin).arg("check").arg(dir.path().join("missing.yaml")).output().unwrap();
    assert!(!bad.status.success());
}
```

- [x] **Step 2: Run the test to verify it fails**

Run: `cargo test --test cli`
Expected: FAIL. The placeholder binary only prints its version, so `check` output lacks `answer`.

- [x] **Step 3: Replace `src/main.rs`**

```rust
use slaterun::effects::Mode;
use slaterun::log::Log;
use slaterun::{check, config, scheduler, ui};
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "slaterun", version, about = "Agent runtime with a built-in flight recorder")]
struct Cli {
    /// SQLite file holding runs and events
    #[arg(long, global = true, default_value = "slaterun.db")]
    db: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate a config and print its trigger table
    Check { file: PathBuf },
    /// Run a config live
    Run { file: PathBuf },
    /// Replay a recorded run without calling anything outside
    Replay { run_id: String },
    /// List runs
    Runs,
    /// Print a run's events
    Show { run_id: String },
    /// Serve the trace viewer on 127.0.0.1
    Ui {
        #[arg(long, default_value_t = 7878)]
        port: u16,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match real_main(Cli::parse()).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn real_main(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::Check { file } => {
            let (cfg, _) = config::load(&file)?;
            let report = check::check(&cfg);
            for line in &report.table {
                println!("{line}");
            }
            for w in &report.warnings {
                println!("warning: {w}");
            }
            println!("note: v0 has no sandbox; shell, functions, scripts and MCP servers run with your permissions");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Run { file } => {
            let (cfg, text) = config::load(&file)?;
            for w in check::check(&cfg).warnings {
                eprintln!("warning: {w}");
            }
            let log = Log::open(&cli.db)?;
            let out = scheduler::run(&cfg, &text, &log, Mode::Live, None).await?;
            println!("run {}: {}", out.run_id, out.status);
            let ok = matches!(out.status.as_str(), "done" | "quiet");
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Replay { run_id } => {
            let log = Log::open(&cli.db)?;
            let (out, identical) = scheduler::replay(&log, &run_id).await?;
            let head = out.head.clone().unwrap_or_default();
            if identical {
                println!("identical (replay run {}, head {head})", out.run_id);
                Ok(ExitCode::SUCCESS)
            } else {
                let original = log.run(&run_id)?.and_then(|(i, _)| i.head).unwrap_or_default();
                println!(
                    "diverged: replay run {} head {head} != original head {original} (status {})",
                    out.run_id, out.status
                );
                Ok(ExitCode::FAILURE)
            }
        }
        Cmd::Runs => {
            for r in Log::open(&cli.db)?.runs()? {
                let replay = r.replay_of.map(|o| format!("  replay of {o}")).unwrap_or_default();
                println!("{}  {:<8}  {}{replay}", r.run_id, r.status, r.started_ms);
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Show { run_id } => {
            for e in Log::open(&cli.db)?.events(&run_id, 0)? {
                let short: String = e.payload.to_string().chars().take(120).collect();
                println!("#{:<4} {:<14} {:<12} {short}", e.seq, e.kind, e.agent.unwrap_or_default());
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ui { port } => {
            ui::serve(&cli.db, port).await?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
```

- [x] **Step 4: Write `README.md`**

````markdown
# Slaterun

An open-source agent runtime in one binary. Agents coordinate on a shared board, and every step is recorded in a hash-chained log you can watch, replay and test. See [product.md](product.md) and [design.md](design.md).

## Quick start

```sh
cargo install --path .
slaterun check agent.yaml        # trigger table and warnings
slaterun run agent.yaml          # live run, recorded to slaterun.db
slaterun replay <run-id>         # exact replay with zero outside calls
slaterun ui                      # http://127.0.0.1:7878
```

## Security (v0)

v0 has **no sandbox**. Shell tools, functions, scripts and MCP servers run with your user's permissions. `ask` approvals prompt on the terminal and deny when there is no terminal. The viewer listens on 127.0.0.1 only. An OS sandbox (Landlock and seccomp, or Seatbelt) arrives in v2.

License: Apache-2.0. Slaterun™ is a trademark of the Slaterun project owner. The license covers the code, not the name or logo.
````

- [x] **Step 5: Run the tests to verify they pass**

Run: `cargo test`
Expected: all tests pass, including `check_run_replay_and_show_through_the_binary`.

- [x] **Step 6: Smoke-test the viewer by hand**

```bash
cargo run -- --db /tmp/slaterun-smoke.db ui
```

Open http://127.0.0.1:7878 and confirm the page loads with an empty run list. Then run `cargo test --test cli` in another terminal. The tests use their own temp databases, so also run one config against `/tmp/slaterun-smoke.db`. Confirm the run appears and its events stream into the table.

- [x] **Step 7: Commit**

```bash
git add src/main.rs tests/cli.rs README.md
git commit -m "feat: slaterun CLI (check, run, replay, runs, show, ui) with end-to-end test"
```

---

## After v0
Each item below gets its own plan once v0 ships and the single-agent baseline in [performance.md](performance.md) has been measured. Order follows the v1 scope in product.md. Items tagged F1 to F6 come from [proposal-feature.md](proposal-feature.md) (2026-11-06), which holds their design. Status as of 2026-11-07: `[x]` done, `[ ]` not started.

- **Before the first release:**
  - [x] F1: verified-completion `check` warning and `examples/verified-answer.yaml` (2026-11-07; see the Task 5 and Task 14 addenda)
- **v1 plan, "parallel and cache":**
  - [x] F3: `interrupted` status on Ctrl-C and `slaterun resume` (2026-11-09; see the Task 12 addendum). Resume is fork at the last event, so it is the first slice of fork.
  - [x] F4: `slaterun audit` (repeated work, unresolved failures, unverified completion), 2026-11-10; see the Task 14 addendum
  - [ ] writer task and channel
  - [ ] parallel scheduler with staggered wakes
  - [ ] escrow budgets
  - [x] fork from event N, generalizing F3's resume to any event (`slaterun fork <run> --at <seq> <file>`)
  - [ ] ping-pong and quiet-board detection
  - [ ] provider cache-aware pricing presets
  - [x] F2: compaction by offloading (collapsed index plus `read_entry`, no summaries).
  - [ ] tool cache and single-flight
  - [ ] multi-parent events, dedup and zstd
  - [ ] processors
- **v2 plan, "debug and trust":**
  - [ ] breakpoints
  - [x] run diff (`slaterun diff <old> <new> [--json]` + UI diff card)
  - [x] `slaterun test` and `--tools-recorded`, including an assertion that a run audits clean (F4)
  - [ ] trust labels
  - [x] OS sandbox: env scrubbing, macOS Seatbelt (`sandbox-exec`) and Linux Landlock + seccomp (`fs: workspace-write | read-only | off`, `net: deny | allow`)
  - [ ] loopback egress proxy (domain-level network allowlist)
  - [ ] OTel export
  - [ ] critical path
- **When a real run hits the context window:**
  - [ ] F5: fresh wake on context pressure (typed `progress` entry, then a new wake)
- **Later, after a spike:**
  - [ ] F6: harness (Claude Code first) as a board participant
